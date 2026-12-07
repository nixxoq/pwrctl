use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ApplyMode {
    Live,
    DryRun,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KnobOutcome {
    Applied,
    DryRun,
    Skipped,
    Warning,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KnobReport {
    pub target: String,
    pub value: String,
    pub outcome: KnobOutcome,
    pub detail: Option<String>,
}

pub fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

pub fn read_i64(path: &Path) -> Option<i64> {
    read_trimmed(path)?.parse::<i64>().ok()
}

pub fn write_sysfs(path: &Path, value: &str, mode: ApplyMode) -> KnobReport {
    let target = path.display().to_string();
    if !path.exists() {
        return KnobReport {
            target,
            value: value.to_string(),
            outcome: KnobOutcome::Skipped,
            detail: Some("sysfs path does not exist".to_string()),
        };
    }

    if mode == ApplyMode::DryRun {
        return KnobReport {
            target,
            value: value.to_string(),
            outcome: KnobOutcome::DryRun,
            detail: None,
        };
    }

    match fs::write(path, value) {
        Ok(()) => KnobReport {
            target,
            value: value.to_string(),
            outcome: KnobOutcome::Applied,
            detail: None,
        },
        Err(err) => KnobReport {
            target,
            value: value.to_string(),
            outcome: KnobOutcome::Warning,
            detail: Some(err.to_string()),
        },
    }
}

pub fn find_platform_profile_path() -> Option<PathBuf> {
    let class_dir = Path::new("/sys/class/platform-profile");
    if let Ok(entries) = fs::read_dir(class_dir) {
        let mut candidates = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path().join("profile");
            if p.exists() {
                candidates.push(p);
            }
        }
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return Some(first);
        }
    }

    let acpi_path = PathBuf::from("/sys/firmware/acpi/platform_profile");
    if acpi_path.exists() {
        return Some(acpi_path);
    }
    None
}

pub fn find_hwmon_by_name(target_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/hwmon").ok()?;
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        dirs.push(entry.path());
    }
    dirs.sort();

    dirs.into_iter()
        .find(|dir| read_trimmed(&dir.join("name")).as_deref() == Some(target_name))
}

pub fn find_edp_abm_path() -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/drm").ok()?;
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().contains("-eDP-") {
            dirs.push(entry.path());
        }
    }
    dirs.sort();

    for dir in dirs {
        let abm = dir.join("amdgpu/panel_power_savings");
        if abm.exists() {
            return Some(abm);
        }
    }
    None
}

pub fn find_backlight_dir() -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/backlight").ok()?;
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs.iter()
        .find(|dir| read_trimmed(&dir.join("type")).as_deref() == Some("raw"))
        .cloned()
        .or_else(|| dirs.into_iter().next())
}

pub fn list_online_cpu_dirs() -> Vec<PathBuf> {
    let mut result = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/devices/system/cpu") else {
        return result;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if let Some(suffix) = name_str.strip_prefix("cpu")
            && !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
        {
            let cpufreq = entry.path().join("cpufreq");
            if cpufreq.exists() {
                result.push(cpufreq);
            }
        }
    }
    result.sort();
    result
}

pub fn list_pci_devices() -> Vec<PathBuf> {
    let mut result = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/bus/pci/devices") else {
        return result;
    };
    for entry in entries.flatten() {
        result.push(entry.path());
    }
    result.sort();
    result
}

pub fn read_pci_driver_name(pci_dir: &Path) -> Option<String> {
    let link = fs::read_link(pci_dir.join("driver")).ok()?;
    link.file_name().map(|n| n.to_string_lossy().to_string())
}
