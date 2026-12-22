use std::fmt::{self, Write as _};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fs, thread};

use serde::Serialize;

use crate::hardware::{BoostKnob, GpuTopology, HardwareInfo};
use crate::{apply, sysfs};

const RAPL_CACHE_PATH: &str = "/tmp/pwrctl-rapl.state";

#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    machine_name: String,
    cpu_vendor: &'static str,
    gpu_topology: &'static str,
    is_hybrid: bool,
    has_dgpu: bool,
    dgpu_name: Option<String>,
    igpu_name: Option<String>,
    active_profile: Option<String>,
    profile_source: Option<&'static str>,
    active_workload: Option<String>,
    ac_online: Option<bool>,
    battery_status: Option<String>,
    battery_capacity_pct: Option<u64>,
    battery_power_w: Option<f64>,
    battery_remaining_hours: Option<f64>,
    platform_profile: Option<String>,
    cpu_governor: Option<String>,
    cpu_epp: Option<String>,
    cpu_boost: Option<bool>,
    cpu_min_khz: Option<u64>,
    cpu_max_khz: Option<u64>,
    cpu_avg_cur_mhz: Option<f64>,
    cpu_temp_c: Option<f64>,
    apu_power_w: Option<f64>,
    igpu_temp_c: Option<f64>,
    igpu_freq_mhz: Option<f64>,
    fan1_rpm: Option<u64>,
    fan2_rpm: Option<u64>,
    dgpu_power_state: Option<String>,
    dgpu_runtime_status: Option<String>,
    dgpu_audio_control: Option<String>,
    dgpu_smi_power_w: Option<f64>,
    dgpu_smi_pstate: Option<String>,
    visual_effects: Option<bool>,
    pcie_aspm: Option<String>,
    audio_power_save: Option<String>,
}

