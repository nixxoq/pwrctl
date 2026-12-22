use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, process, thread};

use serde::{Deserialize, Serialize};

use crate::config::{
    Config, CpuConfig, DEFAULT_PROTECTED_PROCESSES, DGpuConfig, IntelRaplConfig, Profile,
    RyzenAdjConfig, RyzenAdjMode, SystemConfig, TriggerPower, TriggerRule,
};
use crate::error::PwrctlError;
use crate::hardware::{BoostKnob, GpuTopology, HardwareInfo, UNSTABLE_WIFI_DRIVERS};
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
    #[serde(default)]
    pub visual_effects: Option<bool>,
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

pub fn is_ac_online(hw: &HardwareInfo) -> Result<bool, PwrctlError> {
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
    let cpu_temp_c = hw.read_cpu_temp_c().map(|c| c.max(0.0).floor() as u32);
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
    power_ok
        && rule
            .battery_below
            .is_none_or(|b| ctx.battery_capacity_pct.is_some_and(|c| c <= b))
        && rule
            .battery_above
            .is_none_or(|a| ctx.battery_capacity_pct.is_some_and(|c| c >= a))
        && rule
            .temp_above_c
            .is_none_or(|t| ctx.cpu_temp_c.is_some_and(|c| c >= t))
}

fn proc_holds_dgpu(
    fd_dir: &Path,
    is_nvidia: bool,
    card_target: Option<&str>,
    render_target: Option<&str>,
    include_card: bool,
) -> bool {
    let Ok(fds) = fs::read_dir(fd_dir) else {
        return false;
    };
    for fd in fds.flatten() {
        if let Ok(target) = fs::read_link(fd.path())
            && let Some(target_str) = target.to_str()
        {
            if is_nvidia && target_str.starts_with("/dev/nvidia") {
                return true;
            }
            if card_target.is_some_and(|c| target_str == c) {
                return true;
            }
            if (!is_nvidia || include_card) && render_target.is_some_and(|r| target_str == r) {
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
    let render_target = dgpu
        .gpu
        .drm_render
        .as_deref()
        .map(|r| format!("/dev/dri/{r}"));
    for entry in proc_entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut fd_dir = entry.path();
        fd_dir.push("fd");
        if proc_holds_dgpu(
            &fd_dir,
            dgpu.is_nvidia,
            None,
            render_target.as_deref(),
            false,
        ) {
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
    let card_target = dgpu
        .gpu
        .drm_card
        .as_deref()
        .map(|c| format!("/dev/dri/{c}"));
    let render_target = dgpu
        .gpu
        .drm_render
        .as_deref()
        .map(|r| format!("/dev/dri/{r}"));
    for entry in proc_entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let mut proc_path = entry.path();
        proc_path.push("fd");
        if proc_holds_dgpu(
            &proc_path,
            dgpu.is_nvidia,
            card_target.as_deref(),
            render_target.as_deref(),
            true,
        ) {
            proc_path.set_file_name("comm");
            let comm = sysfs::read_trimmed(&proc_path).unwrap_or_else(|| "unknown".to_string());
            proc_path.set_file_name("status");
            let uid = read_proc_real_uid(&proc_path);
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
            Some(path) => reports.push(sysfs::write_sysfs(&path, platform.clone(), mode)),
            None => reports.push(KnobReport::skipped(
                "platform_profile",
                platform.clone(),
                "no platform_profile sysfs node found",
            )),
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

    let topology = hw.gpu_topology;
    // Defense-in-depth: dual-GPU actions require both hybrid topology and two physical GPUs.
    let is_hybrid = hw.is_hybrid() && hw.igpu.is_some() && hw.dgpu.is_some();
    let skip_reason = || format!("ignored in single-GPU mode ({})", topology.as_str());

    reports.extend(wm::sync_wayland_gpu_env(topology, mode));

    if let Some(igpu) = &profile.igpu {
        apply_igpu(igpu, hw, mode, &mut reports);
    }

    let dgpu_managed = is_hybrid
        && profile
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

    if is_hybrid {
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
    } else {
        if let Some(dgpu) = &profile.dgpu
            && let Some(ctrl) = dgpu.rtd3_runtime_pm
        {
            reports.push(KnobReport::skipped(
                "dgpu:rtd3_runtime_pm",
                ctrl.as_str(),
                skip_reason(),
            ));
        }
        ensure_primary_gpu_pm_on(hw, mode, &mut reports);
    }

    let mut applied_visual_effects = None;
    if let Some(wm_cfg) = &profile.wm
        && wm_cfg.enabled.unwrap_or(false)
    {
        let comp = wm_cfg.compositor.as_deref().unwrap_or("auto");
        if wm_cfg.detach_dgpu_outputs.unwrap_or(false) {
            if is_hybrid && let Some(dgpu_hw) = &hw.dgpu {
                if let Some(dgpu_card) = dgpu_hw.gpu.drm_card.as_deref() {
                    reports.push(wm::run_wm_hook(
                        &["detach-dgpu-outputs", comp, dgpu_card],
                        mode,
                    ));
                } else {
                    reports.push(KnobReport::skipped(
                        "wm-hook:detach-dgpu-outputs",
                        comp.to_string(),
                        "dGPU has no DRM card node",
                    ));
                }
            } else {
                reports.push(KnobReport::skipped(
                    "wm-hook:detach-dgpu-outputs",
                    comp.to_string(),
                    skip_reason(),
                ));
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
        if let Some(gpu_env) = &wm_cfg.gpu_env {
            if is_hybrid {
                let vk_id = hw
                    .igpu
                    .as_ref()
                    .map_or_else(String::new, |g| g.vk_device_id());
                reports.push(wm::run_wm_hook(&["set-gpu-env", gpu_env, &vk_id], mode));
            } else {
                reports.push(KnobReport::skipped(
                    "wm-hook:set-gpu-env",
                    gpu_env.clone(),
                    skip_reason(),
                ));
            }
        }
        if let Some(effects_on) = wm_cfg.visual_effects {
            let state_arg = if effects_on { "on" } else { "off" };
            reports.push(wm::run_wm_hook(&["set-effects", comp, state_arg], mode));
            applied_visual_effects = Some(effects_on);
        }
    }

    if use_force {
        if is_hybrid {
            apply_dgpu_force(profile.dgpu.as_ref(), hw, mode, &mut reports);
        } else {
            reports.push(KnobReport::skipped(
                "dgpu:force_sleep",
                "disabled",
                skip_reason(),
            ));
        }
    }

    if let Some(sys) = &profile.system {
        apply_system(sys, hw, is_hybrid, dgpu_managed, mode, &mut reports);
    }

    if let Some(disp) = &profile.display
        && let Some(pct) = disp.brightness_percent
    {
        apply_brightness(pct, hw, mode, &mut reports);
    }

    if mode == ApplyMode::Live {
        let ac_online = is_ac_online(hw).unwrap_or(true);
        let prev_effects = read_runtime_state().and_then(|s| s.visual_effects);
        write_runtime_state(&RuntimeState {
            active_profile: profile_name.to_string(),
            source,
            ac_online,
            active_workload: ctx.active_workload.clone(),
            last_workload_epoch: ctx.last_workload_epoch,
            visual_effects: applied_visual_effects.or(prev_effects),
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
        reports.push(KnobReport::warning(
            "cpu",
            "",
            "no cpufreq directories found",
        ));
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
        && let Some(knob) = hw.boost_knob
    {
        let val = match knob {
            BoostKnob::AmdBoost => {
                if boost {
                    "1"
                } else {
                    "0"
                }
            }
            // intel_pstate/no_turbo is inverted: 1 disables turbo, 0 enables it.
            BoostKnob::IntelNoTurbo => {
                if boost {
                    "0"
                } else {
                    "1"
                }
            }
        };
        reports.push(sysfs::write_sysfs(knob.path(), val, mode));
    }

    apply_cpu_freq_bounds(&cpu_dirs, cpu.min_freq_khz, cpu.max_freq_khz, mode, reports);
}

fn apply_intel_rapl(
    rapl: &IntelRaplConfig,
    hw: &HardwareInfo,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    let Some(dir) = hw.intel_rapl_dir else {
        return;
    };
    if let Some(pl1_mw) = rapl.pl1_mw {
        let uw = u64::from(pl1_mw) * 1000;
        reports.push(sysfs::write_sysfs(
            &dir.join("constraint_0_power_limit_uw"),
            uw.to_string(),
            mode,
        ));
    }
    if let Some(pl2_mw) = rapl.pl2_mw {
        let uw = u64::from(pl2_mw) * 1000;
        reports.push(sysfs::write_sysfs(
            &dir.join("constraint_1_power_limit_uw"),
            uw.to_string(),
            mode,
        ));
    }
}

fn apply_cpu_freq_bounds(
    cpu_dirs: &[PathBuf],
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
                let order = if min_val > current_max {
                    [
                        ("scaling_max_freq", &max_str, &mut max_warns),
                        ("scaling_min_freq", &min_str, &mut min_warns),
                    ]
                } else {
                    [
                        ("scaling_min_freq", &min_str, &mut min_warns),
                        ("scaling_max_freq", &max_str, &mut max_warns),
                    ]
                };
                for (file, val, warns) in order {
                    if sysfs::write_sysfs(&dir.join(file), val.clone(), mode).outcome
                        == KnobOutcome::Warning
                    {
                        *warns += 1;
                    }
                }
            }
            reports.push(aggregate_cpu_report(
                "cpu*/scaling_min_freq",
                min_str,
                min_warns,
                mode,
            ));
            reports.push(aggregate_cpu_report(
                "cpu*/scaling_max_freq",
                max_str,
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
    let mut skipped_count = 0usize;
    for dir in cpu_dirs {
        match sysfs::write_sysfs(&dir.join(file), value.to_string(), mode).outcome {
            KnobOutcome::Warning => warn_count += 1,
            KnobOutcome::Skipped => skipped_count += 1,
            KnobOutcome::Applied | KnobOutcome::DryRun => {}
        }
    }
    if skipped_count == cpu_dirs.len() {
        return KnobReport::skipped(
            format!("cpu*/{file}"),
            value.to_string(),
            "sysfs knob not exposed by active cpufreq driver",
        );
    }
    aggregate_cpu_report(format!("cpu*/{file}"), value.to_string(), warn_count, mode)
}

fn aggregate_cpu_report(
    target: impl Into<Cow<'static, str>>,
    value: impl Into<Cow<'static, str>>,
    warn_count: usize,
    mode: ApplyMode,
) -> KnobReport {
    if mode == ApplyMode::DryRun {
        return KnobReport::dry_run(target, value, None);
    }
    if warn_count > 0 {
        KnobReport::warning(
            target,
            value,
            format!("{warn_count} CPU(s) returned write error"),
        )
    } else {
        KnobReport::applied(target, value, None)
    }
}

fn apply_ryzenadj(cfg: &RyzenAdjConfig, mode: ApplyMode) -> KnobReport {
    let mut args = Vec::new();
    for (val, flag) in [
        (cfg.stapm_limit_mw, "--stapm-limit"),
        (cfg.slow_limit_mw, "--slow-limit"),
        (cfg.fast_limit_mw, "--fast-limit"),
        (cfg.tctl_temp_c, "--tctl-temp"),
    ] {
        if let Some(v) = val {
            args.push(format!("{flag}={v}"));
        }
    }
    if let Some(adj_mode) = cfg.mode {
        match adj_mode {
            RyzenAdjMode::PowerSaving => args.push("--power-saving".to_string()),
            RyzenAdjMode::MaxPerformance => args.push("--max-performance".to_string()),
        }
    }

    let joined = args.join(" ");
    if args.is_empty() {
        return KnobReport::skipped(RYZENADJ_BIN, "", "no ryzenadj parameters specified");
    }
    if !Path::new(RYZENADJ_BIN).exists() {
        return KnobReport::skipped(RYZENADJ_BIN, joined, "ryzenadj binary not found");
    }
    if mode == ApplyMode::DryRun {
        return KnobReport::dry_run(RYZENADJ_BIN, joined, None);
    }

    match Command::new(RYZENADJ_BIN).args(&args).output() {
        Ok(out) if out.status.success() => KnobReport::applied(RYZENADJ_BIN, joined, None),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                format!("exit status {}", out.status)
            } else {
                stderr
            };
            KnobReport::warning(RYZENADJ_BIN, joined, detail)
        }
        Err(err) => KnobReport::warning(RYZENADJ_BIN, joined, err.to_string()),
    }
}

fn ensure_primary_gpu_pm_on(hw: &HardwareInfo, mode: ApplyMode, reports: &mut Vec<KnobReport>) {
    for addr in hw.protected_primary_gpu_pci_addrs() {
        let ctrl_path = Path::new("/sys/bus/pci/devices")
            .join(addr)
            .join("power/control");
        if sysfs::read_trimmed(&ctrl_path).as_deref() == Some("auto") {
            let mut r = sysfs::write_sysfs(&ctrl_path, "on", mode);
            if r.detail.is_none() {
                r.detail = Some(Cow::Borrowed(
                    "restored primary GPU power/control=on (single-GPU protection)",
                ));
            }
            reports.push(r);
        }
    }
}

fn apply_igpu(
    igpu: &crate::config::IGpuConfig,
    hw: &HardwareInfo,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    if hw.gpu_topology == GpuTopology::DiscreteOnly || hw.igpu.is_none() {
        if igpu.dpm_level.is_some() || igpu.dpm_state.is_some() {
            reports.push(KnobReport::skipped(
                "igpu:dpm",
                "-",
                format!("no active integrated GPU ({})", hw.gpu_topology.as_str()),
            ));
        }
        if let Some(abm) = igpu.panel_power_savings {
            reports.push(KnobReport::skipped(
                "panel_power_savings",
                abm.to_string(),
                format!("no active integrated GPU ({})", hw.gpu_topology.as_str()),
            ));
        }
        return;
    }

    if let Some(card_dev) = hw
        .igpu
        .as_ref()
        .filter(|g| g.vendor_id == "1002")
        .map(|g| Path::new("/sys/bus/pci/devices").join(&g.pci_addr))
    {
        if let Some(level) = &igpu.dpm_level {
            reports.push(sysfs::write_sysfs(
                &card_dev.join("power_dpm_force_performance_level"),
                level.clone(),
                mode,
            ));
        }
        if let Some(state) = &igpu.dpm_state {
            reports.push(sysfs::write_sysfs(
                &card_dev.join("power_dpm_state"),
                state.clone(),
                mode,
            ));
        }
    }

    if let Some(abm) = igpu.panel_power_savings {
        match sysfs::find_edp_abm_path() {
            Some(path) => reports.push(sysfs::write_sysfs(&path, abm.to_string(), mode)),
            None => reports.push(KnobReport::skipped(
                "panel_power_savings",
                abm.to_string(),
                "eDP ABM sysfs node not found",
            )),
        }
    }
}

fn apply_system(
    sys: &SystemConfig,
    hw: &HardwareInfo,
    is_hybrid: bool,
    dgpu_managed: bool,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    if let Some(aspm) = &sys.pcie_aspm {
        reports.push(sysfs::write_sysfs(
            Path::new("/sys/module/pcie_aspm/parameters/policy"),
            aspm.clone(),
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
        let protected_gpu_addrs: HashSet<&str> = if is_hybrid {
            HashSet::new()
        } else {
            hw.protected_primary_gpu_pci_addrs().into_iter().collect()
        };
        let protected_gpu_driver = (!is_hybrid).then(|| hw.primary_gpu_driver()).flatten();

        let mut updated = 0usize;
        let mut skipped = 0usize;
        for mut dev in sysfs::list_pci_devices() {
            let addr = dev.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if protected_gpu_addrs.contains(addr) {
                dev.push("power/control");
                let _ = sysfs::write_sysfs(&dev, "on", mode);
                skipped += 1;
                continue;
            }
            if dgpu_managed
                && hw
                    .dgpu
                    .as_ref()
                    .is_some_and(|d| d.pci_pm_addrs().any(|a| a == addr))
            {
                skipped += 1;
                continue;
            }
            if excl_devices.contains(addr) {
                skipped += 1;
                continue;
            }
            if let Some(drv) = sysfs::read_pci_driver_name(&dev) {
                if protected_gpu_driver.is_some_and(|pd| pd == drv.as_str()) {
                    dev.push("power/control");
                    let _ = sysfs::write_sysfs(&dev, "on", mode);
                    skipped += 1;
                    continue;
                }
                if excl_drivers.contains(drv.as_str()) {
                    // Explicitly restore unstable Wi-Fi drivers to 'on' if another tool left them 'auto'.
                    if UNSTABLE_WIFI_DRIVERS.contains(&drv.as_str()) {
                        dev.push("power/control");
                        let _ = sysfs::write_sysfs(&dev, "on", mode);
                    }
                    skipped += 1;
                    continue;
                }
            }
            dev.push("power/control");
            let r = sysfs::write_sysfs(&dev, pci_pm.as_str(), mode);
            if matches!(r.outcome, KnobOutcome::Applied | KnobOutcome::DryRun) {
                updated += 1;
            }
        }
        reports.push(KnobReport::for_mode(
            mode,
            "pci/*/power/control",
            pci_pm.as_str(),
            Some(Cow::Owned(format!(
                "{updated} devices updated, {skipped} excluded"
            ))),
        ));
    }

    if let Some(sec) = sys.audio_power_save_sec {
        reports.push(sysfs::write_sysfs(
            Path::new("/sys/module/snd_hda_intel/parameters/power_save"),
            sec.to_string(),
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
            target: Cow::Owned(format!("wifi:{iface}")),
            value: Cow::Borrowed(val),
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
        let os_name = entry.file_name();
        if os_name.to_str().is_none_or(|n| n.contains(':')) {
            continue;
        }
        let mut path = entry.path();
        if is_usb_hid_device(&path) {
            hid_skipped += 1;
            continue;
        }
        path.push("power/control");
        if !path.exists() {
            continue;
        }
        let r = sysfs::write_sysfs(&path, val, mode);
        if matches!(r.outcome, KnobOutcome::Applied | KnobOutcome::DryRun) {
            updated += 1;
        }
    }
    reports.push(KnobReport::for_mode(
        mode,
        "usb/*/power/control",
        val,
        Some(Cow::Owned(format!(
            "{updated} devices updated, {hid_skipped} HID excluded"
        ))),
    ));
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
        reports.push(KnobReport::skipped(
            "backlight",
            format!("{percent}%"),
            "no backlight device found",
        ));
        return;
    };
    let Some(max_bl) = sysfs::read_u64(&bl_dir.join("max_brightness")) else {
        return;
    };
    let target_val = ((u64::from(percent) * max_bl) / 100).max(1);
    reports.push(sysfs::write_sysfs(
        &bl_dir.join("brightness"),
        target_val.to_string(),
        mode,
    ));
}

fn partition_dgpu_holders<S: AsRef<str>>(
    holders: Vec<ProcessHolder>,
    protected_list: &[S],
    self_pid: u32,
) -> (Vec<ProcessHolder>, Vec<ProcessHolder>) {
    let protected_set: HashSet<&str> = protected_list.iter().map(AsRef::as_ref).collect();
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

pub fn format_holders(holders: &[ProcessHolder]) -> String {
    let mut out = String::new();
    for (idx, h) in holders.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{}({})", h.comm, h.pid);
    }
    out
}

fn send_signal(pid: u32, sig: &str) {
    let _ = Command::new("/usr/bin/kill")
        .args([sig, &pid.to_string()])
        .status();
}

fn apply_dgpu_force(
    dgpu_cfg: Option<&DGpuConfig>,
    hw: &HardwareInfo,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    if !hw.is_hybrid() || hw.igpu.is_none() {
        return;
    }
    let Some(dgpu_hw) = &hw.dgpu else {
        return;
    };
    let pci_remove_on_fail = dgpu_cfg.and_then(|d| d.pci_remove_on_fail).unwrap_or(false);

    let holders = find_dgpu_holders(hw);
    let (targets, protected) = match dgpu_cfg.and_then(|d| d.protected_processes.as_deref()) {
        Some(custom) => partition_dgpu_holders(holders, custom, process::id()),
        None => partition_dgpu_holders(holders, DEFAULT_PROTECTED_PROCESSES, process::id()),
    };

    if !protected.is_empty() {
        reports.push(KnobReport::skipped(
            "dgpu:protected",
            format_holders(&protected),
            "protected from --force kill",
        ));
    }

    if mode == ApplyMode::DryRun {
        let target_desc: Cow<'static, str> = if targets.is_empty() {
            Cow::Borrowed("none")
        } else {
            Cow::Owned(format_holders(&targets))
        };
        reports.push(KnobReport::dry_run(
            "dgpu:force_kill",
            target_desc,
            Some(Cow::Owned(format!(
                "pci_remove_on_fail={pci_remove_on_fail}"
            ))),
        ));
        return;
    }

    if !targets.is_empty() {
        for target in &targets {
            send_signal(target.pid, "-TERM");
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
                send_signal(target.pid, "-KILL");
                sigkilled.push(target);
            }
        }
        if !sigkilled.is_empty() {
            thread::sleep(Duration::from_millis(300));
        }

        let detail: Cow<'static, str> = if sigkilled.is_empty() {
            Cow::Borrowed("terminated with SIGTERM")
        } else {
            let mut msg = String::from("escalated to SIGKILL for: ");
            for (idx, h) in sigkilled.iter().enumerate() {
                if idx > 0 {
                    msg.push_str(", ");
                }
                let _ = write!(msg, "{}({})", h.comm, h.pid);
            }
            Cow::Owned(msg)
        };
        reports.push(KnobReport::applied(
            "dgpu:force_kill",
            format_holders(&targets),
            Some(detail),
        ));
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
        reports.push(KnobReport::applied(
            "dgpu:sleep",
            "D3cold (suspended)",
            None,
        ));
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
        let detail = "dGPU remained active; removed from PCI bus until rescan";
        let report = if all_ok {
            KnobReport::applied(
                "dgpu:pci_remove",
                format!("removed {}", dgpu_hw.gpu.pci_addr),
                Some(Cow::Borrowed(detail)),
            )
        } else {
            KnobReport::warning(
                "dgpu:pci_remove",
                format!("removed {}", dgpu_hw.gpu.pci_addr),
                detail,
            )
        };
        reports.push(report);
    } else {
        reports.push(KnobReport::warning(
            "dgpu:sleep",
            sysfs::read_trimmed(&rt_path).unwrap_or_else(|| "unknown".to_string()),
            "dGPU still active (protected process may hold GPU device)",
        ));
    }
}

pub fn set_visual_effects(
    enabled: bool,
    compositor: &str,
    hw: &HardwareInfo,
    mode: ApplyMode,
) -> Result<KnobReport, PwrctlError> {
    let state_arg = if enabled { "on" } else { "off" };
    let report = wm::run_wm_hook(&["set-effects", compositor, state_arg], mode);
    if mode == ApplyMode::Live && report.outcome == KnobOutcome::Applied {
        let mut state = read_runtime_state().unwrap_or_else(|| RuntimeState {
            active_profile: "manual".to_string(),
            source: ApplySource::Manual,
            ac_online: is_ac_online(hw).unwrap_or(true),
            active_workload: None,
            last_workload_epoch: None,
            visual_effects: Some(enabled),
        });
        state.visual_effects = Some(enabled);
        let _ = write_runtime_state(&state);
    }
    Ok(report)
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
        assert!(reports.iter().all(|r| r.outcome != KnobOutcome::Applied));
        if profile.ryzenadj.is_some() {
            assert!(reports.iter().any(|r| r.target == RYZENADJ_BIN
                && matches!(r.outcome, KnobOutcome::DryRun | KnobOutcome::Skipped)));
        }
    }

    #[test]
    fn evaluate_auto_respects_manual_until_critical_or_ac_change() {
        use crate::config::default_config_for_hw;
        use crate::hardware::{CpuVendor, DGpuDevice, GpuDevice};

        let hybrid_hw = HardwareInfo {
            machine_name: "Hybrid Laptop".to_string(),
            cpu_vendor: CpuVendor::Amd,
            cpu_model: "AMD Ryzen".to_string(),
            cpu_min_khz: Some(400_000),
            cpu_max_khz: Some(5_000_000),
            cpu_base_khz: None,
            cpu_lowest_nonlinear_khz: None,
            boost_knob: None,
            intel_rapl_dir: None,
            platform_profile_choices: Vec::new(),
            ac_supply_path: None,
            battery_supply_path: None,
            gpu_topology: GpuTopology::Hybrid,
            igpu: Some(GpuDevice {
                pci_addr: "0000:06:00.0".to_string(),
                vendor_id: "1002".to_string(),
                device_id: "1900".to_string(),
                driver: Some("amdgpu".to_string()),
                drm_card: Some("card1".to_string()),
                drm_render: Some("renderD128".to_string()),
                display_name: "AMD Radeon".to_string(),
            }),
            dgpu: Some(DGpuDevice {
                gpu: GpuDevice {
                    pci_addr: "0000:01:00.0".to_string(),
                    vendor_id: "10de".to_string(),
                    device_id: "28a0".to_string(),
                    driver: Some("nvidia".to_string()),
                    drm_card: Some("card0".to_string()),
                    drm_render: Some("renderD129".to_string()),
                    display_name: "NVIDIA RTX".to_string(),
                },
                audio_pci_addr: Some("0000:01:00.1".to_string()),
                parent_bridge_addr: Some("0000:00:01.1".to_string()),
                is_nvidia: true,
            }),
            wifi_devices: Vec::new(),
            internal_output: Some("eDP-1".to_string()),
            internal_refresh_rates: vec![60, 144],
            cpu_temp_source: None,
            apu_power_hwmon: None,
            fan_hwmon: None,
            fan_pwm_path: None,
            fan_pwm_enable_path: None,
            backlight_dir: None,
        };
        let cfg = default_config_for_hw(&hybrid_hw);
        let manual_bat = RuntimeState {
            active_profile: "ultra-eco".to_string(),
            source: ApplySource::Manual,
            ac_online: false,
            active_workload: None,
            last_workload_epoch: None,
            visual_effects: None,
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
            visual_effects: None,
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
            visual_effects: None,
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
            partition_dgpu_holders(holders, DEFAULT_PROTECTED_PROCESSES, 99999);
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

    #[test]
    fn single_gpu_modes_skip_all_dual_gpu_knobs_safely() {
        use crate::config::{IGpuConfig, PciPmControl, WmConfig};
        use crate::hardware::{CpuVendor, DGpuDevice, GpuDevice};

        let aggressive_profile = Profile {
            description: Some("Aggressive hybrid battery profile".to_string()),
            igpu: Some(IGpuConfig {
                dpm_level: Some("low".to_string()),
                dpm_state: Some("battery".to_string()),
                panel_power_savings: Some(2),
            }),
            dgpu: Some(DGpuConfig {
                rtd3_runtime_pm: Some(PciPmControl::Auto),
                force_sleep: Some(true),
                protected_processes: None,
                pci_remove_on_fail: Some(true),
            }),
            wm: Some(WmConfig {
                enabled: Some(true),
                compositor: Some("niri".to_string()),
                detach_dgpu_outputs: Some(true),
                refresh_rate_hz: None,
                output_name: None,
                gpu_env: Some("igpu".to_string()),
                visual_effects: None,
            }),
            ..Profile::default()
        };

        let discrete_hw = HardwareInfo {
            machine_name: "Discrete-Only PC".to_string(),
            cpu_vendor: CpuVendor::Amd,
            cpu_model: "AMD Ryzen 7 7800X3D".to_string(),
            cpu_min_khz: None,
            cpu_max_khz: None,
            cpu_base_khz: None,
            cpu_lowest_nonlinear_khz: None,
            boost_knob: None,
            intel_rapl_dir: None,
            platform_profile_choices: Vec::new(),
            ac_supply_path: None,
            battery_supply_path: None,
            gpu_topology: GpuTopology::DiscreteOnly,
            igpu: None,
            dgpu: Some(DGpuDevice {
                gpu: GpuDevice {
                    pci_addr: "0000:01:00.0".to_string(),
                    vendor_id: "10de".to_string(),
                    device_id: "2704".to_string(),
                    driver: Some("nvidia".to_string()),
                    drm_card: Some("card0".to_string()),
                    drm_render: Some("renderD128".to_string()),
                    display_name: "NVIDIA RTX 4080".to_string(),
                },
                audio_pci_addr: Some("0000:01:00.1".to_string()),
                parent_bridge_addr: Some("0000:00:01.1".to_string()),
                is_nvidia: true,
            }),
            wifi_devices: Vec::new(),
            internal_output: None,
            internal_refresh_rates: Vec::new(),
            cpu_temp_source: None,
            apu_power_hwmon: None,
            fan_hwmon: None,
            fan_pwm_path: None,
            fan_pwm_enable_path: None,
            backlight_dir: None,
        };

        let ctx = ApplyContext {
            source: ApplySource::Manual,
            mode: ApplyMode::DryRun,
            force_mode: ForceMode::Force,
            notify_mode: NotifyMode::Off,
            active_workload: None,
            last_workload_epoch: None,
        };

        let reports = apply_profile("ultra-eco", &aggressive_profile, &discrete_hw, &ctx).unwrap();
        for expected_skip in [
            "igpu:dpm",
            "panel_power_savings",
            "dgpu:rtd3_runtime_pm",
            "wm-hook:detach-dgpu-outputs",
            "wm-hook:set-gpu-env",
            "dgpu:force_sleep",
        ] {
            let found = reports.iter().find(|r| r.target == expected_skip);
            assert!(
                found.is_some_and(|r| r.outcome == KnobOutcome::Skipped),
                "expected {expected_skip} to be Skipped on discrete-only, got {reports:?}"
            );
        }
        assert!(
            !reports.iter().any(|r| r.target == "dgpu:force_kill"),
            "force_kill must never be scheduled on discrete-only"
        );

        let mut uma_hw = discrete_hw.clone();
        uma_hw.gpu_topology = GpuTopology::IntegratedOnly;
        uma_hw.dgpu = None;
        uma_hw.igpu = Some(GpuDevice {
            pci_addr: "0000:06:00.0".to_string(),
            vendor_id: "1002".to_string(),
            device_id: "1900".to_string(),
            driver: Some("amdgpu".to_string()),
            drm_card: Some("card0".to_string()),
            drm_render: Some("renderD128".to_string()),
            display_name: "AMD Radeon GPU".to_string(),
        });
        let uma_reports = apply_profile("ultra-eco", &aggressive_profile, &uma_hw, &ctx).unwrap();
        for expected_skip in [
            "dgpu:rtd3_runtime_pm",
            "wm-hook:detach-dgpu-outputs",
            "wm-hook:set-gpu-env",
            "dgpu:force_sleep",
        ] {
            let found = uma_reports.iter().find(|r| r.target == expected_skip);
            assert!(
                found.is_some_and(|r| r.outcome == KnobOutcome::Skipped),
                "expected {expected_skip} to be Skipped on UMA-only, got {uma_reports:?}"
            );
        }
    }
}
