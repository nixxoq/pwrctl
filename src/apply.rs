use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, process, thread};

use serde::{Deserialize, Serialize};

use crate::config::{
    Config, CpuConfig, DGpuConfig, IntelRaplConfig, Profile, RyzenAdjConfig, RyzenAdjMode,
    SystemConfig, TriggerPower, TriggerRule, default_protected_processes,
};
use crate::error::PwrctlError;
use crate::hardware::{BoostKnob, DGpuDevice, HardwareInfo, UNSTABLE_WIFI_DRIVERS};
use crate::sysfs::{ApplyMode, KnobOutcome, KnobReport};
use crate::workload::DetectedWorkload;
use crate::{sysfs, wm};

const STATE_PATH: &str = "/run/pwrctl/state.toml";

const RYZENADJ_BIN: &str = "/usr/bin/ryzenadj";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplySource {
    Manual,
    Auto,
}

impl ApplySource {
    pub fn as_str(self) -> &'static str {
        match self {
            ApplySource::Manual => "manual",
            ApplySource::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntimeState {
    pub active_profile: String,
    pub source: ApplySource,
    pub ac_online: bool,
    #[serde(default)]
    pub active_workload: Option<String>,
    #[serde(default)]
    pub last_workload_epoch: Option<u64>,
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn read_runtime_state() -> Option<RuntimeState> {
    let raw = fs::read_to_string(STATE_PATH).ok()?;
    toml::from_str(&raw).ok()
}

fn is_ac_online(hw: &HardwareInfo) -> Result<bool, PwrctlError> {
    let Some(ac_dir) = &hw.ac_supply_path else {
        return Ok(true);
    };
    let path = ac_dir.join("online");
    let raw = fs::read_to_string(&path).map_err(|source| PwrctlError::Io { path, source })?;
    Ok(raw.trim() == "1")
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ForceMode {
    Off,
    Force,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessHolder {
    pub pid: u32,
    pub uid: u32,
    pub comm: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TriggerContext {
    pub ac_online: bool,
    pub battery_capacity_pct: Option<u8>,
    pub cpu_temp_c: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AutoDecision {
    Apply {
        profile: String,
        trigger_name: String,
        force: ForceMode,
        active_workload: Option<String>,
        last_workload_epoch: Option<u64>,
    },
    KeepManual {
        profile: String,
    },
    AlreadyActive {
        profile: String,
    },
}

pub fn read_trigger_context(hw: &HardwareInfo) -> Result<TriggerContext, PwrctlError> {
    let ac_online = is_ac_online(hw)?;
    let battery_capacity_pct = hw
        .battery_supply_path
        .as_ref()
        .and_then(|b| sysfs::read_u64(&b.join("capacity")))
        .and_then(|v| u8::try_from(v).ok());
    let cpu_temp_c = hw
        .cpu_temp_hwmon
        .as_ref()
        .and_then(|d| sysfs::read_i64(&d.join("temp1_input")))
        .and_then(|mc| u32::try_from((mc / 1000).max(0)).ok());
    Ok(TriggerContext {
        ac_online,
        battery_capacity_pct,
        cpu_temp_c,
    })
}

pub fn evaluate_auto(
    config: &Config,
    ctx: &TriggerContext,
    prev_state: Option<&RuntimeState>,
    workload: Option<&DetectedWorkload>,
    now_epoch: u64,
    force_override: ForceMode,
) -> AutoDecision {
    let wd = &config.workload_detection;
    if wd.enabled && (ctx.ac_online || wd.on_battery) {
        if let Some(wl) = workload {
            if force_override == ForceMode::Off
                && let Some(st) = prev_state
                && st.active_profile == wd.profile
                && st.ac_online == ctx.ac_online
                && st.source == ApplySource::Auto
                && st.active_workload.as_deref() == Some(wl.reason.as_str())
            {
                return AutoDecision::AlreadyActive {
                    profile: wd.profile.clone(),
                };
            }
            return AutoDecision::Apply {
                profile: wd.profile.clone(),
                trigger_name: format!("workload:{}", wl.reason),
                force: ForceMode::Off,
                active_workload: Some(wl.reason.clone()),
                last_workload_epoch: Some(now_epoch),
            };
        }

        if let Some(st) = prev_state
            && let Some(last_ep) = st.last_workload_epoch
            && now_epoch.saturating_sub(last_ep) < wd.cooldown_secs
        {
            if force_override == ForceMode::Off
                && st.active_profile == wd.profile
                && st.ac_online == ctx.ac_online
                && st.source == ApplySource::Auto
            {
                return AutoDecision::AlreadyActive {
                    profile: wd.profile.clone(),
                };
            }
            return AutoDecision::Apply {
                profile: wd.profile.clone(),
                trigger_name: "workload-cooldown".to_string(),
                force: ForceMode::Off,
                active_workload: Some("cooldown".to_string()),
                last_workload_epoch: Some(last_ep),
            };
        }
    }

    let matched = config.triggers.iter().find(|r| trigger_matches(r, ctx));
    let (target_profile, trigger_name, rule_force, override_manual) = match matched {
        Some(rule) => (
            rule.profile.clone(),
            rule.name.clone(),
            if rule.force.unwrap_or(false) {
                ForceMode::Force
            } else {
                ForceMode::Off
            },
            rule.override_manual.unwrap_or(false),
        ),
        None => {
            let fallback = if ctx.ac_online {
                config.auto.ac_profile.clone()
            } else {
                config.auto.bat_profile.clone()
            };
            (fallback, "auto-fallback".to_string(), ForceMode::Off, false)
        }
    };

    let effective_force = if force_override == ForceMode::Force || rule_force == ForceMode::Force {
        ForceMode::Force
    } else {
        ForceMode::Off
    };

    if force_override == ForceMode::Off
        && let Some(st) = prev_state
    {
        if st.source == ApplySource::Manual && st.ac_online == ctx.ac_online && !override_manual {
            return AutoDecision::KeepManual {
                profile: st.active_profile.clone(),
            };
        }
        if st.active_profile == target_profile
            && st.ac_online == ctx.ac_online
            && st.source == ApplySource::Auto
            && st.active_workload.is_none()
        {
            return AutoDecision::AlreadyActive {
                profile: target_profile,
            };
        }
    }

    AutoDecision::Apply {
        profile: target_profile,
        trigger_name,
        force: effective_force,
        active_workload: None,
        last_workload_epoch: None,
    }
}

fn trigger_matches(rule: &TriggerRule, ctx: &TriggerContext) -> bool {
    let power_ok = match rule.power {
        TriggerPower::Any => true,
        TriggerPower::Ac => ctx.ac_online,
        TriggerPower::Battery => !ctx.ac_online,
    };
    if !power_ok {
        return false;
    }

    if let Some(below) = rule.battery_below {
        let Some(cap) = ctx.battery_capacity_pct else {
            return false;
        };
        if cap > below {
            return false;
        }
    }

    if let Some(above) = rule.battery_above {
        let Some(cap) = ctx.battery_capacity_pct else {
            return false;
        };
        if cap < above {
            return false;
        }
    }

    if let Some(temp_thresh) = rule.temp_above_c {
        let Some(temp) = ctx.cpu_temp_c else {
            return false;
        };
        if temp < temp_thresh {
            return false;
        }
    }

    true
}

fn proc_holds_dgpu(proc_dir: &Path, dgpu: &DGpuDevice, include_card: bool) -> bool {
    let card_target = include_card
        .then_some(dgpu.gpu.drm_card.as_deref())
        .flatten()
        .map(|c| format!("/dev/dri/{c}"));
    let render_target = dgpu
        .gpu
        .drm_render
        .as_deref()
        .map(|r| format!("/dev/dri/{r}"));
    let Ok(fds) = fs::read_dir(proc_dir.join("fd")) else {
        return false;
    };
    for fd in fds.flatten() {
        if let Ok(target) = fs::read_link(fd.path()) {
            let target_str = target.to_string_lossy();
            if dgpu.is_nvidia && target_str.starts_with("/dev/nvidia") {
                return true;
            }
            if card_target.as_deref().is_some_and(|c| target_str == c) {
                return true;
            }
            if (!dgpu.is_nvidia || include_card)
                && render_target.as_deref().is_some_and(|r| target_str == r)
            {
                return true;
            }
        }
    }
    false
}

pub fn has_active_dgpu_clients(hw: &HardwareInfo) -> bool {
    let Some(dgpu) = &hw.dgpu else {
        return false;
    };
    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return false;
    };
    for entry in proc_entries.flatten() {
        let name = entry.file_name();
        let pid_str = name.to_string_lossy();
        if pid_str.bytes().all(|b| b.is_ascii_digit())
            && proc_holds_dgpu(&entry.path(), dgpu, false)
        {
            return true;
        }
    }
    false
}

pub fn find_dgpu_holders(hw: &HardwareInfo) -> Vec<ProcessHolder> {
    let mut holders = Vec::new();
    let Some(dgpu) = &hw.dgpu else {
        return holders;
    };
    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return holders;
    };
    for entry in proc_entries.flatten() {
        let pid_str = entry.file_name().to_string_lossy().to_string();
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        if proc_holds_dgpu(&entry.path(), dgpu, true) {
            let comm = sysfs::read_trimmed(&entry.path().join("comm"))
                .unwrap_or_else(|| "unknown".to_string());
            let uid = read_proc_real_uid(&entry.path().join("status"));
            holders.push(ProcessHolder { pid, uid, comm });
        }
    }
    holders.sort_by_key(|h| h.pid);
    holders
}

fn read_proc_real_uid(status_path: &Path) -> u32 {
    let Ok(status) = fs::read_to_string(status_path) else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:")
            && let Some(real_uid) = rest.split_whitespace().next()
            && let Ok(uid) = real_uid.parse::<u32>()
        {
            return uid;
        }
    }
    0
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NotifyMode {
    Off,
    Send,
}

pub struct ApplyContext {
    pub source: ApplySource,
    pub mode: ApplyMode,
    pub force_mode: ForceMode,
    pub notify_mode: NotifyMode,
    pub active_workload: Option<String>,
    pub last_workload_epoch: Option<u64>,
}

pub fn apply_profile(
    profile_name: &str,
    profile: &Profile,
    hw: &HardwareInfo,
    ctx: &ApplyContext,
) -> Result<Vec<KnobReport>, PwrctlError> {
    let mode = ctx.mode;
    let source = ctx.source;
    let force_mode = ctx.force_mode;
    let mut reports = Vec::new();

    if let Some(platform) = &profile.platform_profile {
        match sysfs::find_platform_profile_path() {
            Some(path) => reports.push(sysfs::write_sysfs(&path, platform, mode)),
            None => reports.push(KnobReport {
                target: "platform_profile".to_string(),
                value: platform.clone(),
                outcome: KnobOutcome::Skipped,
                detail: Some("no platform_profile sysfs node found".to_string()),
            }),
        }
    }

    if let Some(cpu) = &profile.cpu {
        apply_cpu(cpu, hw, mode, &mut reports);
    }

    if let Some(ryzen) = &profile.ryzenadj {
        reports.push(apply_ryzenadj(ryzen, mode));
    }

    if let Some(rapl) = &profile.intel_rapl {
        apply_intel_rapl(rapl, hw, mode, &mut reports);
    }

    if let Some(igpu) = &profile.igpu {
        apply_igpu(igpu, hw, mode, &mut reports);
    }

    let dgpu_managed = profile
        .dgpu
        .as_ref()
        .and_then(|d| d.rtd3_runtime_pm)
        .is_some();
    let use_force = force_mode == ForceMode::Force
        || profile
            .dgpu
            .as_ref()
            .and_then(|d| d.force_sleep)
            .unwrap_or(false);

    if let Some(dgpu_hw) = &hw.dgpu {
        let dgpu_sysfs = Path::new("/sys/bus/pci/devices").join(&dgpu_hw.gpu.pci_addr);
        if !use_force && !dgpu_sysfs.exists() {
            reports.push(sysfs::write_sysfs(
                Path::new("/sys/bus/pci/rescan"),
                "1",
                mode,
            ));
        }

        if let Some(dgpu) = &profile.dgpu
            && let Some(ctrl) = dgpu.rtd3_runtime_pm
        {
            for addr in dgpu_hw.pci_pm_addrs() {
                let path = Path::new("/sys/bus/pci/devices")
                    .join(addr)
                    .join("power/control");
                reports.push(sysfs::write_sysfs(&path, ctrl.as_str(), mode));
            }
        }
    }

    if let Some(wm_cfg) = &profile.wm
        && wm_cfg.enabled.unwrap_or(false)
    {
        let comp = wm_cfg.compositor.as_deref().unwrap_or("auto");
        if wm_cfg.detach_dgpu_outputs.unwrap_or(false)
            && let Some(dgpu_hw) = &hw.dgpu
        {
            if let Some(dgpu_card) = dgpu_hw.gpu.drm_card.as_deref() {
                reports.push(wm::run_wm_hook(
                    &["detach-dgpu-outputs", comp, dgpu_card],
                    mode,
                ));
            } else {
                reports.push(KnobReport {
                    target: "wm-hook:detach-dgpu-outputs".to_string(),
                    value: comp.to_string(),
                    outcome: KnobOutcome::Skipped,
                    detail: Some("dGPU has no DRM card node".to_string()),
                });
            }
        }
        if let Some(hz) = wm_cfg.refresh_rate_hz {
            let default_out = hw.internal_output.as_deref().unwrap_or("eDP-1");
            let output = wm_cfg.output_name.as_deref().unwrap_or(default_out);
            let hz_str = hz.to_string();
            reports.push(wm::run_wm_hook(
                &["set-refresh", comp, output, &hz_str],
                mode,
            ));
        }
        if let Some(gpu_env) = &wm_cfg.gpu_env
            && hw.dgpu.is_some()
        {
            let vk_id = hw
                .igpu
                .as_ref()
                .map_or_else(String::new, |g| g.vk_device_id());
            reports.push(wm::run_wm_hook(&["set-gpu-env", gpu_env, &vk_id], mode));
        }
    }

    if use_force && hw.dgpu.is_some() {
        apply_dgpu_force(profile.dgpu.as_ref(), hw, mode, &mut reports);
    }

    if let Some(sys) = &profile.system {
        apply_system(sys, hw, dgpu_managed, mode, &mut reports);
    }

    if let Some(disp) = &profile.display
        && let Some(pct) = disp.brightness_percent
    {
        apply_brightness(pct, hw, mode, &mut reports);
    }

    if mode == ApplyMode::Live {
        let ac_online = is_ac_online(hw).unwrap_or(true);
        write_runtime_state(&RuntimeState {
            active_profile: profile_name.to_string(),
            source,
            ac_online,
            active_workload: ctx.active_workload.clone(),
            last_workload_epoch: ctx.last_workload_epoch,
        })?;
        if ctx.notify_mode == NotifyMode::Send {
            let title = format!("pwrctl: {profile_name}");
            let body = match &ctx.active_workload {
                Some(wl) => format!("Source: {} ({wl})", source.as_str()),
                None => format!("Source: {}", source.as_str()),
            };
            let _ = wm::run_wm_hook(&["notify", &title, &body], ApplyMode::Live);
        }
    }

    Ok(reports)
}

fn apply_cpu(cpu: &CpuConfig, hw: &HardwareInfo, mode: ApplyMode, reports: &mut Vec<KnobReport>) {
    let cpu_dirs = sysfs::list_online_cpu_dirs();
    if cpu_dirs.is_empty() {
        reports.push(KnobReport {
            target: "cpu".to_string(),
            value: String::new(),
            outcome: KnobOutcome::Warning,
            detail: Some("no cpufreq directories found".to_string()),
        });
        return;
    }

    if let Some(gov) = &cpu.governor {
        reports.push(write_cpu_knob(&cpu_dirs, "scaling_governor", gov, mode));
    }

    if let Some(epp) = &cpu.epp {
        reports.push(write_cpu_knob(
            &cpu_dirs,
            "energy_performance_preference",
            epp,
            mode,
        ));
    }

    if let Some(boost) = cpu.boost
        && let Some(knob) = &hw.boost_knob
    {
        match knob {
            BoostKnob::AmdBoost(path) => {
                let val = if boost { "1" } else { "0" };
                reports.push(sysfs::write_sysfs(path, val, mode));
            }
            BoostKnob::IntelNoTurbo(path) => {
                // intel_pstate/no_turbo is inverted: 1 disables turbo, 0 enables it.
                let val = if boost { "0" } else { "1" };
                reports.push(sysfs::write_sysfs(path, val, mode));
            }
        }
    }

    apply_cpu_freq_bounds(&cpu_dirs, cpu.min_freq_khz, cpu.max_freq_khz, mode, reports);
}

fn apply_intel_rapl(
    rapl: &IntelRaplConfig,
    hw: &HardwareInfo,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    let Some(dir) = &hw.intel_rapl_dir else {
        return;
    };
    if let Some(pl1_mw) = rapl.pl1_mw {
        let uw = u64::from(pl1_mw) * 1000;
        reports.push(sysfs::write_sysfs(
            &dir.join("constraint_0_power_limit_uw"),
            &uw.to_string(),
            mode,
        ));
    }
    if let Some(pl2_mw) = rapl.pl2_mw {
        let uw = u64::from(pl2_mw) * 1000;
        reports.push(sysfs::write_sysfs(
            &dir.join("constraint_1_power_limit_uw"),
            &uw.to_string(),
            mode,
        ));
    }
}

fn apply_cpu_freq_bounds(
    cpu_dirs: &[std::path::PathBuf],
    min_khz: Option<u64>,
    max_khz: Option<u64>,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    match (min_khz, max_khz) {
        (Some(min_val), Some(max_val)) => {
            let mut min_warns = 0usize;
            let mut max_warns = 0usize;
            let min_str = min_val.to_string();
            let max_str = max_val.to_string();
            for dir in cpu_dirs {
                let current_max = sysfs::read_u64(&dir.join("scaling_max_freq")).unwrap_or(0);
                // Raise max before raising min if new_min > current_max, so kernel accepts both.
                if min_val > current_max {
                    if sysfs::write_sysfs(&dir.join("scaling_max_freq"), &max_str, mode).outcome
                        == KnobOutcome::Warning
                    {
                        max_warns += 1;
                    }
                    if sysfs::write_sysfs(&dir.join("scaling_min_freq"), &min_str, mode).outcome
                        == KnobOutcome::Warning
                    {
                        min_warns += 1;
                    }
                } else {
                    if sysfs::write_sysfs(&dir.join("scaling_min_freq"), &min_str, mode).outcome
                        == KnobOutcome::Warning
                    {
                        min_warns += 1;
                    }
                    if sysfs::write_sysfs(&dir.join("scaling_max_freq"), &max_str, mode).outcome
                        == KnobOutcome::Warning
                    {
                        max_warns += 1;
                    }
                }
            }
            reports.push(aggregate_cpu_report(
                "cpu*/scaling_min_freq",
                &min_str,
                min_warns,
                mode,
            ));
            reports.push(aggregate_cpu_report(
                "cpu*/scaling_max_freq",
                &max_str,
                max_warns,
                mode,
            ));
        }
        (Some(min_val), None) => {
            reports.push(write_cpu_knob(
                cpu_dirs,
                "scaling_min_freq",
                &min_val.to_string(),
                mode,
            ));
        }
        (None, Some(max_val)) => {
            reports.push(write_cpu_knob(
                cpu_dirs,
                "scaling_max_freq",
                &max_val.to_string(),
                mode,
            ));
        }
        (None, None) => {}
    }
}

fn write_cpu_knob(cpu_dirs: &[PathBuf], file: &str, value: &str, mode: ApplyMode) -> KnobReport {
    let mut warn_count = 0usize;
    for dir in cpu_dirs {
        if sysfs::write_sysfs(&dir.join(file), value, mode).outcome == KnobOutcome::Warning {
            warn_count += 1;
        }
    }
    aggregate_cpu_report(&format!("cpu*/{file}"), value, warn_count, mode)
}

fn aggregate_cpu_report(
    target: &str,
    value: &str,
    warn_count: usize,
    mode: ApplyMode,
) -> KnobReport {
    if mode == ApplyMode::DryRun {
        return KnobReport {
            target: target.to_string(),
            value: value.to_string(),
            outcome: KnobOutcome::DryRun,
            detail: None,
        };
    }
    if warn_count > 0 {
        KnobReport {
            target: target.to_string(),
            value: value.to_string(),
            outcome: KnobOutcome::Warning,
            detail: Some(format!("{warn_count} CPU(s) returned write error")),
        }
    } else {
        KnobReport {
            target: target.to_string(),
            value: value.to_string(),
            outcome: KnobOutcome::Applied,
            detail: None,
        }
    }
}

fn apply_ryzenadj(cfg: &RyzenAdjConfig, mode: ApplyMode) -> KnobReport {
    let mut args = Vec::new();
    if let Some(stapm) = cfg.stapm_limit_mw {
        args.push(format!("--stapm-limit={stapm}"));
    }
    if let Some(slow) = cfg.slow_limit_mw {
        args.push(format!("--slow-limit={slow}"));
    }
    if let Some(fast) = cfg.fast_limit_mw {
        args.push(format!("--fast-limit={fast}"));
    }
    if let Some(tctl) = cfg.tctl_temp_c {
        args.push(format!("--tctl-temp={tctl}"));
    }
    if let Some(adj_mode) = cfg.mode {
        match adj_mode {
            RyzenAdjMode::PowerSaving => args.push("--power-saving".to_string()),
            RyzenAdjMode::MaxPerformance => args.push("--max-performance".to_string()),
        }
    }

    let joined = args.join(" ");
    if args.is_empty() {
        return KnobReport {
            target: RYZENADJ_BIN.to_string(),
            value: String::new(),
            outcome: KnobOutcome::Skipped,
            detail: Some("no ryzenadj parameters specified".to_string()),
        };
    }

    if !Path::new(RYZENADJ_BIN).exists() {
        return KnobReport {
            target: RYZENADJ_BIN.to_string(),
            value: joined,
            outcome: KnobOutcome::Skipped,
            detail: Some("ryzenadj binary not found".to_string()),
        };
    }

    if mode == ApplyMode::DryRun {
        return KnobReport {
            target: RYZENADJ_BIN.to_string(),
            value: joined,
            outcome: KnobOutcome::DryRun,
            detail: None,
        };
    }

    match Command::new(RYZENADJ_BIN).args(&args).output() {
        Ok(out) if out.status.success() => KnobReport {
            target: RYZENADJ_BIN.to_string(),
            value: joined,
            outcome: KnobOutcome::Applied,
            detail: None,
        },
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                format!("exit status {}", out.status)
            } else {
                stderr
            };
            KnobReport {
                target: RYZENADJ_BIN.to_string(),
                value: joined,
                outcome: KnobOutcome::Warning,
                detail: Some(detail),
            }
        }
        Err(err) => KnobReport {
            target: RYZENADJ_BIN.to_string(),
            value: joined,
            outcome: KnobOutcome::Warning,
            detail: Some(err.to_string()),
        },
    }
}

fn apply_igpu(
    igpu: &crate::config::IGpuConfig,
    hw: &HardwareInfo,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    if let Some(card_dev) = hw
        .igpu
        .as_ref()
        .filter(|g| g.vendor_id == "1002")
        .map(|g| Path::new("/sys/bus/pci/devices").join(&g.pci_addr))
    {
        if let Some(level) = &igpu.dpm_level {
            reports.push(sysfs::write_sysfs(
                &card_dev.join("power_dpm_force_performance_level"),
                level,
                mode,
            ));
        }
        if let Some(state) = &igpu.dpm_state {
            reports.push(sysfs::write_sysfs(
                &card_dev.join("power_dpm_state"),
                state,
                mode,
            ));
        }
    }

    if let Some(abm) = igpu.panel_power_savings {
        match sysfs::find_edp_abm_path() {
            Some(path) => reports.push(sysfs::write_sysfs(&path, &abm.to_string(), mode)),
            None => reports.push(KnobReport {
                target: "panel_power_savings".to_string(),
                value: abm.to_string(),
                outcome: KnobOutcome::Skipped,
                detail: Some("eDP ABM sysfs node not found".to_string()),
            }),
        }
    }
}

fn apply_system(
    sys: &SystemConfig,
    hw: &HardwareInfo,
    dgpu_managed: bool,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    if let Some(aspm) = &sys.pcie_aspm {
        reports.push(sysfs::write_sysfs(
            Path::new("/sys/module/pcie_aspm/parameters/policy"),
            aspm,
            mode,
        ));
    }

    if let Some(pci_pm) = sys.pci_runtime_pm {
        let excl_drivers: HashSet<&str> = match &sys.pci_pm_exclude_drivers {
            Some(list) => list.iter().map(String::as_str).collect(),
            None => UNSTABLE_WIFI_DRIVERS
                .iter()
                .copied()
                .chain(["amdgpu"])
                .collect(),
        };
        let excl_devices: HashSet<&str> = match &sys.pci_pm_exclude_devices {
            Some(list) => list.iter().map(String::as_str).collect(),
            None => HashSet::new(),
        };
        let dgpu_addrs: Vec<&str> = hw.dgpu.as_ref().map_or_else(Vec::new, |d| d.pci_pm_addrs());

        let mut updated = 0usize;
        let mut skipped = 0usize;
        for dev in sysfs::list_pci_devices() {
            let addr = dev
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if dgpu_managed && dgpu_addrs.contains(&addr.as_str()) {
                skipped += 1;
                continue;
            }
            if excl_devices.contains(addr.as_str()) {
                skipped += 1;
                continue;
            }
            if let Some(drv) = sysfs::read_pci_driver_name(&dev)
                && excl_drivers.contains(drv.as_str())
            {
                // Explicitly restore unstable Wi-Fi drivers to 'on' if another tool left them 'auto'.
                if UNSTABLE_WIFI_DRIVERS.contains(&drv.as_str()) {
                    let _ = sysfs::write_sysfs(&dev.join("power/control"), "on", mode);
                }
                skipped += 1;
                continue;
            }
            let r = sysfs::write_sysfs(&dev.join("power/control"), pci_pm.as_str(), mode);
            if matches!(r.outcome, KnobOutcome::Applied | KnobOutcome::DryRun) {
                updated += 1;
            }
        }
        reports.push(KnobReport {
            target: "pci/*/power/control".to_string(),
            value: pci_pm.as_str().to_string(),
            outcome: if mode == ApplyMode::DryRun {
                KnobOutcome::DryRun
            } else {
                KnobOutcome::Applied
            },
            detail: Some(format!("{updated} devices updated, {skipped} excluded")),
        });
    }

    if let Some(sec) = sys.audio_power_save_sec {
        reports.push(sysfs::write_sysfs(
            Path::new("/sys/module/snd_hda_intel/parameters/power_save"),
            &sec.to_string(),
            mode,
        ));
        let ctrl = if sec > 0 { "Y" } else { "N" };
        reports.push(sysfs::write_sysfs(
            Path::new("/sys/module/snd_hda_intel/parameters/power_save_controller"),
            ctrl,
            mode,
        ));
    }

    if let Some(wifi_ps) = sys.wifi_power_save {
        apply_wifi_power_save(wifi_ps, mode, reports);
    }

    if let Some(usb_auto) = sys.usb_autosuspend {
        apply_usb_autosuspend(usb_auto, mode, reports);
    }
}

fn apply_wifi_power_save(enabled: bool, mode: ApplyMode, reports: &mut Vec<KnobReport>) {
    let val = if enabled { "on" } else { "off" };
    let Ok(entries) = fs::read_dir("/sys/class/net") else {
        return;
    };
    let mut ifaces: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().join("wireless").exists())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    ifaces.sort();

    for iface in ifaces {
        let outcome = if mode == ApplyMode::DryRun {
            KnobOutcome::DryRun
        } else {
            match Command::new("iw")
                .args(["dev", &iface, "set", "power_save", val])
                .status()
            {
                Ok(s) if s.success() => KnobOutcome::Applied,
                _ => KnobOutcome::Warning,
            }
        };
        reports.push(KnobReport {
            target: format!("wifi:{iface}"),
            value: val.to_string(),
            outcome,
            detail: None,
        });
    }
}

fn apply_usb_autosuspend(enabled: bool, mode: ApplyMode, reports: &mut Vec<KnobReport>) {
    let val = if enabled { "auto" } else { "on" };
    let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") else {
        return;
    };
    let mut updated = 0usize;
    let mut hid_skipped = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.contains(':') || !path.join("power/control").exists() {
            continue;
        }
        if is_usb_hid_device(&path) {
            hid_skipped += 1;
            continue;
        }
        let r = sysfs::write_sysfs(&path.join("power/control"), val, mode);
        if matches!(r.outcome, KnobOutcome::Applied | KnobOutcome::DryRun) {
            updated += 1;
        }
    }
    reports.push(KnobReport {
        target: "usb/*/power/control".to_string(),
        value: val.to_string(),
        outcome: if mode == ApplyMode::DryRun {
            KnobOutcome::DryRun
        } else {
            KnobOutcome::Applied
        },
        detail: Some(format!(
            "{updated} devices updated, {hid_skipped} HID excluded"
        )),
    });
}

