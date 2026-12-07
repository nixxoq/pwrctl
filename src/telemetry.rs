use std::path::Path;
use std::process::Command;
use std::time::Duration;
use std::{fmt, thread};

use crate::hardware::{BoostKnob, HardwareInfo};
use crate::{apply, sysfs};

#[derive(Debug, Clone)]
pub struct TelemetrySnapshot {
    machine_name: String,
    has_dgpu: bool,
    dgpu_name: Option<String>,
    igpu_name: Option<String>,
    active_profile: Option<String>,
    profile_source: Option<String>,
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
    let cpu_boost = hw.boost_knob.as_ref().and_then(|knob| match knob {
        BoostKnob::AmdBoost(p) => sysfs::read_trimmed(p).map(|v| v == "1"),
        BoostKnob::IntelNoTurbo(p) => sysfs::read_trimmed(p).map(|v| v == "0"),
    });
    let cpu_min_khz = sysfs::read_u64(&cpu0.join("scaling_min_freq"));
    let cpu_max_khz = sysfs::read_u64(&cpu0.join("scaling_max_freq"));
    let cpu_avg_cur_mhz = read_avg_cpu_mhz();

    let cpu_temp_c = hw
        .cpu_temp_hwmon
        .as_ref()
        .and_then(|d| sysfs::read_i64(&d.join("temp1_input")))
        .map(|mc| mc as f64 / 1000.0);

    let apu_power_w = hw
        .apu_power_hwmon
        .as_ref()
        .and_then(|d| sysfs::read_u64(&d.join("power1_average")))
        .map(|uw| uw as f64 / 1_000_000.0);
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

    let pcie_aspm = sysfs::read_trimmed(Path::new("/sys/module/pcie_aspm/parameters/policy"))
        .map(|raw| extract_active_bracketed(&raw));
    let audio_power_save =
        sysfs::read_trimmed(Path::new("/sys/module/snd_hda_intel/parameters/power_save"));

