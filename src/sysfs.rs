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

impl KnobReport {
    pub fn applied(
        target: impl Into<String>,
        value: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            target: target.into(),
            value: value.into(),
            outcome: KnobOutcome::Applied,
            detail,
        }
    }

    pub fn dry_run(
        target: impl Into<String>,
        value: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        Self {
            target: target.into(),
            value: value.into(),
            outcome: KnobOutcome::DryRun,
            detail,
        }
    }

    pub fn skipped(
        target: impl Into<String>,
        value: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            target: target.into(),
            value: value.into(),
            outcome: KnobOutcome::Skipped,
            detail: Some(detail.into()),
        }
    }

    pub fn warning(
        target: impl Into<String>,
        value: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            target: target.into(),
            value: value.into(),
            outcome: KnobOutcome::Warning,
            detail: Some(detail.into()),
        }
    }

    pub fn for_mode(
        mode: ApplyMode,
        target: impl Into<String>,
        value: impl Into<String>,
        detail: Option<String>,
    ) -> Self {
        match mode {
            ApplyMode::DryRun => Self::dry_run(target, value, detail),
            ApplyMode::Live => Self::applied(target, value, detail),
        }
    }
}

pub fn list_sorted_dir(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    dirs.sort();
    dirs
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
        return KnobReport::skipped(target, value, "sysfs path does not exist");
    }
    if mode == ApplyMode::DryRun {
        return KnobReport::dry_run(target, value, None);
    }
    match fs::write(path, value) {
        Ok(()) => KnobReport::applied(target, value, None),
        Err(err) => KnobReport::warning(target, value, err.to_string()),
    }
}

pub fn find_platform_profile_path() -> Option<PathBuf> {
    let first = list_sorted_dir(Path::new("/sys/class/platform-profile"))
        .into_iter()
        .map(|p| p.join("profile"))
        .find(|p| p.exists());
    if first.is_some() {
        return first;
    }

    let acpi_path = PathBuf::from("/sys/firmware/acpi/platform_profile");
    acpi_path.exists().then_some(acpi_path)
}

pub fn find_hwmon_by_name(target_name: &str) -> Option<PathBuf> {
    list_sorted_dir(Path::new("/sys/class/hwmon"))
        .into_iter()
        .find(|dir| read_trimmed(&dir.join("name")).as_deref() == Some(target_name))
}

pub fn find_edp_abm_path() -> Option<PathBuf> {
    list_sorted_dir(Path::new("/sys/class/drm"))
        .into_iter()
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().contains("-eDP-"))
        })
        .map(|p| p.join("amdgpu/panel_power_savings"))
        .find(|abm| abm.exists())
}

pub fn find_backlight_dir() -> Option<PathBuf> {
    let dirs = list_sorted_dir(Path::new("/sys/class/backlight"));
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