fn is_usb_hid_device(usb_dev: &Path) -> bool {
    let Ok(entries) = fs::read_dir(usb_dev) else {
        return false;
    };
    for entry in entries.flatten() {
        let if_class = entry.path().join("bInterfaceClass");
        if sysfs::read_trimmed(&if_class).as_deref() == Some("03") {
            return true;
        }
    }
    false
}

fn apply_brightness(
    percent: u8,
    hw: &HardwareInfo,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    let Some(bl_dir) = hw.backlight_dir.as_ref() else {
        reports.push(KnobReport {
            target: "backlight".to_string(),
            value: format!("{percent}%"),
            outcome: KnobOutcome::Skipped,
            detail: Some("no backlight device found".to_string()),
        });
        return;
    };
    let Some(max_bl) = sysfs::read_u64(&bl_dir.join("max_brightness")) else {
        return;
    };
    let target_val = ((u64::from(percent) * max_bl) / 100).max(1);
    reports.push(sysfs::write_sysfs(
        &bl_dir.join("brightness"),
        &target_val.to_string(),
        mode,
    ));
}

fn partition_dgpu_holders(
    holders: Vec<ProcessHolder>,
    protected_list: &[String],
    self_pid: u32,
) -> (Vec<ProcessHolder>, Vec<ProcessHolder>) {
    let protected_set: HashSet<&str> = protected_list.iter().map(String::as_str).collect();
    let mut targets = Vec::new();
    let mut protected = Vec::new();
    for holder in holders {
        let is_system_or_session_critical = holder.pid == 1
            || holder.pid == self_pid
            || holder.uid < 1000
            || holder.comm.starts_with("systemd")
            || holder.comm.starts_with("xdg-desktop-portal")
            || protected_set.contains(holder.comm.as_str());
        if is_system_or_session_critical {
            protected.push(holder);
        } else {
            targets.push(holder);
        }
    }
    (targets, protected)
}

