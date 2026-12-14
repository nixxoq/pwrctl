use std::borrow::Cow;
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
    pub target: Cow<'static, str>,
    pub value: Cow<'static, str>,
    pub outcome: KnobOutcome,
    pub detail: Option<Cow<'static, str>>,
}

impl KnobReport {
    pub fn applied(
        target: impl Into<Cow<'static, str>>,
        value: impl Into<Cow<'static, str>>,
        detail: Option<Cow<'static, str>>,
    ) -> Self {
        Self {
            target: target.into(),
            value: value.into(),
            outcome: KnobOutcome::Applied,
            detail,
        }
    }

    pub fn dry_run(
        target: impl Into<Cow<'static, str>>,
        value: impl Into<Cow<'static, str>>,
        detail: Option<Cow<'static, str>>,
    ) -> Self {
        Self {
            target: target.into(),
            value: value.into(),
            outcome: KnobOutcome::DryRun,
            detail,
        }
    }

    pub fn skipped(
        target: impl Into<Cow<'static, str>>,
        value: impl Into<Cow<'static, str>>,
        detail: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self {
            target: target.into(),
            value: value.into(),
            outcome: KnobOutcome::Skipped,
            detail: Some(detail.into()),
        }
    }

    pub fn warning(
        target: impl Into<Cow<'static, str>>,
        value: impl Into<Cow<'static, str>>,
        detail: impl Into<Cow<'static, str>>,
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
        target: impl Into<Cow<'static, str>>,
        value: impl Into<Cow<'static, str>>,
        detail: Option<Cow<'static, str>>,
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
    let mut s = fs::read_to_string(path).ok()?;
    let trimmed_end = s.trim_end().len();
    s.truncate(trimmed_end);
    let leading = s.len() - s.trim_start().len();
    if leading > 0 {
        s.drain(..leading);
    }
    Some(s)
}

pub fn read_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

pub fn read_i64(path: &Path) -> Option<i64> {
    fs::read_to_string(path).ok()?.trim().parse::<i64>().ok()
}

pub fn write_sysfs(
    path: &Path,
    value: impl Into<Cow<'static, str>>,
    mode: ApplyMode,
) -> KnobReport {
    let target = path.display().to_string();
    let value = value.into();
    if !path.exists() {
        return KnobReport::skipped(target, value, "sysfs path does not exist");
    }
    if mode == ApplyMode::DryRun {
        return KnobReport::dry_run(target, value, None);
    }
    match fs::write(path, value.as_ref()) {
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

pub fn read_platform_profile_choices() -> Vec<String> {
    let choices_path = list_sorted_dir(Path::new("/sys/class/platform-profile"))
        .into_iter()
        .map(|p| p.join("choices"))
        .find(|p| p.exists())
        .or_else(|| {
            let acpi = PathBuf::from("/sys/firmware/acpi/platform_profile_choices");
            acpi.exists().then_some(acpi)
        });
    let Some(path) = choices_path else {
        return Vec::new();
    };
    let Some(raw) = read_trimmed(&path) else {
        return Vec::new();
    };
    raw.split_whitespace().map(ToString::to_string).collect()
}

pub fn find_hwmon_pwm_paths(hwmon_dir: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    let pwm = hwmon_dir.join("pwm1");
    let enable = hwmon_dir.join("pwm1_enable");
    (
        pwm.exists().then_some(pwm),
        enable.exists().then_some(enable),
    )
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
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains("-eDP-"))
        })
        .map(|p| p.join("amdgpu/panel_power_savings"))
        .find(|abm| abm.exists())
}

pub fn find_backlight_dir() -> Option<PathBuf> {
    let mut fallback = None;
    for dir in list_sorted_dir(Path::new("/sys/class/backlight")) {
        if read_trimmed(&dir.join("type")).as_deref() == Some("raw") {
            return Some(dir);
        }
        if fallback.is_none() {
            fallback = Some(dir);
        }
    }
    fallback
}

pub fn list_online_cpu_dirs() -> Vec<PathBuf> {
    let mut result = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/devices/system/cpu") else {
        return result;
    };

    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(suffix) = name_str.strip_prefix("cpu")
            && !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
        {
            let mut cpufreq = entry.path();
            cpufreq.push("cpufreq");
            if cpufreq.exists() {
                result.push(cpufreq);
            }
        }
    }
    result.sort();
    result
}

pub fn list_pci_devices() -> Vec<PathBuf> {
    list_sorted_dir(Path::new("/sys/bus/pci/devices"))
}

pub fn read_pci_driver_name(pci_dir: &Path) -> Option<String> {
    let link = fs::read_link(pci_dir.join("driver")).ok()?;
    link.file_name().map(|n| n.to_string_lossy().to_string())
}