pub fn collect_snapshot(hw: &HardwareInfo) -> TelemetrySnapshot {
    let state = apply::read_runtime_state();
    let ac_online = hw
        .ac_supply_path
        .as_ref()
        .and_then(|p| sysfs::read_trimmed(&p.join("online")))
        .map(|v| v == "1");

    let (battery_status, battery_capacity_pct, battery_power_w, battery_remaining_hours) =
        if let Some(bat_dir) = &hw.battery_supply_path {
            let status = sysfs::read_trimmed(&bat_dir.join("status"));
            let cap = sysfs::read_u64(&bat_dir.join("capacity"));
            let power_uw = read_battery_power_uw(bat_dir);
            let power_w = power_uw.map(|uw| uw as f64 / 1_000_000.0);
            let energy_now = sysfs::read_u64(&bat_dir.join("energy_now"));
            let rem = match (status.as_deref(), power_uw, energy_now) {
                (Some("Discharging"), Some(pw), Some(en)) if pw > 0 => Some(en as f64 / pw as f64),
                _ => None,
            };
            (status, cap, power_w, rem)
        } else {
            (None, None, None, None)
        };

    let platform_profile =
        sysfs::find_platform_profile_path().and_then(|p| sysfs::read_trimmed(&p));

    let cpu0 = Path::new("/sys/devices/system/cpu/cpu0/cpufreq");
    let cpu_governor = sysfs::read_trimmed(&cpu0.join("scaling_governor"));
    let cpu_epp = sysfs::read_trimmed(&cpu0.join("energy_performance_preference"));
    let cpu_boost = hw.boost_knob.and_then(|knob| match knob {
        BoostKnob::AmdBoost => sysfs::read_trimmed(knob.path()).map(|v| v == "1"),
        BoostKnob::IntelNoTurbo => sysfs::read_trimmed(knob.path()).map(|v| v == "0"),
    });
    let cpu_min_khz = sysfs::read_u64(&cpu0.join("scaling_min_freq"));
    let cpu_max_khz = sysfs::read_u64(&cpu0.join("scaling_max_freq"));
    let cpu_avg_cur_mhz = read_avg_cpu_mhz();

    let cpu_temp_c = hw.read_cpu_temp_c();

    let apu_power_w = hw
        .apu_power_hwmon
        .as_ref()
        .and_then(|d| sysfs::read_u64(&d.join("power1_average")))
        .map(|uw| uw as f64 / 1_000_000.0)
        .or_else(|| hw.intel_rapl_dir.and_then(read_intel_rapl_power_w));
    let igpu_temp_c = hw
        .apu_power_hwmon
        .as_ref()
        .and_then(|d| sysfs::read_i64(&d.join("temp1_input")))
        .map(|mc| mc as f64 / 1000.0);
    let igpu_freq_mhz = hw
        .apu_power_hwmon
        .as_ref()
        .and_then(|d| sysfs::read_u64(&d.join("freq1_input")))
        .map(|hz| hz as f64 / 1_000_000.0);

    let fan1_rpm = hw
        .fan_hwmon
        .as_ref()
        .and_then(|d| sysfs::read_u64(&d.join("fan1_input")));
    let fan2_rpm = hw
        .fan_hwmon
        .as_ref()
        .and_then(|d| sysfs::read_u64(&d.join("fan2_input")));

    let (
        dgpu_power_state,
        dgpu_runtime_status,
        dgpu_audio_control,
        dgpu_smi_power_w,
        dgpu_smi_pstate,
    ) = if let Some(dgpu) = &hw.dgpu {
        let dgpu_dir = Path::new("/sys/bus/pci/devices").join(&dgpu.gpu.pci_addr);
        let pstate = sysfs::read_trimmed(&dgpu_dir.join("power_state"));
        let rt = sysfs::read_trimmed(&dgpu_dir.join("power/runtime_status"));

        let aud_ctrl = dgpu.audio_pci_addr.as_ref().and_then(|aud_addr| {
            let aud_dir = Path::new("/sys/bus/pci/devices").join(aud_addr);
            sysfs::read_trimmed(&aud_dir.join("power/control"))
        });

        let (smi_w, smi_ps) = query_nvidia_smi_if_active(hw, "power.draw,pstate")
            .map_or((None, None), |line| parse_nvidia_smi_csv(&line));
        (pstate, rt, aud_ctrl, smi_w, smi_ps)
    } else {
        (None, None, None, None, None)
    };

    let visual_effects = state
        .as_ref()
        .and_then(|s| s.visual_effects)
        .or_else(detect_effects_file_state);

    let pcie_aspm = sysfs::read_trimmed(Path::new("/sys/module/pcie_aspm/parameters/policy"))
        .map(|raw| extract_active_bracketed(&raw).to_string());
    let audio_power_save =
        sysfs::read_trimmed(Path::new("/sys/module/snd_hda_intel/parameters/power_save"));

    TelemetrySnapshot {
        machine_name: hw.machine_name.clone(),
        cpu_vendor: hw.cpu_vendor.as_str(),
        gpu_topology: hw.gpu_topology.as_str(),
        is_hybrid: hw.is_hybrid(),
        has_dgpu: hw.dgpu.is_some(),
        dgpu_name: hw.dgpu.as_ref().map(|d| d.gpu.display_name.clone()),
        igpu_name: hw.igpu.as_ref().map(|g| g.display_name.clone()),
        active_profile: state.as_ref().map(|s| s.active_profile.clone()),
        profile_source: state.as_ref().map(|s| s.source.as_str()),
        active_workload: state.and_then(|s| s.active_workload),
        ac_online,
        battery_status,
        battery_capacity_pct,
        battery_power_w,
        battery_remaining_hours,
        platform_profile,
        cpu_governor,
        cpu_epp,
        cpu_boost,
        cpu_min_khz,
        cpu_max_khz,
        cpu_avg_cur_mhz,
        cpu_temp_c,
        apu_power_w,
        igpu_temp_c,
        igpu_freq_mhz,
        fan1_rpm,
        fan2_rpm,
        dgpu_power_state,
        dgpu_runtime_status,
        dgpu_audio_control,
        dgpu_smi_power_w,
        dgpu_smi_pstate,
        visual_effects,
        pcie_aspm,
        audio_power_save,
    }
}

fn detect_effects_file_state() -> Option<bool> {
    let config_dir = crate::config::resolve_user_config_dir()?;
    let config_root = config_dir.parent()?;
    if let Ok(raw) = fs::read_to_string(config_root.join("niri/pwrctl-effects.kdl")) {
        return Some(!raw.contains("animations {\n    off\n}"));
    }
    if let Ok(raw) = fs::read_to_string(config_root.join("mango/pwrctl-effects.conf")) {
        return Some(!raw.contains("animations=0"));
    }
    None
}

