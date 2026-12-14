use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use crate::sysfs;

pub const UNSTABLE_WIFI_DRIVERS: [&str; 2] = ["mt7921e", "mt7925e"];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CpuVendor {
    Amd,
    Intel,
    Unknown,
}

impl CpuVendor {
    pub fn as_str(self) -> &'static str {
        match self {
            CpuVendor::Amd => "AMD",
            CpuVendor::Intel => "Intel",
            CpuVendor::Unknown => "Unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BoostKnob {
    AmdBoost,
    IntelNoTurbo,
}

impl BoostKnob {
    pub fn path(self) -> &'static Path {
        match self {
            BoostKnob::AmdBoost => Path::new("/sys/devices/system/cpu/cpufreq/boost"),
            BoostKnob::IntelNoTurbo => Path::new("/sys/devices/system/cpu/intel_pstate/no_turbo"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GpuDevice {
    pub pci_addr: String,
    pub vendor_id: String,
    pub device_id: String,
    pub driver: Option<String>,
    pub drm_card: Option<String>,
    pub drm_render: Option<String>,
    pub display_name: String,
}

impl GpuDevice {
    pub fn vk_device_id(&self) -> String {
        format!("{}:{}", self.vendor_id, self.device_id)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DGpuDevice {
    pub gpu: GpuDevice,
    pub audio_pci_addr: Option<String>,
    pub parent_bridge_addr: Option<String>,
    pub is_nvidia: bool,
}

impl DGpuDevice {
    pub fn pci_pm_addrs(&self) -> impl Iterator<Item = &str> {
        [
            Some(self.gpu.pci_addr.as_str()),
            self.audio_pci_addr.as_deref(),
            self.parent_bridge_addr.as_deref(),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CpuTempSource {
    Hwmon(PathBuf),
    ThermalZone(&'static Path),
}

impl CpuTempSource {
    pub fn read_celsius(&self) -> Option<f64> {
        let raw_mc = match self {
            CpuTempSource::Hwmon(dir) => sysfs::read_i64(&dir.join("temp1_input")),
            CpuTempSource::ThermalZone(path) => sysfs::read_i64(path),
        }?;
        Some(raw_mc as f64 / 1000.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HardwareInfo {
    pub machine_name: String,
    pub cpu_vendor: CpuVendor,
    pub cpu_model: String,
    pub cpu_min_khz: Option<u64>,
    pub cpu_max_khz: Option<u64>,
    pub cpu_base_khz: Option<u64>,
    pub cpu_lowest_nonlinear_khz: Option<u64>,
    pub boost_knob: Option<BoostKnob>,
    pub intel_rapl_dir: Option<&'static Path>,
    pub platform_profile_choices: Vec<String>,
    pub ac_supply_path: Option<PathBuf>,
    pub battery_supply_path: Option<PathBuf>,
    pub igpu: Option<GpuDevice>,
    pub dgpu: Option<DGpuDevice>,
    pub wifi_devices: Vec<(String, String)>,
    pub internal_output: Option<String>,
    pub internal_refresh_rates: Vec<u32>,
    pub cpu_temp_source: Option<CpuTempSource>,
    pub apu_power_hwmon: Option<PathBuf>,
    pub fan_hwmon: Option<PathBuf>,
    pub fan_pwm_path: Option<PathBuf>,
    pub fan_pwm_enable_path: Option<PathBuf>,
    pub backlight_dir: Option<PathBuf>,
}

impl HardwareInfo {
    pub fn min_refresh_hz(&self) -> Option<u32> {
        self.internal_refresh_rates.first().copied()
    }

    pub fn max_refresh_hz(&self) -> Option<u32> {
        self.internal_refresh_rates.last().copied()
    }

    pub fn read_cpu_temp_c(&self) -> Option<f64> {
        self.cpu_temp_source
            .as_ref()
            .and_then(CpuTempSource::read_celsius)
    }

    pub fn detect() -> Self {
        let machine_name = detect_machine_name();
        let (cpu_vendor, cpu_model) = detect_cpu_identity();
        let cpu0 = Path::new("/sys/devices/system/cpu/cpu0/cpufreq");
        let cpu_min_khz = sysfs::read_u64(&cpu0.join("cpuinfo_min_freq"));
        let cpu_max_khz = sysfs::read_u64(&cpu0.join("cpuinfo_max_freq"));
        let cpu_base_khz = sysfs::read_u64(&cpu0.join("base_frequency"));
        let cpu_lowest_nonlinear_khz =
            sysfs::read_u64(&cpu0.join("amd_pstate_lowest_nonlinear_freq"));

        let boost_knob = detect_boost_knob();
        let intel_rapl_dir = detect_intel_rapl();
        let platform_profile_choices = sysfs::read_platform_profile_choices();
        let (ac_supply_path, battery_supply_path) = detect_power_supplies();
        let (igpu, dgpu) = detect_gpus();
        let wifi_devices = detect_wifi_devices();
        let internal_output = detect_internal_output();
        let internal_refresh_rates = detect_internal_refresh_rates(internal_output.as_deref());
        let cpu_temp_source = detect_cpu_temp_source();
        let apu_power_hwmon = detect_apu_power_hwmon();
        let fan_hwmon = detect_fan_hwmon();
        let (fan_pwm_path, fan_pwm_enable_path) = fan_hwmon
            .as_deref()
            .map_or((None, None), sysfs::find_hwmon_pwm_paths);
        let backlight_dir = sysfs::find_backlight_dir();

        Self {
            machine_name,
            cpu_vendor,
            cpu_model,
            cpu_min_khz,
            cpu_max_khz,
            cpu_base_khz,
            cpu_lowest_nonlinear_khz,
            boost_knob,
            intel_rapl_dir,
            platform_profile_choices,
            ac_supply_path,
            battery_supply_path,
            igpu,
            dgpu,
            wifi_devices,
            internal_output,
            internal_refresh_rates,
            cpu_temp_source,
            apu_power_hwmon,
            fan_hwmon,
            fan_pwm_path,
            fan_pwm_enable_path,
            backlight_dir,
        }
    }
}

fn normalize_dmi_name(raw: Option<String>) -> Option<String> {
    let val = raw?;
    let trimmed = val.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("To be filled by O.E.M.")
        || trimmed.eq_ignore_ascii_case("Default string")
        || trimmed.eq_ignore_ascii_case("System Product Name")
    {
        return None;
    }
    Some(val)
}

fn detect_machine_name() -> String {
    let dmi = Path::new("/sys/devices/virtual/dmi/id");
    if let Some(name) = normalize_dmi_name(sysfs::read_trimmed(&dmi.join("product_name"))) {
        return name;
    }
    if let Some(name) = normalize_dmi_name(sysfs::read_trimmed(&dmi.join("board_name"))) {
        return name;
    }
    "Linux Laptop".to_string()
}

fn detect_cpu_identity() -> (CpuVendor, String) {
    let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") else {
        return (CpuVendor::Unknown, "Unknown CPU".to_string());
    };
    let mut vendor = CpuVendor::Unknown;
    let mut model = None;
    for line in cpuinfo.lines() {
        if let Some((key, val)) = line.split_once(':') {
            let k = key.trim();
            let v = val.trim();
            if k == "vendor_id" {
                vendor = match v {
                    "AuthenticAMD" => CpuVendor::Amd,
                    "GenuineIntel" => CpuVendor::Intel,
                    _ => CpuVendor::Unknown,
                };
            } else if k == "model name" && model.is_none() {
                model = Some(v.to_string());
            }
            if vendor != CpuVendor::Unknown && model.is_some() {
                break;
            }
        }
    }
    (vendor, model.unwrap_or_else(|| "Unknown CPU".to_string()))
}

fn detect_boost_knob() -> Option<BoostKnob> {
    if BoostKnob::AmdBoost.path().exists() {
        return Some(BoostKnob::AmdBoost);
    }
    if BoostKnob::IntelNoTurbo.path().exists() {
        return Some(BoostKnob::IntelNoTurbo);
    }
    None
}

fn detect_intel_rapl() -> Option<&'static Path> {
    let dir = Path::new("/sys/class/powercap/intel-rapl:0");
    if Path::new("/sys/class/powercap/intel-rapl:0/constraint_0_power_limit_uw").exists() {
        Some(dir)
    } else {
        None
    }
}

fn detect_power_supplies() -> (Option<PathBuf>, Option<PathBuf>) {
    let mut ac = None;
    let mut bat = None;
    for dir in sysfs::list_sorted_dir(Path::new("/sys/class/power_supply")) {
        match sysfs::read_trimmed(&dir.join("type")).as_deref() {
            Some("Mains") if ac.is_none() => ac = Some(dir),
            Some("Battery") if bat.is_none() => bat = Some(dir),
            _ => {}
        }
    }
    (ac, bat)
}

fn detect_gpus() -> (Option<GpuDevice>, Option<DGpuDevice>) {
    let mut candidates = Vec::new();
    for dev in sysfs::list_pci_devices() {
        let Some(cls) = sysfs::read_trimmed(&dev.join("class")) else {
            continue;
        };
        if !cls.starts_with("0x0300") && !cls.starts_with("0x0302") {
            continue;
        }
        let Some(pci_addr) = dev.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        let vendor_id = strip_0x(
            sysfs::read_trimmed(&dev.join("vendor"))
                .as_deref()
                .unwrap_or("0000"),
        );
        let device_id = strip_0x(
            sysfs::read_trimmed(&dev.join("device"))
                .as_deref()
                .unwrap_or("0000"),
        );
        let driver = sysfs::read_pci_driver_name(&dev);
        let (drm_card, drm_render) = detect_drm_nodes(&dev);
        let boot_vga = sysfs::read_trimmed(&dev.join("boot_vga")).as_deref() == Some("1");
        let has_internal_panel = drm_card.as_deref().is_some_and(card_has_internal_connector);
        let display_name = resolve_gpu_display_name(&pci_addr, &vendor_id);

        candidates.push((
            GpuDevice {
                pci_addr,
                vendor_id,
                device_id,
                driver,
                drm_card,
                drm_render,
                display_name,
            },
            boot_vga || has_internal_panel,
        ));
    }

    if candidates.is_empty() {
        return (None, None);
    }

    let has_nvidia = candidates.iter().any(|(g, _)| g.vendor_id == "10de");
    let igpu_idx = candidates
        .iter()
        .position(|(_, primary)| *primary)
        .or_else(|| {
            if has_nvidia {
                candidates.iter().position(|(g, _)| g.vendor_id != "10de")
            } else {
                Some(0)
            }
        });

    let mut igpu = None;
    let mut dgpu_raw = None;
    for (idx, (gpu, _)) in candidates.into_iter().enumerate() {
        if Some(idx) == igpu_idx {
            igpu = Some(gpu);
        } else if dgpu_raw.is_none() {
            dgpu_raw = Some(gpu);
        }
    }

    let dgpu = dgpu_raw.map(|gpu| {
        let dev_dir = Path::new("/sys/bus/pci/devices").join(&gpu.pci_addr);
        let audio_pci_addr = find_sibling_audio_addr(&gpu.pci_addr);
        let parent_bridge_addr = find_parent_bridge_addr(&dev_dir);
        let is_nvidia = gpu.vendor_id == "10de";
        DGpuDevice {
            gpu,
            audio_pci_addr,
            parent_bridge_addr,
            is_nvidia,
        }
    });

    (igpu, dgpu)
}

fn strip_0x(s: &str) -> String {
    s.strip_prefix("0x").unwrap_or(s).to_ascii_lowercase()
}

fn detect_drm_nodes(pci_dev: &Path) -> (Option<String>, Option<String>) {
    let mut card: Option<String> = None;
    let mut render: Option<String> = None;
    let Ok(entries) = fs::read_dir(pci_dev.join("drm")) else {
        return (None, None);
    };
    for entry in entries.flatten() {
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        if name.starts_with("card") && !name.contains('-') {
            if card.as_deref().is_none_or(|c| name < c) {
                card = Some(name.to_string());
            }
        } else if name.starts_with("renderD") && render.as_deref().is_none_or(|r| name < r) {
            render = Some(name.to_string());
        }
    }
    (card, render)
}

fn card_has_internal_connector(card_name: &str) -> bool {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return false;
    };
    for entry in entries.flatten() {
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        if let Some(conn) = name
            .strip_prefix(card_name)
            .and_then(|rest| rest.strip_prefix('-'))
            && (conn.starts_with("eDP-") || conn.starts_with("LVDS-"))
        {
            return true;
        }
    }
    false
}

fn resolve_gpu_display_name(pci_addr: &str, vendor_id: &str) -> String {
    if vendor_id == "10de" {
        let info_path = Path::new("/proc/driver/nvidia/gpus")
            .join(pci_addr)
            .join("information");
        if let Ok(raw) = fs::read_to_string(info_path) {
            for line in raw.lines() {
                if let Some(model) = line.strip_prefix("Model:") {
                    let trimmed = model.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_string();
                    }
                }
            }
        }
        return "NVIDIA dGPU".to_string();
    }
    match vendor_id {
        "1002" => "AMD Radeon GPU".to_string(),
        "8086" => "Intel Graphics".to_string(),
        _ => format!("GPU ({vendor_id})"),
    }
}

fn sibling_audio_bdf(gpu_pci_addr: &str) -> Option<String> {
    let (prefix, func) = gpu_pci_addr.rsplit_once('.')?;
    if func == "1" {
        return None;
    }
    Some(format!("{prefix}.1"))
}

fn find_sibling_audio_addr(gpu_pci_addr: &str) -> Option<String> {
    let candidate = sibling_audio_bdf(gpu_pci_addr)?;
    let dev_dir = Path::new("/sys/bus/pci/devices").join(&candidate);
    let cls = sysfs::read_trimmed(&dev_dir.join("class"))?;
    if cls.starts_with("0x0403") {
        Some(candidate)
    } else {
        None
    }
}

fn find_parent_bridge_addr(pci_dev: &Path) -> Option<String> {
    let canonical = fs::canonicalize(pci_dev).ok()?;
    let parent = canonical.parent()?;
    let name = parent.file_name()?.to_str()?;
    is_pci_bdf(name).then(|| name.to_string())
}

fn is_pci_bdf(s: &str) -> bool {
    let mut parts = s.split(':');
    let (Some(domain), Some(bus), Some(dev_func), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if domain.len() != 4 || bus.len() != 2 {
        return false;
    }
    let Some((dev, func)) = dev_func.split_once('.') else {
        return false;
    };
    dev.len() == 2
        && func.len() == 1
        && domain.bytes().all(|b| b.is_ascii_hexdigit())
        && bus.bytes().all(|b| b.is_ascii_hexdigit())
        && dev.bytes().all(|b| b.is_ascii_hexdigit())
        && func.bytes().all(|b| b.is_ascii_hexdigit())
}

fn detect_wifi_devices() -> Vec<(String, String)> {
    let mut result = Vec::new();
    for dev in sysfs::list_pci_devices() {
        let Some(cls) = sysfs::read_trimmed(&dev.join("class")) else {
            continue;
        };
        if !cls.starts_with("0x0280") {
            continue;
        }
        let Some(addr) = dev.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        if let Some(drv) = sysfs::read_pci_driver_name(&dev) {
            result.push((addr, drv));
        }
    }
    result
}

fn detect_internal_output() -> Option<String> {
    let entries = fs::read_dir("/sys/class/drm").ok()?;
    let mut best: Option<(String, String)> = None;
    for entry in entries.flatten() {
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        if let Some((_, conn)) = name.split_once('-')
            && (conn.starts_with("eDP-") || conn.starts_with("LVDS-"))
            && best.as_ref().is_none_or(|(b, _)| name < b.as_str())
        {
            best = Some((name.to_string(), conn.to_string()));
        }
    }
    best.map(|(_, conn)| conn)
}

fn detect_internal_refresh_rates(output_name: Option<&str>) -> Vec<u32> {
    let mut rates = BTreeSet::new();

    if let Some(out) = output_name
        && let Some(edid_bytes) = read_internal_edid(out)
    {
        for hz in parse_edid_refresh_rates(&edid_bytes) {
            rates.insert(hz);
        }
    }

    if env::var_os("WAYLAND_DISPLAY").is_some()
        && let Some(out) = output_name
        && let Ok(output) = Command::new("wlr-randr").output()
        && output.status.success()
    {
        let stdout = String::from_utf8_lossy(&output.stdout);
        for hz in parse_wlr_randr_rates(&stdout, out) {
            rates.insert(hz);
        }
    }

    rates.into_iter().collect()
}

fn read_internal_edid(output_name: &str) -> Option<Vec<u8>> {
    for dir in sysfs::list_sorted_dir(Path::new("/sys/class/drm")) {
        let is_match = dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| {
                name.starts_with("card")
                    && name
                        .strip_suffix(output_name)
                        .is_some_and(|prefix| prefix.ends_with('-'))
            });
        if is_match
            && let Ok(bytes) = fs::read(dir.join("edid"))
            && !bytes.is_empty()
        {
            return Some(bytes);
        }
    }
    None
}

fn parse_edid_refresh_rates(edid: &[u8]) -> Vec<u32> {
    const HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
    if edid.len() < 128 || edid[0..8] != HEADER {
        return Vec::new();
    }

    let mut timings: Vec<(u64, u64, u32)> = Vec::new();
    for offset in [54usize, 72, 90, 108] {
        if let Some(timing) = parse_edid_dtd(&edid[offset..offset + 18]) {
            timings.push(timing);
        }
    }

    let mut ext_offset = 128usize;
    while ext_offset + 128 <= edid.len() {
        let block = &edid[ext_offset..ext_offset + 128];
        if block[0] == 0x02 {
            let dtd_start = usize::from(block[2]);
            if (4..=109).contains(&dtd_start) {
                let mut off = dtd_start;
                while off + 18 <= 127 {
                    if block[off] == 0 && block[off + 1] == 0 {
                        break;
                    }
                    if let Some(timing) = parse_edid_dtd(&block[off..off + 18]) {
                        timings.push(timing);
                    }
                    off += 18;
                }
            }
        }
        ext_offset += 128;
    }

    let Some(&(pref_w, pref_h, _)) = timings.first() else {
        return Vec::new();
    };
    let mut rates = BTreeSet::new();
    for (w, h, hz) in timings {
        if w == pref_w && h == pref_h {
            rates.insert(hz);
        }
    }
    rates.into_iter().collect()
}

fn parse_edid_dtd(desc: &[u8]) -> Option<(u64, u64, u32)> {
    if desc.len() < 18 || (desc[0] == 0 && desc[1] == 0) {
        return None;
    }
    let pixel_clock_hz = u64::from(u16::from_le_bytes([desc[0], desc[1]])) * 10_000;
    let h_active = u64::from(desc[2]) | (u64::from(desc[4] >> 4) << 8);
    let h_blank = u64::from(desc[3]) | (u64::from(desc[4] & 0x0f) << 8);
    let v_active = u64::from(desc[5]) | (u64::from(desc[7] >> 4) << 8);
    let v_blank = u64::from(desc[6]) | (u64::from(desc[7] & 0x0f) << 8);
    let h_total = h_active + h_blank;
    let v_total = v_active + v_blank;
    if pixel_clock_hz == 0 || h_active == 0 || v_active == 0 || h_total == 0 || v_total == 0 {
        return None;
    }
    let hz = ((pixel_clock_hz as f64) / ((h_total * v_total) as f64)).round() as u32;
    if (30..=360).contains(&hz) {
        Some((h_active, v_active, hz))
    } else {
        None
    }
}

fn parse_wlr_randr_rates(stdout: &str, output_name: &str) -> Vec<u32> {
    let mut in_output = false;
    let mut modes: Vec<(&str, u32, bool)> = Vec::new();

    for line in stdout.lines() {
        if !line.starts_with(' ') && !line.starts_with('\t') {
            in_output = line
                .strip_prefix(output_name)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
            continue;
        }
        if !in_output {
            continue;
        }
        let trimmed = line.trim();
        let Some((res_part, rest)) = trimmed.split_once(" px,") else {
            continue;
        };
        let res = res_part.trim();
        let is_preferred = rest.contains("(preferred)");
        let mut tokens = rest.split_whitespace();
        if let Some(hz_str) = tokens.next()
            && let Ok(hz_f) = hz_str.parse::<f64>()
        {
            let hz = hz_f.round() as u32;
            if (30..=360).contains(&hz) {
                modes.push((res, hz, is_preferred));
            }
        }
    }

    let target_res = modes
        .iter()
        .find(|(_, _, pref)| *pref)
        .or_else(|| modes.first())
        .map(|(res, _, _)| *res);
    let Some(target_res) = target_res else {
        return Vec::new();
    };

    let mut rates = BTreeSet::new();
    for (res, hz, _) in modes {
        if res == target_res {
            rates.insert(hz);
        }
    }
    rates.into_iter().collect()
}

fn detect_cpu_temp_source() -> Option<CpuTempSource> {
    for candidate in ["k10temp", "coretemp", "zenpower", "acpitz"] {
        if let Some(dir) = sysfs::find_hwmon_by_name(candidate)
            && dir.join("temp1_input").exists()
        {
            return Some(CpuTempSource::Hwmon(dir));
        }
    }
    let tz0 = Path::new("/sys/class/thermal/thermal_zone0/temp");
    tz0.exists().then_some(CpuTempSource::ThermalZone(tz0))
}

fn detect_apu_power_hwmon() -> Option<PathBuf> {
    let dir = sysfs::find_hwmon_by_name("amdgpu")?;
    if dir.join("power1_average").exists() {
        Some(dir)
    } else {
        None
    }
}

fn detect_fan_hwmon() -> Option<PathBuf> {
    for preferred in ["asus", "hp", "thinkpad", "dell_smm"] {
        if let Some(dir) = sysfs::find_hwmon_by_name(preferred)
            && (dir.join("fan1_input").exists() || dir.join("pwm1_enable").exists())
        {
            return Some(dir);
        }
    }
    sysfs::list_sorted_dir(Path::new("/sys/class/hwmon"))
        .into_iter()
        .find(|d| d.join("fan1_input").exists() || d.join("pwm1").exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_audio_bdf_derives_function_1() {
        assert_eq!(
            sibling_audio_bdf("0000:01:00.0").as_deref(),
            Some("0000:01:00.1")
        );
        assert_eq!(sibling_audio_bdf("0000:01:00.1"), None);
    }

    #[test]
    fn pci_bdf_validator_checks_format() {
        assert!(is_pci_bdf("0000:00:01.1"));
        assert!(is_pci_bdf("0000:06:00.0"));
        assert!(!is_pci_bdf("pci0000:00"));
        assert!(!is_pci_bdf("invalid"));
    }

    #[test]
    fn normalize_dmi_name_filters_placeholders() {
        assert_eq!(
            normalize_dmi_name(Some("To be filled by O.E.M.".to_string())),
            None
        );
        assert_eq!(normalize_dmi_name(Some("  ".to_string())), None);
        assert_eq!(
            normalize_dmi_name(Some("OMEN by HP Gaming Laptop 17-db0xxx".to_string())),
            Some("OMEN by HP Gaming Laptop 17-db0xxx".to_string())
        );
    }

    #[test]
    fn parse_edid_refresh_rates_extracts_dual_rates() {
        let mut edid = vec![0u8; 128];
        edid[0..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
        // 1920x1080 @ 144Hz
        edid[54..72].copy_from_slice(&[
            0x9e, 0x85, 0x80, 0xa0, 0x70, 0x38, 0x3e, 0x40, 0x30, 0x20, 0xa5, 0x00, 0x7d, 0xd6,
            0x10, 0x00, 0x00, 0x1a,
        ]);
        // 1920x1080 @ 60Hz
        edid[72..90].copy_from_slice(&[
            0xad, 0x37, 0x80, 0xa0, 0x70, 0x38, 0x3e, 0x40, 0x30, 0x20, 0xa5, 0x00, 0x7d, 0xd6,
            0x10, 0x00, 0x00, 0x1a,
        ]);
        assert_eq!(parse_edid_refresh_rates(&edid), vec![60, 144]);
    }

    #[test]
    fn parse_edid_refresh_rates_handles_single_and_invalid() {
        let mut edid = vec![0u8; 128];
        edid[0..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
        edid[54..72].copy_from_slice(&[
            0xad, 0x37, 0x80, 0xa0, 0x70, 0x38, 0x3e, 0x40, 0x30, 0x20, 0xa5, 0x00, 0x7d, 0xd6,
            0x10, 0x00, 0x00, 0x1a,
        ]);
        assert_eq!(parse_edid_refresh_rates(&edid), vec![60]);
        assert!(parse_edid_refresh_rates(&[]).is_empty());
        assert!(parse_edid_refresh_rates(&[0u8; 128]).is_empty());
    }

    #[test]
    fn parse_wlr_randr_rates_filters_native_resolution() {
        let sample = "\
eDP-1 \"Vendor\"
  Enabled: yes
  Modes:
    1920x1080 px, 60.004002 Hz
    1920x1080 px, 144.000000 Hz (preferred, current)
    1280x720 px, 120.000000 Hz
HDMI-A-1 \"External\"
  Modes:
    2560x1440 px, 165.000000 Hz (preferred)
";
        assert_eq!(parse_wlr_randr_rates(sample, "eDP-1"), vec![60, 144]);
    }
}