fn apply_dgpu_force(
    dgpu_cfg: Option<&DGpuConfig>,
    hw: &HardwareInfo,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    let Some(dgpu_hw) = &hw.dgpu else {
        return;
    };
    let protected_names = dgpu_cfg
        .and_then(|d| d.protected_processes.clone())
        .unwrap_or_else(default_protected_processes);
    let pci_remove_on_fail = dgpu_cfg.and_then(|d| d.pci_remove_on_fail).unwrap_or(false);

    let holders = find_dgpu_holders(hw);
    let (targets, protected) = partition_dgpu_holders(holders, &protected_names, process::id());

    if !protected.is_empty() {
        let names: Vec<String> = protected
            .iter()
            .map(|h| format!("{}({})", h.comm, h.pid))
            .collect();
        reports.push(KnobReport {
            target: "dgpu:protected".to_string(),
            value: names.join(", "),
            outcome: KnobOutcome::Skipped,
            detail: Some("protected from --force kill".to_string()),
        });
    }

    if mode == ApplyMode::DryRun {
        let target_desc = if targets.is_empty() {
            "none".to_string()
        } else {
            targets
                .iter()
                .map(|h| format!("{}({})", h.comm, h.pid))
                .collect::<Vec<_>>()
                .join(", ")
        };
        reports.push(KnobReport {
            target: "dgpu:force_kill".to_string(),
            value: target_desc,
            outcome: KnobOutcome::DryRun,
            detail: Some(format!("pci_remove_on_fail={pci_remove_on_fail}")),
        });
        return;
    }

    if !targets.is_empty() {
        let mut killed = Vec::new();
        for target in &targets {
            let _ = Command::new("/usr/bin/kill")
                .args(["-TERM", &target.pid.to_string()])
                .status();
            killed.push(format!("{}({})", target.comm, target.pid));
        }

        for _ in 0..10 {
            let any_alive = targets
                .iter()
                .any(|t| Path::new("/proc").join(t.pid.to_string()).exists());
            if !any_alive {
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }

        let mut sigkilled = Vec::new();
        for target in &targets {
            if Path::new("/proc").join(target.pid.to_string()).exists() {
                let _ = Command::new("/usr/bin/kill")
                    .args(["-KILL", &target.pid.to_string()])
                    .status();
                sigkilled.push(format!("{}({})", target.comm, target.pid));
            }
        }
        if !sigkilled.is_empty() {
            thread::sleep(Duration::from_millis(300));
        }

        let detail = if sigkilled.is_empty() {
            "terminated with SIGTERM".to_string()
        } else {
            format!("escalated to SIGKILL for: {}", sigkilled.join(", "))
        };
        reports.push(KnobReport {
            target: "dgpu:force_kill".to_string(),
            value: killed.join(", "),
            outcome: KnobOutcome::Applied,
            detail: Some(detail),
        });
    }

    for addr in dgpu_hw.pci_pm_addrs() {
        let path = Path::new("/sys/bus/pci/devices")
            .join(addr)
            .join("power/control");
        let _ = sysfs::write_sysfs(&path, "auto", ApplyMode::Live);
    }

    let rt_path = Path::new("/sys/bus/pci/devices")
        .join(&dgpu_hw.gpu.pci_addr)
        .join("power/runtime_status");
    let mut suspended = false;
    for _ in 0..6 {
        if sysfs::read_trimmed(&rt_path).as_deref() == Some("suspended") {
            suspended = true;
            break;
        }
        thread::sleep(Duration::from_millis(500));
    }

    if suspended {
        reports.push(KnobReport {
            target: "dgpu:sleep".to_string(),
            value: "D3cold (suspended)".to_string(),
            outcome: KnobOutcome::Applied,
            detail: None,
        });
    } else if pci_remove_on_fail {
        let mut all_ok = true;
        if let Some(aud) = &dgpu_hw.audio_pci_addr {
            let r_aud = sysfs::write_sysfs(
                &Path::new("/sys/bus/pci/devices").join(aud).join("remove"),
                "1",
                ApplyMode::Live,
            );
            all_ok &= r_aud.outcome == KnobOutcome::Applied;
        }
        let r_gpu = sysfs::write_sysfs(
            &Path::new("/sys/bus/pci/devices")
                .join(&dgpu_hw.gpu.pci_addr)
                .join("remove"),
            "1",
            ApplyMode::Live,
        );
        all_ok &= r_gpu.outcome == KnobOutcome::Applied;
        reports.push(KnobReport {
            target: "dgpu:pci_remove".to_string(),
            value: format!("removed {}", dgpu_hw.gpu.pci_addr),
            outcome: if all_ok {
                KnobOutcome::Applied
            } else {
                KnobOutcome::Warning
            },
            detail: Some("dGPU remained active; removed from PCI bus until rescan".to_string()),
        });
    } else {
        reports.push(KnobReport {
            target: "dgpu:sleep".to_string(),
            value: sysfs::read_trimmed(&rt_path).unwrap_or_else(|| "unknown".to_string()),
            outcome: KnobOutcome::Warning,
            detail: Some("dGPU still active (protected process may hold GPU device)".to_string()),
        });
    }
}

fn write_runtime_state(state: &RuntimeState) -> Result<(), PwrctlError> {
    let path = Path::new(STATE_PATH);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| PwrctlError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let body = toml::to_string_pretty(state).map_err(PwrctlError::TomlSerialize)?;
    fs::write(path, body).map_err(|source| PwrctlError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_config;

    #[test]
    fn dry_run_produces_reports_without_writing() {
        let cfg = default_config();
        let profile = cfg.profiles.get("ultra-eco").unwrap();
        let ctx = ApplyContext {
            source: ApplySource::Manual,
            mode: ApplyMode::DryRun,
            force_mode: ForceMode::Off,
            notify_mode: NotifyMode::Off,
            active_workload: None,
            last_workload_epoch: None,
        };
        let hw = HardwareInfo::detect();
        let reports = apply_profile("ultra-eco", profile, &hw, &ctx).unwrap();
        assert!(!reports.is_empty());
        assert!(
            reports
                .iter()
                .any(|r| r.target == RYZENADJ_BIN && r.outcome == KnobOutcome::DryRun)
        );
    }

    #[test]
    fn evaluate_auto_respects_manual_until_critical_or_ac_change() {
        let cfg = default_config();
        let manual_bat = RuntimeState {
            active_profile: "ultra-eco".to_string(),
            source: ApplySource::Manual,
            ac_online: false,
            active_workload: None,
            last_workload_epoch: None,
        };

        let ctx_normal_bat = TriggerContext {
            ac_online: false,
            battery_capacity_pct: Some(55),
            cpu_temp_c: Some(50),
        };
        assert_eq!(
            evaluate_auto(
                &cfg,
                &ctx_normal_bat,
                Some(&manual_bat),
                None,
                1000,
                ForceMode::Off
            ),
            AutoDecision::KeepManual {
                profile: "ultra-eco".to_string()
            }
        );

        let ctx_crit_bat = TriggerContext {
            ac_online: false,
            battery_capacity_pct: Some(18),
            cpu_temp_c: Some(50),
        };
        assert_eq!(
            evaluate_auto(
                &cfg,
                &ctx_crit_bat,
                Some(&manual_bat),
                None,
                1000,
                ForceMode::Off
            ),
            AutoDecision::Apply {
                profile: "ultra-eco".to_string(),
                trigger_name: "critical-battery".to_string(),
                force: ForceMode::Force,
                active_workload: None,
                last_workload_epoch: None,
            }
        );

        let ctx_ac = TriggerContext {
            ac_online: true,
            battery_capacity_pct: Some(55),
            cpu_temp_c: Some(50),
        };
        assert_eq!(
            evaluate_auto(&cfg, &ctx_ac, Some(&manual_bat), None, 1000, ForceMode::Off),
            AutoDecision::Apply {
                profile: "ac-performance".to_string(),
                trigger_name: "on-ac".to_string(),
                force: ForceMode::Off,
                active_workload: None,
                last_workload_epoch: None,
            }
        );
    }

    #[test]
    fn evaluate_auto_skips_when_already_active_unless_forced() {
        let cfg = default_config();
        let auto_ac = RuntimeState {
            active_profile: "ac-performance".to_string(),
            source: ApplySource::Auto,
            ac_online: true,
            active_workload: None,
            last_workload_epoch: None,
        };
        let ctx_ac = TriggerContext {
            ac_online: true,
            battery_capacity_pct: Some(100),
            cpu_temp_c: Some(48),
        };

        assert_eq!(
            evaluate_auto(&cfg, &ctx_ac, Some(&auto_ac), None, 1000, ForceMode::Off),
            AutoDecision::AlreadyActive {
                profile: "ac-performance".to_string()
            }
        );
        assert_eq!(
            evaluate_auto(&cfg, &ctx_ac, Some(&auto_ac), None, 1000, ForceMode::Force),
            AutoDecision::Apply {
                profile: "ac-performance".to_string(),
                trigger_name: "on-ac".to_string(),
                force: ForceMode::Force,
                active_workload: None,
                last_workload_epoch: None,
            }
        );
    }

    #[test]
    fn workload_detection_overrides_and_holds_during_cooldown() {
        let cfg = default_config();
        let ctx_bat = TriggerContext {
            ac_online: false,
            battery_capacity_pct: Some(70),
            cpu_temp_c: Some(55),
        };
        let wl = DetectedWorkload {
            reason: "process:blender".to_string(),
        };

        assert_eq!(
            evaluate_auto(&cfg, &ctx_bat, None, Some(&wl), 1000, ForceMode::Off),
            AutoDecision::Apply {
                profile: "ac-performance".to_string(),
                trigger_name: "workload:process:blender".to_string(),
                force: ForceMode::Off,
                active_workload: Some("process:blender".to_string()),
                last_workload_epoch: Some(1000),
            }
        );

        let prev_wl = RuntimeState {
            active_profile: "ac-performance".to_string(),
            source: ApplySource::Auto,
            ac_online: false,
            active_workload: Some("process:blender".to_string()),
            last_workload_epoch: Some(1000),
        };
        assert_eq!(
            evaluate_auto(&cfg, &ctx_bat, Some(&prev_wl), None, 1030, ForceMode::Off),
            AutoDecision::AlreadyActive {
                profile: "ac-performance".to_string()
            }
        );
        assert_eq!(
            evaluate_auto(&cfg, &ctx_bat, Some(&prev_wl), None, 1065, ForceMode::Off),
            AutoDecision::Apply {
                profile: "eco-work".to_string(),
                trigger_name: "on-battery".to_string(),
                force: ForceMode::Off,
                active_workload: None,
                last_workload_epoch: None,
            }
        );
    }

    #[test]
    fn protected_processes_exclude_compositor_system_daemons_and_target_apps() {
        let holders = vec![
            ProcessHolder {
                pid: 1421,
                uid: 143,
                comm: "nvidia-persiste".to_string(),
            },
            ProcessHolder {
                pid: 1427,
                uid: 0,
                comm: "systemd-logind".to_string(),
            },
            ProcessHolder {
                pid: 3510,
                uid: 1000,
                comm: "umbriel".to_string(),
            },
            ProcessHolder {
                pid: 3659,
                uid: 1000,
                comm: "noctalia".to_string(),
            },
            ProcessHolder {
                pid: 3662,
                uid: 1000,
                comm: "gsr-ui".to_string(),
            },
            ProcessHolder {
                pid: 3698,
                uid: 1000,
                comm: "Xwayland".to_string(),
            },
            ProcessHolder {
                pid: 3673,
                uid: 1000,
                comm: "discord-phoenix".to_string(),
            },
        ];
        let (targets, protected) =
            partition_dgpu_holders(holders, &default_protected_processes(), 99999);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].comm, "gsr-ui");
        assert_eq!(targets[1].comm, "discord-phoenix");
        assert_eq!(protected.len(), 5);
        assert!(protected.iter().any(|h| h.comm == "systemd-logind"));
        assert!(protected.iter().any(|h| h.comm == "nvidia-persiste"));
        assert!(protected.iter().any(|h| h.comm == "umbriel"));
        assert!(protected.iter().any(|h| h.comm == "noctalia"));
        assert!(protected.iter().any(|h| h.comm == "Xwayland"));
    }
}