fn compute_rapl_watts(
    prev_energy_uj: u64,
    curr_energy_uj: u64,
    max_range_uj: Option<u64>,
    elapsed_ns: u128,
) -> Option<f64> {
    if elapsed_ns == 0 {
        return None;
    }
    let delta_uj = if curr_energy_uj >= prev_energy_uj {
        curr_energy_uj - prev_energy_uj
    } else if let Some(max_range) = max_range_uj
        && max_range > prev_energy_uj
    {
        (max_range - prev_energy_uj) + curr_energy_uj
    } else {
        return None;
    };
    let watts = (delta_uj as f64 * 1_000.0) / elapsed_ns as f64;
    if watts.is_finite() && (0.0..=250.0).contains(&watts) {
        Some(watts)
    } else {
        None
    }
}

fn now_epoch_ns() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}

fn read_intel_rapl_power_w(rapl_dir: &Path) -> Option<f64> {
    let energy_path = rapl_dir.join("energy_uj");
    let curr_energy = sysfs::read_u64(&energy_path)?;
    let max_range = sysfs::read_u64(&rapl_dir.join("max_energy_range_uj"));
    let now_ns = now_epoch_ns();

    let prev = fs::read_to_string(RAPL_CACHE_PATH).ok().and_then(|raw| {
        let mut parts = raw.split_whitespace();
        let ts = parts.next()?.parse::<u128>().ok()?;
        let energy = parts.next()?.parse::<u64>().ok()?;
        Some((ts, energy))
    });

    let _ = fs::write(RAPL_CACHE_PATH, format!("{now_ns} {curr_energy}\n"));

    if let Some((prev_ts, prev_energy)) = prev
        && let Some(elapsed_ns) = now_ns.checked_sub(prev_ts)
        && (50_000_000..=15_000_000_000).contains(&elapsed_ns)
        && let Some(w) = compute_rapl_watts(prev_energy, curr_energy, max_range, elapsed_ns)
    {
        return Some(w);
    }

    thread::sleep(Duration::from_millis(50));
    let next_energy = sysfs::read_u64(&energy_path)?;
    let next_ns = now_epoch_ns();
    let _ = fs::write(RAPL_CACHE_PATH, format!("{next_ns} {next_energy}\n"));
    let elapsed_ns = next_ns.checked_sub(now_ns)?;
    compute_rapl_watts(curr_energy, next_energy, max_range, elapsed_ns)
}

fn read_battery_power_uw(bat_dir: &Path) -> Option<u64> {
    if let Some(pw) = sysfs::read_u64(&bat_dir.join("power_now")) {
        return Some(pw);
    }
    let current_ua = sysfs::read_u64(&bat_dir.join("current_now"))?;
    let voltage_uv = sysfs::read_u64(&bat_dir.join("voltage_now"))?;
    Some((u128::from(current_ua) * u128::from(voltage_uv) / 1_000_000) as u64)
}

fn read_avg_cpu_mhz() -> Option<f64> {
    let dirs = sysfs::list_online_cpu_dirs();
    let mut sum_khz = 0u64;
    let mut count = 0u64;
    for dir in dirs {
        if let Some(khz) = sysfs::read_u64(&dir.join("scaling_cur_freq")) {
            sum_khz += khz;
            count += 1;
        }
    }
    if count == 0 {
        None
    } else {
        Some((sum_khz as f64 / count as f64) / 1000.0)
    }
}