    TelemetrySnapshot {
        machine_name: hw.machine_name.clone(),
        has_dgpu: hw.dgpu.is_some(),
        dgpu_name: hw.dgpu.as_ref().map(|d| d.gpu.display_name.clone()),
        igpu_name: hw.igpu.as_ref().map(|g| g.display_name.clone()),
        active_profile: state.as_ref().map(|s| s.active_profile.clone()),
        profile_source: state.as_ref().map(|s| s.source.as_str().to_string()),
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
        pcie_aspm,
        audio_power_save,
    }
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
    let dgpu = hw.dgpu.as_ref()?;
    if !dgpu.is_nvidia {
        return None;
    }
    let rt_path = Path::new("/sys/bus/pci/devices")
        .join(&dgpu.gpu.pci_addr)
        .join("power/runtime_status");
    // Calling nvidia-smi without active clients resets the RTD3 idle timer.
    if sysfs::read_trimmed(&rt_path).as_deref() != Some("active")
        || !apply::has_active_dgpu_clients(hw)
    {
        return None;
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

pub fn extract_active_bracketed(raw: &str) -> String {
    if let Some(start) = raw.find('[')
        && let Some(end) = raw[start + 1..].find(']')
    {
        return raw[start + 1..start + 1 + end].to_string();
    }
    raw.to_string()
}

pub fn format_snapshot(snap: &TelemetrySnapshot) -> String {
    let mut out = String::new();
    let profile_str = snap
        .active_profile
        .as_deref()
        .unwrap_or("none (not applied yet)");
    let source_str = snap.profile_source.as_deref().unwrap_or("-");
    let ac_str = match snap.ac_online {
        Some(true) => "AC (online)",
        Some(false) => "Battery",
        None => "Unknown",
    };

    out.push_str(&format!(
        "pwrctl status | {} | Profile: {profile_str} ({source_str}) | Power: {ac_str}\n",
        snap.machine_name
    ));
    if let Some(wl) = &snap.active_workload {
        out.push_str(&format!("Workload  : {wl}\n"));
    }
    out.push_str("------------------------------------------------------------------------\n");

    let bat_pct = snap
        .battery_capacity_pct
        .map_or_else(|| "N/A".to_string(), |c| format!("{c}%"));
    let bat_stat = snap.battery_status.as_deref().unwrap_or("N/A");
    let bat_w = snap
        .battery_power_w
        .map_or_else(|| "N/A".to_string(), |w| format!("{w:.2} W"));
    let bat_rem = snap
        .battery_remaining_hours
        .map_or_else(|| "-".to_string(), |h| format!("{h:.1} h"));
    out.push_str(&format!(
        "Battery   : {bat_pct} ({bat_stat}) | Draw: {bat_w} | Est: {bat_rem}\n"
    ));

    let apu_w = snap
        .apu_power_w
        .map_or_else(|| "N/A".to_string(), |w| format!("{w:.2} W"));
    let cpu_t = snap
        .cpu_temp_c
        .map_or_else(|| "N/A".to_string(), |t| format!("{t:.1} C"));
    let igpu_t = snap
        .igpu_temp_c
        .map_or_else(|| "N/A".to_string(), |t| format!("{t:.1} C"));
    let igpu_mhz = snap
        .igpu_freq_mhz
        .map_or_else(|| "N/A".to_string(), |m| format!("{m:.0} MHz"));
    out.push_str(&format!(
        "APU / iGPU: Pkg {apu_w} | CPU {cpu_t} | iGPU {igpu_t} @ {igpu_mhz}\n"
    ));

    let fan1 = snap
        .fan1_rpm
        .map_or_else(|| "N/A".to_string(), |r| format!("{r} RPM"));
    let fan2 = snap
        .fan2_rpm
        .map_or_else(|| "N/A".to_string(), |r| format!("{r} RPM"));
    let plat = snap.platform_profile.as_deref().unwrap_or("N/A");
    out.push_str(&format!(
        "Thermal   : Platform={plat} | Fan1={fan1} | Fan2={fan2}\n"
    ));

    let epp = snap.cpu_epp.as_deref().unwrap_or("N/A");
    let gov = snap.cpu_governor.as_deref().unwrap_or("N/A");
    let boost = match snap.cpu_boost {
        Some(true) => "on",
        Some(false) => "off",
        None => "N/A",
    };
    let avg_mhz = snap
        .cpu_avg_cur_mhz
        .map_or_else(|| "N/A".to_string(), |m| format!("{m:.0}"));
    let min_mhz = snap
        .cpu_min_khz
        .map_or_else(|| "N/A".to_string(), |k| format!("{}", k / 1000));
    let max_mhz = snap
        .cpu_max_khz
        .map_or_else(|| "N/A".to_string(), |k| format!("{}", k / 1000));
    out.push_str(&format!(
        "CPU       : {gov} / EPP={epp} | boost={boost} | {avg_mhz} MHz (bounds {min_mhz}..{max_mhz})\n"
    ));

    if snap.has_dgpu {
        let dgpu_label = snap.dgpu_name.as_deref().unwrap_or("dGPU");
        let dgpu_d = snap.dgpu_power_state.as_deref().unwrap_or("N/A");
        let dgpu_rt = snap.dgpu_runtime_status.as_deref().unwrap_or("N/A");
        let dgpu_smi = match (
            dgpu_rt,
            snap.dgpu_smi_power_w,
            snap.dgpu_smi_pstate.as_deref(),
        ) {
            ("suspended", _, _) => "0.00 W (sleeping)".to_string(),
            (_, Some(w), Some(ps)) => format!("{w:.2} W ({ps})"),
            (_, Some(w), None) => format!("{w:.2} W"),
            ("active", None, _) => "idling -> D3cold".to_string(),
            _ => "N/A".to_string(),
        };
        let aud_ctrl = snap.dgpu_audio_control.as_deref().unwrap_or("N/A");
        out.push_str(&format!(
            "dGPU      : {dgpu_label} | {dgpu_d} ({dgpu_rt}) | {dgpu_smi} | Audio PM={aud_ctrl}\n"
        ));
    }

    let aspm = snap.pcie_aspm.as_deref().unwrap_or("N/A");
    let hda_ps = snap.audio_power_save.as_deref().unwrap_or("N/A");
    out.push_str(&format!(
        "System    : PCIe ASPM={aspm} | snd_hda_intel power_save={hda_ps}\n"
    ));
    out
}

pub fn format_snapshot_json(snap: &TelemetrySnapshot) -> String {
    let mut entries = Vec::new();
    entries.push(json_opt_str("machine_name", Some(&snap.machine_name)));
    entries.push(json_opt_display("has_dgpu", Some(snap.has_dgpu)));
    entries.push(json_opt_str("dgpu_name", snap.dgpu_name.as_deref()));
    entries.push(json_opt_str("igpu_name", snap.igpu_name.as_deref()));
    entries.push(json_opt_str(
        "active_profile",
        snap.active_profile.as_deref(),
    ));
    entries.push(json_opt_str(
        "profile_source",
        snap.profile_source.as_deref(),
    ));
    entries.push(json_opt_str(
        "active_workload",
        snap.active_workload.as_deref(),
    ));
    entries.push(json_opt_display("ac_online", snap.ac_online));
    entries.push(json_opt_str(
        "battery_status",
        snap.battery_status.as_deref(),
    ));
    entries.push(json_opt_display(
        "battery_capacity_pct",
        snap.battery_capacity_pct,
    ));
    entries.push(json_opt_f64("battery_power_w", snap.battery_power_w));
    entries.push(json_opt_f64(
        "battery_remaining_hours",
        snap.battery_remaining_hours,
    ));
    entries.push(json_opt_f64("apu_power_w", snap.apu_power_w));
    entries.push(json_opt_f64("cpu_temp_c", snap.cpu_temp_c));
    entries.push(json_opt_str(
        "platform_profile",
        snap.platform_profile.as_deref(),
    ));
    entries.push(json_opt_str("cpu_epp", snap.cpu_epp.as_deref()));
    entries.push(json_opt_display("cpu_boost", snap.cpu_boost));
    entries.push(json_opt_f64("cpu_avg_cur_mhz", snap.cpu_avg_cur_mhz));
    entries.push(json_opt_display("fan1_rpm", snap.fan1_rpm));
    entries.push(json_opt_display("fan2_rpm", snap.fan2_rpm));
    entries.push(json_opt_str(
        "dgpu_power_state",
        snap.dgpu_power_state.as_deref(),
    ));
    entries.push(json_opt_str(
        "dgpu_runtime_status",
        snap.dgpu_runtime_status.as_deref(),
    ));
    entries.push(json_opt_f64("dgpu_smi_power_w", snap.dgpu_smi_power_w));
    entries.push(json_opt_str(
        "dgpu_smi_pstate",
        snap.dgpu_smi_pstate.as_deref(),
    ));
    entries.push(json_opt_str("pcie_aspm", snap.pcie_aspm.as_deref()));
    format!("{{\n  {}\n}}", entries.join(",\n  "))
}

pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn json_opt_str(key: &str, val: Option<&str>) -> String {
    match val {
        Some(s) => format!("\"{key}\": \"{}\"", json_escape(s)),
        None => format!("\"{key}\": null"),
    }
}

fn json_opt_display<T: fmt::Display>(key: &str, val: Option<T>) -> String {
    match val {
        Some(v) => format!("\"{key}\": {v}"),
        None => format!("\"{key}\": null"),
    }
}

fn json_opt_f64(key: &str, val: Option<f64>) -> String {
    match val {
        Some(n) => format!("\"{key}\": {n:.2}"),
        None => format!("\"{key}\": null"),
    }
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
}