pub fn query_nvidia_smi_if_active(hw: &HardwareInfo, query_fields: &str) -> Option<String> {
    if matches!(
        hw.gpu_topology,
        GpuTopology::IntegratedOnly | GpuTopology::None
    ) {
        return None;
    }
    let dgpu = hw.dgpu.as_ref()?;
    if !dgpu.is_nvidia {
        return None;
    }
    if hw.is_hybrid() {
        let rt_path = Path::new("/sys/bus/pci/devices")
            .join(&dgpu.gpu.pci_addr)
            .join("power/runtime_status");
        // Calling nvidia-smi without active clients resets the RTD3 idle timer in Hybrid mode.
        if sysfs::read_trimmed(&rt_path).as_deref() != Some("active")
            || !apply::has_active_dgpu_clients(hw)
        {
            return None;
        }
    }
    let out = Command::new("nvidia-smi")
        .args([
            &format!("--query-gpu={query_fields}"),
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn parse_nvidia_smi_csv(line: &str) -> (Option<f64>, Option<String>) {
    let mut parts = line.split(',').map(str::trim);
    let power = parts.next().and_then(|p| p.parse::<f64>().ok());
    let pstate = parts
        .next()
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    (power, pstate)
}

pub fn extract_active_bracketed(raw: &str) -> &str {
    if let Some(start) = raw.find('[')
        && let Some(end) = raw[start + 1..].find(']')
    {
        return &raw[start + 1..start + 1 + end];
    }
    raw
}

struct OptFmt<T, F>(Option<T>, &'static str, F);

impl<T: Copy, F: Fn(T, &mut fmt::Formatter<'_>) -> fmt::Result> fmt::Display for OptFmt<T, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(v) => (self.2)(v, f),
            None => f.write_str(self.1),
        }
    }
}

fn opt_fmt<T: Copy, F: Fn(T, &mut fmt::Formatter<'_>) -> fmt::Result>(
    val: Option<T>,
    fallback: &'static str,
    f: F,
) -> OptFmt<T, F> {
    OptFmt(val, fallback, f)
}

pub fn format_snapshot(snap: &TelemetrySnapshot) -> String {
    let mut out = String::with_capacity(512);
    let profile_str = snap
        .active_profile
        .as_deref()
        .unwrap_or("none (not applied yet)");
    let source_str = snap.profile_source.unwrap_or("-");
    let ac_str = match snap.ac_online {
        Some(true) => "AC (online)",
        Some(false) => "Battery",
        None => "Unknown",
    };

    let _ = writeln!(
        out,
        "pwrctl status | {} | Profile: {profile_str} ({source_str}) | Power: {ac_str}",
        snap.machine_name
    );
    if let Some(wl) = &snap.active_workload {
        let _ = writeln!(out, "Workload  : {wl}");
    }
    out.push_str("------------------------------------------------------------------------\n");

    let bat_pct = opt_fmt(snap.battery_capacity_pct, "N/A", |c, f| write!(f, "{c}%"));
    let bat_stat = snap.battery_status.as_deref().unwrap_or("N/A");
    let bat_w = opt_fmt(snap.battery_power_w, "N/A", |w, f| write!(f, "{w:.2} W"));
    let bat_rem = opt_fmt(snap.battery_remaining_hours, "-", |h, f| {
        write!(f, "{h:.1} h")
    });
    let _ = writeln!(
        out,
        "Battery   : {bat_pct} ({bat_stat}) | Draw: {bat_w} | Est: {bat_rem}"
    );

    let apu_w = opt_fmt(snap.apu_power_w, "N/A", |w, f| write!(f, "{w:.2} W"));
    let cpu_t = opt_fmt(snap.cpu_temp_c, "N/A", |t, f| write!(f, "{t:.1} C"));
    let igpu_t = opt_fmt(snap.igpu_temp_c, "N/A", |t, f| write!(f, "{t:.1} C"));
    let igpu_mhz = opt_fmt(snap.igpu_freq_mhz, "N/A", |m, f| write!(f, "{m:.0} MHz"));
    let _ = writeln!(
        out,
        "APU / iGPU: Pkg {apu_w} | CPU {cpu_t} | iGPU {igpu_t} @ {igpu_mhz}"
    );

    let fan1 = opt_fmt(snap.fan1_rpm, "N/A", |r, f| write!(f, "{r} RPM"));
    let fan2 = opt_fmt(snap.fan2_rpm, "N/A", |r, f| write!(f, "{r} RPM"));
    let plat = snap.platform_profile.as_deref().unwrap_or("N/A");
    let _ = writeln!(
        out,
        "Thermal   : Platform={plat} | Fan1={fan1} | Fan2={fan2}"
    );

    let epp = snap.cpu_epp.as_deref().unwrap_or("N/A");
    let gov = snap.cpu_governor.as_deref().unwrap_or("N/A");
    let boost = match snap.cpu_boost {
        Some(true) => "on",
        Some(false) => "off",
        None => "N/A",
    };
    let avg_mhz = opt_fmt(snap.cpu_avg_cur_mhz, "N/A", |m, f| write!(f, "{m:.0}"));
    let min_mhz = opt_fmt(snap.cpu_min_khz, "N/A", |k, f| write!(f, "{}", k / 1000));
    let max_mhz = opt_fmt(snap.cpu_max_khz, "N/A", |k, f| write!(f, "{}", k / 1000));
    let _ = writeln!(
        out,
        "CPU       : {gov} / EPP={epp} | boost={boost} | {avg_mhz} MHz (bounds {min_mhz}..{max_mhz})"
    );

    if snap.has_dgpu {
        let dgpu_label = snap.dgpu_name.as_deref().unwrap_or("dGPU");
        if snap.is_hybrid {
            let dgpu_d = snap.dgpu_power_state.as_deref().unwrap_or("N/A");
            let dgpu_rt = snap.dgpu_runtime_status.as_deref().unwrap_or("N/A");
            let aud_ctrl = snap.dgpu_audio_control.as_deref().unwrap_or("N/A");
            let _ = write!(out, "dGPU      : {dgpu_label} | {dgpu_d} ({dgpu_rt}) | ");
            match (
                dgpu_rt,
                snap.dgpu_smi_power_w,
                snap.dgpu_smi_pstate.as_deref(),
            ) {
                ("suspended", _, _) => out.push_str("0.00 W (sleeping)"),
                (_, Some(w), Some(ps)) => {
                    let _ = write!(out, "{w:.2} W ({ps})");
                }
                (_, Some(w), None) => {
                    let _ = write!(out, "{w:.2} W");
                }
                ("active", None, _) => out.push_str("idling -> D3cold"),
                _ => out.push_str("N/A"),
            }
            let _ = writeln!(out, " | Audio PM={aud_ctrl}");
        } else {
            let _ = write!(out, "dGPU      : {dgpu_label} (primary, discrete-only) | ");
            match (snap.dgpu_smi_power_w, snap.dgpu_smi_pstate.as_deref()) {
                (Some(w), Some(ps)) => {
                    let _ = writeln!(out, "{w:.2} W ({ps})");
                }
                (Some(w), None) => {
                    let _ = writeln!(out, "{w:.2} W");
                }
                _ => out.push_str("active\n"),
            }
        }
    }

    if let Some(fx) = snap.visual_effects {
        let _ = writeln!(
            out,
            "Visual FX : {}",
            if fx {
                "on (restored)"
            } else {
                "off (eco mode)"
            }
        );
    }

    let aspm = snap.pcie_aspm.as_deref().unwrap_or("N/A");
    let hda_ps = snap.audio_power_save.as_deref().unwrap_or("N/A");
    let _ = writeln!(
        out,
        "System    : PCIe ASPM={aspm} | snd_hda_intel power_save={hda_ps}"
    );
    out
}

#[derive(Serialize)]
struct SnapshotJson<'a> {
    machine_name: &'a str,
    cpu_vendor: &'a str,
    gpu_topology: &'a str,
    is_hybrid: bool,
    has_dgpu: bool,
    dgpu_name: Option<&'a str>,
    igpu_name: Option<&'a str>,
    active_profile: Option<&'a str>,
    profile_source: Option<&'a str>,
    active_workload: Option<&'a str>,
    ac_online: Option<bool>,
    battery_status: Option<&'a str>,
    battery_capacity_pct: Option<u64>,
    battery_power_w: Option<f64>,
    battery_remaining_hours: Option<f64>,
    apu_power_w: Option<f64>,
    cpu_temp_c: Option<f64>,
    platform_profile: Option<&'a str>,
    cpu_epp: Option<&'a str>,
    cpu_boost: Option<bool>,
    cpu_avg_cur_mhz: Option<f64>,
    fan1_rpm: Option<u64>,
    fan2_rpm: Option<u64>,
    dgpu_power_state: Option<&'a str>,
    dgpu_runtime_status: Option<&'a str>,
    dgpu_smi_power_w: Option<f64>,
    dgpu_smi_pstate: Option<&'a str>,
    visual_effects: Option<bool>,
    pcie_aspm: Option<&'a str>,
}

fn round2(val: Option<f64>) -> Option<f64> {
    val.map(|n| (n * 100.0).round() / 100.0)
}

pub fn format_snapshot_json(snap: &TelemetrySnapshot) -> String {
    let payload = SnapshotJson {
        machine_name: &snap.machine_name,
        cpu_vendor: snap.cpu_vendor,
        gpu_topology: snap.gpu_topology,
        is_hybrid: snap.is_hybrid,
        has_dgpu: snap.has_dgpu,
        dgpu_name: snap.dgpu_name.as_deref(),
        igpu_name: snap.igpu_name.as_deref(),
        active_profile: snap.active_profile.as_deref(),
        profile_source: snap.profile_source,
        active_workload: snap.active_workload.as_deref(),
        ac_online: snap.ac_online,
        battery_status: snap.battery_status.as_deref(),
        battery_capacity_pct: snap.battery_capacity_pct,
        battery_power_w: round2(snap.battery_power_w),
        battery_remaining_hours: round2(snap.battery_remaining_hours),
        apu_power_w: round2(snap.apu_power_w),
        cpu_temp_c: round2(snap.cpu_temp_c),
        platform_profile: snap.platform_profile.as_deref(),
        cpu_epp: snap.cpu_epp.as_deref(),
        cpu_boost: snap.cpu_boost,
        cpu_avg_cur_mhz: round2(snap.cpu_avg_cur_mhz),
        fan1_rpm: snap.fan1_rpm,
        fan2_rpm: snap.fan2_rpm,
        dgpu_power_state: snap.dgpu_power_state.as_deref(),
        dgpu_runtime_status: snap.dgpu_runtime_status.as_deref(),
        dgpu_smi_power_w: round2(snap.dgpu_smi_power_w),
        dgpu_smi_pstate: snap.dgpu_smi_pstate.as_deref(),
        visual_effects: snap.visual_effects,
        pcie_aspm: snap.pcie_aspm.as_deref(),
    };
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
}

pub fn run_watch(interval_secs: u64, hw: &HardwareInfo) {
    let sleep_dur = Duration::from_secs(interval_secs.max(1));
    loop {
        let snap = collect_snapshot(hw);
        print!("\x1b[2J\x1b[H{}", format_snapshot(&snap));
        println!(
            "\nRefreshing every {}s (Ctrl-C to exit)...",
            interval_secs.max(1)
        );
        thread::sleep(sleep_dur);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_active_bracketed_parses_aspm_policy() {
        assert_eq!(
            extract_active_bracketed("[default] performance powersave powersupersave"),
            "default"
        );
        assert_eq!(
            extract_active_bracketed("default performance powersave [powersupersave]"),
            "powersupersave"
        );
    }

    #[test]
    fn parse_nvidia_smi_csv_parses_power_and_pstate() {
        let (power, pstate) = parse_nvidia_smi_csv("1.62, P8");
        assert_eq!(power, Some(1.62));
        assert_eq!(pstate.as_deref(), Some("P8"));
    }

    #[test]
    fn compute_rapl_watts_handles_normal_and_wraparound() {
        let normal = compute_rapl_watts(1_000_000, 16_000_000, Some(100_000_000), 1_000_000_000);
        assert_eq!(normal, Some(15.0));

        let wrapped = compute_rapl_watts(95_000_000, 5_000_000, Some(100_000_000), 1_000_000_000);
        assert_eq!(wrapped, Some(10.0));
    }

    #[test]
    fn discrete_only_snapshot_omits_d3cold_and_exposes_topology_in_json() {
        let snap = TelemetrySnapshot {
            machine_name: "Desktop PC".to_string(),
            cpu_vendor: "AMD",
            gpu_topology: "discrete_only",
            is_hybrid: false,
            has_dgpu: true,
            dgpu_name: Some("NVIDIA GeForce RTX 4080".to_string()),
            igpu_name: None,
            active_profile: Some("ac-performance".to_string()),
            profile_source: Some("auto"),
            active_workload: None,
            ac_online: Some(true),
            battery_status: None,
            battery_capacity_pct: None,
            battery_power_w: None,
            battery_remaining_hours: None,
            platform_profile: None,
            cpu_governor: Some("powersave".to_string()),
            cpu_epp: Some("balance_performance".to_string()),
            cpu_boost: Some(true),
            cpu_min_khz: Some(400_000),
            cpu_max_khz: Some(5_050_000),
            cpu_avg_cur_mhz: Some(3600.0),
            cpu_temp_c: Some(48.0),
            apu_power_w: None,
            igpu_temp_c: None,
            igpu_freq_mhz: None,
            fan1_rpm: None,
            fan2_rpm: None,
            dgpu_power_state: Some("D0".to_string()),
            dgpu_runtime_status: Some("active".to_string()),
            dgpu_audio_control: Some("on".to_string()),
            dgpu_smi_power_w: Some(18.5),
            dgpu_smi_pstate: Some("P8".to_string()),
            visual_effects: Some(true),
            pcie_aspm: Some("default".to_string()),
            audio_power_save: Some("0".to_string()),
        };

        let human = format_snapshot(&snap);
        assert!(human.contains("NVIDIA GeForce RTX 4080 (primary, discrete-only) | 18.50 W (P8)"));
        assert!(!human.contains("D3cold"));

        let json = format_snapshot_json(&snap);
        assert!(json.contains("\"gpu_topology\": \"discrete_only\""));
        assert!(json.contains("\"is_hybrid\": false"));
        assert!(json.contains("\"has_dgpu\": true"));
    }
}
