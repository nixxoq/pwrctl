use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{env, fmt, fs};

use serde::{Deserialize, Serialize};

use crate::error::PwrctlError;
use crate::hardware::{CpuVendor, GpuTopology, HardwareInfo, UNSTABLE_WIFI_DRIVERS};
use crate::wm;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/pwrctl/profiles.toml";

const VALID_ASPM_POLICIES: [&str; 4] = ["default", "performance", "powersave", "powersupersave"];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuModeOverride {
    #[default]
    Auto,
    Hybrid,
    DiscreteOnly,
    IntegratedOnly,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuConfig {
    #[serde(default)]
    pub mode: GpuModeOverride,
}

pub fn resolve_effective_topology(hw: &HardwareInfo, cfg: &GpuConfig) -> GpuTopology {
    match cfg.mode {
        GpuModeOverride::Auto => hw.gpu_topology,
        GpuModeOverride::Hybrid => GpuTopology::Hybrid,
        GpuModeOverride::DiscreteOnly => GpuTopology::DiscreteOnly,
        GpuModeOverride::IntegratedOnly => GpuTopology::IntegratedOnly,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub auto: AutoConfig,
    #[serde(default)]
    pub gpu: GpuConfig,
    #[serde(default)]
    pub notifications: NotificationsConfig,
    #[serde(default)]
    pub workload_detection: WorkloadDetectionConfig,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
    #[serde(default)]
    pub triggers: Vec<TriggerRule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkloadDetectionConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_ac_profile")]
    pub profile: String,
    #[serde(default = "default_cooldown_secs")]
    pub cooldown_secs: u64,
    #[serde(default = "default_true")]
    pub on_battery: bool,
    #[serde(default = "default_true")]
    pub detect_proton_wine: bool,
    #[serde(default = "default_true")]
    pub detect_dgpu_busy: bool,
    #[serde(default = "default_dgpu_busy_threshold")]
    pub dgpu_busy_threshold_pct: u32,
    #[serde(default = "default_workload_processes")]
    pub processes: Vec<String>,
}

impl Default for WorkloadDetectionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            profile: default_ac_profile(),
            cooldown_secs: default_cooldown_secs(),
            on_battery: true,
            detect_proton_wine: true,
            detect_dgpu_busy: true,
            dgpu_busy_threshold_pct: default_dgpu_busy_threshold(),
            processes: default_workload_processes(),
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_cooldown_secs() -> u64 {
    60
}

fn default_dgpu_busy_threshold() -> u32 {
    15
}

fn default_workload_processes() -> Vec<String> {
    ["obs", "blender", "davinci-resolve", "kdenlive", "gamescope"]
        .into_iter()
        .map(ToString::to_string)
        .collect()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerPower {
    #[default]
    Any,
    Ac,
    Battery,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerRule {
    pub name: String,
    #[serde(default)]
    pub power: TriggerPower,
    pub battery_below: Option<u8>,
    pub battery_above: Option<u8>,
    pub temp_above_c: Option<u32>,
    pub profile: String,
    pub force: Option<bool>,
    pub override_manual: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoConfig {
    #[serde(default = "default_ac_profile")]
    pub ac_profile: String,
    #[serde(default = "default_bat_profile")]
    pub bat_profile: String,
}

impl Default for AutoConfig {
    fn default() -> Self {
        Self {
            ac_profile: default_ac_profile(),
            bat_profile: default_bat_profile(),
        }
    }
}

fn default_ac_profile() -> String {
    "ac-performance".to_string()
}

fn default_bat_profile() -> String {
    "eco-work".to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub description: Option<String>,
    pub platform_profile: Option<String>,
    pub cpu: Option<CpuConfig>,
    pub ryzenadj: Option<RyzenAdjConfig>,
    pub intel_rapl: Option<IntelRaplConfig>,
    pub igpu: Option<IGpuConfig>,
    pub dgpu: Option<DGpuConfig>,
    pub system: Option<SystemConfig>,
    pub display: Option<DisplayConfig>,
    pub wm: Option<WmConfig>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WmConfig {
    pub enabled: Option<bool>,
    pub compositor: Option<String>,
    pub detach_dgpu_outputs: Option<bool>,
    pub refresh_rate_hz: Option<u32>,
    pub output_name: Option<String>,
    pub gpu_env: Option<String>,
    pub visual_effects: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuConfig {
    pub governor: Option<String>,
    pub epp: Option<String>,
    pub boost: Option<bool>,
    pub min_freq_khz: Option<u64>,
    pub max_freq_khz: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RyzenAdjMode {
    PowerSaving,
    MaxPerformance,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RyzenAdjConfig {
    pub stapm_limit_mw: Option<u32>,
    pub slow_limit_mw: Option<u32>,
    pub fast_limit_mw: Option<u32>,
    pub tctl_temp_c: Option<u32>,
    pub mode: Option<RyzenAdjMode>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IntelRaplConfig {
    pub pl1_mw: Option<u32>,
    pub pl2_mw: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IGpuConfig {
    pub dpm_level: Option<String>,
    pub dpm_state: Option<String>,
    pub panel_power_savings: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PciPmControl {
    Auto,
    On,
}

impl PciPmControl {
    pub fn as_str(self) -> &'static str {
        match self {
            PciPmControl::Auto => "auto",
            PciPmControl::On => "on",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DGpuConfig {
    pub rtd3_runtime_pm: Option<PciPmControl>,
    pub force_sleep: Option<bool>,
    pub protected_processes: Option<Vec<String>>,
    pub pci_remove_on_fail: Option<bool>,
}

pub const DEFAULT_PROTECTED_PROCESSES: &[&str] = &[
    "umbriel",
    "niri",
    "Hyprland",
    "sway",
    "swaybg",
    "kwin_wayland",
    "gnome-shell",
    "Xwayland",
    "Xorg",
    "noctalia",
    "systemd",
    "systemd-logind",
    "seatd",
    "dbus-daemon",
    "dbus-broker",
    "pipewire",
    "wireplumber",
];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemConfig {
    pub pcie_aspm: Option<String>,
    pub pci_runtime_pm: Option<PciPmControl>,
    pub pci_pm_exclude_drivers: Option<Vec<String>>,
    pub pci_pm_exclude_devices: Option<Vec<String>>,
    pub audio_power_save_sec: Option<u32>,
    pub wifi_power_save: Option<bool>,
    pub usb_autosuspend: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayConfig {
    pub brightness_percent: Option<u8>,
}

#[cfg(test)]
pub fn default_config() -> Config {
    default_config_for_hw(&HardwareInfo::detect())
}

struct ProfileTemplate<'a> {
    description: String,
    platform_profile: Option<&'a str>,
    epp: &'a str,
    boost: bool,
    min_freq_khz: u64,
    max_freq_khz: u64,
    ryzen: (u32, u32, u32, u32, RyzenAdjMode),
    rapl: (u32, u32),
    igpu: (&'a str, &'a str, u8),
    aspm: &'a str,
    pci_pm: PciPmControl,
    exclude_drivers: Vec<String>,
    audio_save_sec: u32,
    brightness_pct: u8,
    detach_dgpu: bool,
    refresh_hz: Option<u32>,
    gpu_env: Option<&'a str>,
    visual_effects: Option<bool>,
}

fn build_profile(hw: &HardwareInfo, output_name: &str, spec: ProfileTemplate<'_>) -> Profile {
    let is_amd_igpu = hw.gpu_topology != GpuTopology::DiscreteOnly
        && hw.igpu.as_ref().and_then(|g| g.driver.as_deref()) == Some("amdgpu");
    let is_hybrid = hw.is_hybrid();
    Profile {
        description: Some(spec.description),
        platform_profile: spec.platform_profile.map(ToString::to_string),
        cpu: Some(CpuConfig {
            governor: Some("powersave".to_string()),
            epp: Some(spec.epp.to_string()),
            boost: Some(spec.boost),
            min_freq_khz: Some(spec.min_freq_khz),
            max_freq_khz: Some(spec.max_freq_khz),
        }),
        ryzenadj: (hw.cpu_vendor == CpuVendor::Amd).then_some(RyzenAdjConfig {
            stapm_limit_mw: Some(spec.ryzen.0),
            slow_limit_mw: Some(spec.ryzen.1),
            fast_limit_mw: Some(spec.ryzen.2),
            tctl_temp_c: Some(spec.ryzen.3),
            mode: Some(spec.ryzen.4),
        }),
        intel_rapl: (hw.cpu_vendor == CpuVendor::Intel).then_some(IntelRaplConfig {
            pl1_mw: Some(spec.rapl.0),
            pl2_mw: Some(spec.rapl.1),
        }),
        igpu: is_amd_igpu.then(|| IGpuConfig {
            dpm_level: Some(spec.igpu.0.to_string()),
            dpm_state: Some(spec.igpu.1.to_string()),
            panel_power_savings: Some(spec.igpu.2),
        }),
        dgpu: is_hybrid.then(|| DGpuConfig {
            rtd3_runtime_pm: Some(PciPmControl::Auto),
            ..DGpuConfig::default()
        }),
        system: Some(SystemConfig {
            pcie_aspm: Some(spec.aspm.to_string()),
            pci_runtime_pm: Some(spec.pci_pm),
            pci_pm_exclude_drivers: Some(spec.exclude_drivers),
            pci_pm_exclude_devices: None,
            audio_power_save_sec: Some(spec.audio_save_sec),
            wifi_power_save: None,
            usb_autosuspend: None,
        }),
        display: Some(DisplayConfig {
            brightness_percent: Some(spec.brightness_pct),
        }),
        wm: Some(WmConfig {
            enabled: Some(true),
            compositor: Some("auto".to_string()),
            detach_dgpu_outputs: Some(spec.detach_dgpu),
            refresh_rate_hz: spec.refresh_hz,
            output_name: Some(output_name.to_string()),
            gpu_env: spec.gpu_env.filter(|_| is_hybrid).map(ToString::to_string),
            visual_effects: spec.visual_effects,
        }),
    }
}

fn pick_platform_profile<'a>(choices: &[String], preferred: &[&'a str]) -> Option<&'a str> {
    if choices.is_empty() {
        return preferred.first().copied();
    }
    preferred
        .iter()
        .copied()
        .find(|cand| choices.iter().any(|c| c == cand))
}

pub(crate) fn default_config_for_hw(hw: &HardwareInfo) -> Config {
    let min_khz = hw.cpu_min_khz.unwrap_or(400_000);
    let max_khz = hw.cpu_max_khz.unwrap_or(4_500_000);
    let ac_min_khz = hw.cpu_lowest_nonlinear_khz.unwrap_or(min_khz).min(max_khz);
    let ultra_max_khz = ((max_khz * 42) / 100).max(1_800_000).min(max_khz);
    let eco_max_khz = ((max_khz * 65) / 100).max(2_600_000).min(max_khz);

    let low_power_plat = pick_platform_profile(
        &hw.platform_profile_choices,
        &["low-power", "quiet", "balanced"],
    );
    let balanced_plat = pick_platform_profile(
        &hw.platform_profile_choices,
        &["low-power", "quiet", "balanced"],
    );
    let perf_plat =
        pick_platform_profile(&hw.platform_profile_choices, &["performance", "balanced"]);

    let is_hybrid = hw.is_hybrid();
    let has_dgpu = hw.dgpu.is_some();
    let output_name = hw
        .internal_output
        .clone()
        .unwrap_or_else(|| "eDP-1".to_string());
    let (bat_refresh_hz, ac_refresh_hz) = if hw.internal_refresh_rates.len() >= 2 {
        (hw.min_refresh_hz(), hw.max_refresh_hz())
    } else {
        (None, None)
    };

    let mut bat_excl_drivers = Vec::new();
    for (_, drv) in &hw.wifi_devices {
        if UNSTABLE_WIFI_DRIVERS.contains(&drv.as_str()) && !bat_excl_drivers.contains(drv) {
            bat_excl_drivers.push(drv.clone());
        }
    }
    if let Some(drv) = hw.primary_gpu_driver() {
        let drv_str = drv.to_string();
        if !bat_excl_drivers.contains(&drv_str) {
            bat_excl_drivers.push(drv_str);
        }
    }
    if let Some(igpu) = &hw.igpu
        && let Some(drv) = &igpu.driver
        && !bat_excl_drivers.contains(drv)
    {
        bat_excl_drivers.push(drv.clone());
    }

    let mut ac_excl_drivers = bat_excl_drivers.clone();
    if let Some(dgpu) = &hw.dgpu
        && let Some(drv) = &dgpu.gpu.driver
        && !ac_excl_drivers.contains(drv)
    {
        ac_excl_drivers.push(drv.clone());
    }

    let mut profiles = BTreeMap::new();
    profiles.insert(
        "ultra-eco".to_string(),
        build_profile(
            hw,
            &output_name,
            ProfileTemplate {
                description: format!(
                    "Maximum battery life: boost off, {:.2} GHz cap, 10W TDP",
                    ultra_max_khz as f64 / 1e6
                ),
                platform_profile: low_power_plat,
                epp: "power",
                boost: false,
                min_freq_khz: min_khz,
                max_freq_khz: ultra_max_khz,
                ryzen: (10_000, 12_000, 15_000, 70, RyzenAdjMode::PowerSaving),
                rapl: (10_000, 15_000),
                igpu: ("low", "battery", 2),
                aspm: "powersupersave",
                pci_pm: PciPmControl::Auto,
                exclude_drivers: bat_excl_drivers.clone(),
                audio_save_sec: 1,
                brightness_pct: 45,
                detach_dgpu: is_hybrid,
                refresh_hz: bat_refresh_hz,
                gpu_env: Some("igpu"),
                visual_effects: Some(false),
            },
        ),
    );
    profiles.insert(
        "eco-work".to_string(),
        build_profile(
            hw,
            &output_name,
            ProfileTemplate {
                description: format!(
                    "Balanced battery (BAT default): boost on, {:.2} GHz cap, 18W TDP",
                    eco_max_khz as f64 / 1e6
                ),
                platform_profile: balanced_plat,
                epp: "balance_power",
                boost: true,
                min_freq_khz: min_khz,
                max_freq_khz: eco_max_khz,
                ryzen: (18_000, 22_000, 28_000, 80, RyzenAdjMode::PowerSaving),
                rapl: (18_000, 28_000),
                igpu: ("auto", "battery", 1),
                aspm: "powersupersave",
                pci_pm: PciPmControl::Auto,
                exclude_drivers: bat_excl_drivers,
                audio_save_sec: 1,
                brightness_pct: 65,
                detach_dgpu: false,
                refresh_hz: bat_refresh_hz,
                gpu_env: Some("igpu"),
                visual_effects: Some(false),
            },
        ),
    );
    profiles.insert(
        "ac-performance".to_string(),
        build_profile(
            hw,
            &output_name,
            ProfileTemplate {
                description: format!(
                    "Full AC power (AC default): {:.2} GHz boost, full TDP",
                    max_khz as f64 / 1e6
                ),
                platform_profile: perf_plat,
                epp: "balance_performance",
                boost: true,
                min_freq_khz: ac_min_khz,
                max_freq_khz: max_khz,
                ryzen: (54_000, 60_000, 65_000, 95, RyzenAdjMode::MaxPerformance),
                rapl: (45_000, 65_000),
                igpu: ("auto", "performance", 0),
                aspm: "default",
                pci_pm: PciPmControl::On,
                exclude_drivers: ac_excl_drivers,
                audio_save_sec: 0,
                brightness_pct: 100,
                detach_dgpu: false,
                refresh_hz: ac_refresh_hz,
                gpu_env: Some("auto"),
                visual_effects: Some(true),
            },
        ),
    );

    let triggers = vec![
        TriggerRule {
            name: "critical-battery".to_string(),
            power: TriggerPower::Battery,
            battery_below: Some(20),
            battery_above: None,
            temp_above_c: None,
            profile: "ultra-eco".to_string(),
            force: Some(is_hybrid),
            override_manual: Some(true),
        },
        TriggerRule {
            name: "on-battery".to_string(),
            power: TriggerPower::Battery,
            battery_below: None,
            battery_above: None,
            temp_above_c: None,
            profile: "eco-work".to_string(),
            force: None,
            override_manual: Some(false),
        },
        TriggerRule {
            name: "on-ac".to_string(),
            power: TriggerPower::Ac,
            battery_below: None,
            battery_above: None,
            temp_above_c: None,
            profile: "ac-performance".to_string(),
            force: None,
            override_manual: Some(false),
        },
    ];

    Config {
        auto: AutoConfig::default(),
        gpu: GpuConfig::default(),
        notifications: NotificationsConfig::default(),
        workload_detection: WorkloadDetectionConfig {
            detect_dgpu_busy: has_dgpu,
            ..WorkloadDetectionConfig::default()
        },
        profiles,
        triggers,
    }
}

pub fn resolve_user_config_dir() -> Option<PathBuf> {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
        && !xdg.starts_with("/root")
    {
        return Some(PathBuf::from(xdg).join("pwrctl"));
    }

    if let Ok(sudo_user) = env::var("SUDO_USER")
        && !sudo_user.is_empty()
        && sudo_user != "root"
        && let Some(home) = lookup_home_by_username(&sudo_user)
    {
        return Some(home.join(".config/pwrctl"));
    }

    if let Ok(home) = env::var("HOME")
        && !home.is_empty()
        && home != "/root"
    {
        return Some(PathBuf::from(home).join(".config/pwrctl"));
    }

    if let Some(session) = wm::discover_wayland_session()
        && let Some(home) = lookup_home_by_username(&session.username)
    {
        return Some(home.join(".config/pwrctl"));
    }

    None
}

fn lookup_home_by_username(username: &str) -> Option<PathBuf> {
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let user = fields.next()?;
        let _pw = fields.next()?;
        let _uid = fields.next()?;
        let _gid = fields.next()?;
        let _gecos = fields.next()?;
        let home = fields.next()?;
        if user == username && !home.is_empty() {
            return Some(PathBuf::from(home));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileEntry {
    pub name: String,
    pub target: String,
    pub profile: Profile,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileFileGroup {
    pub id: String,
    pub label: String,
    pub path: String,
    pub is_primary: bool,
    pub error: Option<String>,
    pub profiles: Vec<ProfileEntry>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProfileCatalog {
    pub config: Config,
    pub groups: Vec<ProfileFileGroup>,
}

impl ProfileCatalog {
    pub fn resolve_profile(&self, target: &str) -> Result<(String, &Profile), PwrctlError> {
        if let Some((file_id, sub_name)) = target.split_once(':') {
            let group = self
                .groups
                .iter()
                .find(|g| g.id == file_id)
                .ok_or_else(|| PwrctlError::ProfileNotFound(target.to_string()))?;
            if let Some(err) = &group.error {
                return Err(PwrctlError::Validation(format!(
                    "profile file '{}' failed to load: {err}",
                    group.label
                )));
            }
            let entry = group
                .profiles
                .iter()
                .find(|e| e.name == sub_name)
                .ok_or_else(|| PwrctlError::ProfileNotFound(target.to_string()))?;
            return Ok((entry.target.clone(), &entry.profile));
        }

        if let Some(primary) = self.groups.iter().find(|g| g.is_primary)
            && let Some(entry) = primary.profiles.iter().find(|e| e.name == target)
        {
            return Ok((entry.target.clone(), &entry.profile));
        }

        let mut matches: Vec<&ProfileEntry> = Vec::new();
        for group in &self.groups {
            if group.is_primary || group.error.is_some() {
                continue;
            }
            for entry in &group.profiles {
                if entry.name == target {
                    matches.push(entry);
                }
            }
        }

        match matches.len() {
            0 => Err(PwrctlError::ProfileNotFound(target.to_string())),
            1 => Ok((matches[0].target.clone(), &matches[0].profile)),
            _ => {
                let candidates: Vec<&str> = matches.iter().map(|e| e.target.as_str()).collect();
                Err(PwrctlError::Validation(format!(
                    "profile '{target}' exists in multiple files ({}); specify <file>:<profile>",
                    candidates.join(", ")
                )))
            }
        }
    }

    fn contains_target(&self, target: &str) -> bool {
        self.resolve_profile(target).is_ok()
    }
}

pub fn load_profile_catalog(
    system_path: &Path,
    hw: &HardwareInfo,
) -> Result<ProfileCatalog, PwrctlError> {
    let base_defaults = default_config_for_hw(hw);
    let mut primary_config = base_defaults.clone();

    if system_path != Path::new(DEFAULT_CONFIG_PATH) {
        if system_path.exists() {
            merge_toml_file(&mut primary_config, system_path)?;
        }
        validate_config(&primary_config)?;
        let id = system_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("profiles")
            .to_string();
        let label = system_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("profiles.toml")
            .to_string();
        let primary_group = build_primary_group(
            &id,
            &label,
            &system_path.display().to_string(),
            &primary_config,
        );
        return Ok(ProfileCatalog {
            config: primary_config,
            groups: vec![primary_group],
        });
    }

    let mut primary_label = "built-in".to_string();
    let mut primary_path = "built-in".to_string();
    if system_path.exists() {
        merge_toml_file(&mut primary_config, system_path)?;
        primary_label = system_path.display().to_string();
        primary_path = system_path.display().to_string();
    }

    let user_dir = resolve_user_config_dir();
    if let Some(dir) = &user_dir {
        let user_main = dir.join("profiles.toml");
        if user_main.exists() {
            merge_toml_file(&mut primary_config, &user_main)?;
            primary_label = "profiles.toml".to_string();
            primary_path = user_main.display().to_string();
        }
    }

    let mut groups = vec![build_primary_group(
        "profiles",
        &primary_label,
        &primary_path,
        &primary_config,
    )];

    if let Some(dir) = &user_dir {
        let extra_files = discover_extra_profile_files(dir);
        let mut used_ids: BTreeSet<String> = ["profiles".to_string()].into_iter().collect();
        for (path, is_dropin) in extra_files {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("custom")
                .to_string();
            let id = allocate_group_id(&stem, is_dropin, &mut used_ids);
            let label = if is_dropin {
                format!("profiles.d/{stem}.toml")
            } else {
                format!("{stem}.toml")
            };
            groups.push(parse_isolated_profile_file(
                &path,
                &id,
                &label,
                &stem,
                &base_defaults,
            ));
        }
    }

    let catalog = ProfileCatalog {
        config: primary_config,
        groups,
    };
    validate_catalog(&catalog)?;
    Ok(catalog)
}

fn build_primary_group(id: &str, label: &str, path: &str, cfg: &Config) -> ProfileFileGroup {
    let profiles = cfg
        .profiles
        .iter()
        .map(|(name, profile)| ProfileEntry {
            name: name.clone(),
            target: name.clone(),
            profile: profile.clone(),
        })
        .collect();
    ProfileFileGroup {
        id: id.to_string(),
        label: label.to_string(),
        path: path.to_string(),
        is_primary: true,
        error: None,
        profiles,
    }
}

fn list_toml_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("toml"))
        .collect();
    files.sort();
    files
}

fn discover_extra_profile_files(user_dir: &Path) -> Vec<(PathBuf, bool)> {
    let mut result: Vec<(PathBuf, bool)> = list_toml_files(user_dir)
        .into_iter()
        .filter(|p| p.file_name().and_then(|n| n.to_str()) != Some("profiles.toml"))
        .map(|p| (p, false))
        .collect();
    let dropin_dir = user_dir.join("profiles.d");
    if dropin_dir.is_dir() {
        result.extend(list_toml_files(&dropin_dir).into_iter().map(|p| (p, true)));
    }
    result
}

fn allocate_group_id(stem: &str, is_dropin: bool, used_ids: &mut BTreeSet<String>) -> String {
    let sanitized: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let base = if sanitized.is_empty() {
        "custom".to_string()
    } else {
        sanitized
    };
    let candidate = if !used_ids.contains(&base) {
        base
    } else if is_dropin && !used_ids.contains(&format!("d.{base}")) {
        format!("d.{base}")
    } else {
        let mut n = 2usize;
        loop {
            let next = format!("{base}-{n}");
            if !used_ids.contains(&next) {
                break next;
            }
            n += 1;
        }
    };
    used_ids.insert(candidate.clone());
    candidate
}

fn parse_isolated_profile_file(
    path: &Path,
    id: &str,
    label: &str,
    stem: &str,
    base_defaults: &Config,
) -> ProfileFileGroup {
    let make_err = |err: String| ProfileFileGroup {
        id: id.to_string(),
        label: label.to_string(),
        path: path.display().to_string(),
        is_primary: false,
        error: Some(err),
        profiles: Vec::new(),
    };

    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) => return make_err(err.to_string()),
    };

    let mut entries = Vec::new();
    if let Ok(partial) = toml::from_str::<PartialConfig>(&raw)
        && (!partial.profiles.is_empty()
            || partial.auto.is_some()
            || partial.gpu.is_some()
            || partial.notifications.is_some()
            || partial.workload_detection.is_some()
            || partial.triggers.is_some())
    {
        for (sub_name, sub_profile) in partial.profiles {
            if let Err(err) = validate_safe_identifier("profile name", &sub_name)
                .and_then(|()| validate_profile(&sub_name, &sub_profile))
            {
                return make_err(err.to_string());
            }
            let effective = if sub_profile.system.is_none()
                && let Some(default_prof) = base_defaults.profiles.get(&sub_name)
            {
                let mut merged = default_prof.clone();
                merged.merge(sub_profile);
                merged
            } else {
                sub_profile
            };
            entries.push(ProfileEntry {
                target: format!("{id}:{sub_name}"),
                name: sub_name,
                profile: effective,
            });
        }
    } else {
        let standalone: Profile = match toml::from_str(&raw) {
            Ok(p) => p,
            Err(err) => return make_err(err.to_string()),
        };
        if let Err(err) = validate_safe_identifier("profile name", stem)
            .and_then(|()| validate_profile(stem, &standalone))
        {
            return make_err(err.to_string());
        }
        entries.push(ProfileEntry {
            target: format!("{id}:{stem}"),
            name: stem.to_string(),
            profile: standalone,
        });
    }

    ProfileFileGroup {
        id: id.to_string(),
        label: label.to_string(),
        path: path.display().to_string(),
        is_primary: false,
        error: None,
        profiles: entries,
    }
}

pub fn load_gpu_config(system_path: &Path) -> GpuConfig {
    let mut gpu = GpuConfig::default();
    let mut overlay_path = |path: &Path| {
        if let Ok(raw) = fs::read_to_string(path)
            && let Ok(partial) = toml::from_str::<PartialConfig>(&raw)
            && let Some(pg) = partial.gpu
        {
            overlay_val(&mut gpu.mode, pg.mode);
        }
    };

    if system_path != Path::new(DEFAULT_CONFIG_PATH) {
        if system_path.exists() {
            overlay_path(system_path);
        }
        return gpu;
    }

    if system_path.exists() {
        overlay_path(system_path);
    }
    if let Some(user_dir) = resolve_user_config_dir() {
        let user_main = user_dir.join("profiles.toml");
        if user_main.exists() {
            overlay_path(&user_main);
        }
    }
    gpu
}

fn merge_toml_file(config: &mut Config, path: &Path) -> Result<(), PwrctlError> {
    let raw = fs::read_to_string(path).map_err(|source| PwrctlError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let user_config: PartialConfig =
        toml::from_str(&raw).map_err(|source| PwrctlError::TomlParse {
            path: path.to_path_buf(),
            source,
        })?;
    merge_config(config, user_config);
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
struct PartialConfig {
    auto: Option<PartialAutoConfig>,
    gpu: Option<PartialGpuConfig>,
    notifications: Option<PartialNotificationsConfig>,
    workload_detection: Option<PartialWorkloadDetectionConfig>,
    #[serde(default)]
    profiles: BTreeMap<String, Profile>,
    triggers: Option<Vec<TriggerRule>>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialGpuConfig {
    mode: Option<GpuModeOverride>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialAutoConfig {
    ac_profile: Option<String>,
    bat_profile: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialNotificationsConfig {
    enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct PartialWorkloadDetectionConfig {
    enabled: Option<bool>,
    profile: Option<String>,
    cooldown_secs: Option<u64>,
    on_battery: Option<bool>,
    detect_proton_wine: Option<bool>,
    detect_dgpu_busy: Option<bool>,
    dgpu_busy_threshold_pct: Option<u32>,
    processes: Option<Vec<String>>,
}

trait Merge {
    fn merge(&mut self, other: Self);
}

fn overlay_opt<T>(dst: &mut Option<T>, src: Option<T>) {
    if src.is_some() {
        *dst = src;
    }
}

fn overlay_val<T>(dst: &mut T, src: Option<T>) {
    if let Some(val) = src {
        *dst = val;
    }
}

fn merge_opt<T: Merge + Default>(dst: &mut Option<T>, src: Option<T>) {
    if let Some(over) = src {
        dst.get_or_insert_with(T::default).merge(over);
    }
}

macro_rules! impl_merge_options {
    ($ty:ty => $($field:ident),+ $(,)?) => {
        impl Merge for $ty {
            fn merge(&mut self, other: Self) {
                $(overlay_opt(&mut self.$field, other.$field);)+
            }
        }
    };
}

impl_merge_options!(CpuConfig => governor, epp, boost, min_freq_khz, max_freq_khz);
impl_merge_options!(RyzenAdjConfig => stapm_limit_mw, slow_limit_mw, fast_limit_mw, tctl_temp_c, mode);
impl_merge_options!(IntelRaplConfig => pl1_mw, pl2_mw);
impl_merge_options!(IGpuConfig => dpm_level, dpm_state, panel_power_savings);
impl_merge_options!(DGpuConfig => rtd3_runtime_pm, force_sleep, protected_processes, pci_remove_on_fail);
impl_merge_options!(SystemConfig => pcie_aspm, pci_runtime_pm, pci_pm_exclude_drivers, pci_pm_exclude_devices, audio_power_save_sec, wifi_power_save, usb_autosuspend);
impl_merge_options!(DisplayConfig => brightness_percent);
impl_merge_options!(WmConfig => enabled, compositor, detach_dgpu_outputs, refresh_rate_hz, output_name, gpu_env, visual_effects);

impl Merge for Profile {
    fn merge(&mut self, other: Self) {
        overlay_opt(&mut self.description, other.description);
        overlay_opt(&mut self.platform_profile, other.platform_profile);
        merge_opt(&mut self.cpu, other.cpu);
        merge_opt(&mut self.ryzenadj, other.ryzenadj);
        merge_opt(&mut self.intel_rapl, other.intel_rapl);
        merge_opt(&mut self.igpu, other.igpu);
        merge_opt(&mut self.dgpu, other.dgpu);
        merge_opt(&mut self.system, other.system);
        merge_opt(&mut self.display, other.display);
        merge_opt(&mut self.wm, other.wm);
    }
}

macro_rules! overlay_fields {
    ($dst:expr, $src:expr => $($field:ident),+ $(,)?) => {
        $(overlay_val(&mut $dst.$field, $src.$field);)+
    };
}

fn merge_config(base: &mut Config, overlay: PartialConfig) {
    if let Some(auto) = overlay.auto {
        overlay_fields!(base.auto, auto => ac_profile, bat_profile);
    }
    if let Some(gpu) = overlay.gpu {
        overlay_fields!(base.gpu, gpu => mode);
    }
    if let Some(notif) = overlay.notifications {
        overlay_fields!(base.notifications, notif => enabled);
    }
    if let Some(wd) = overlay.workload_detection {
        overlay_fields!(
            base.workload_detection,
            wd =>
                enabled,
                profile,
                cooldown_secs,
                on_battery,
                detect_proton_wine,
                detect_dgpu_busy,
                dgpu_busy_threshold_pct,
                processes
        );
    }
    for (name, user_profile) in overlay.profiles {
        match base.profiles.get_mut(&name) {
            Some(existing) => existing.merge(user_profile),
            None => {
                base.profiles.insert(name, user_profile);
            }
        }
    }
    overlay_val(&mut base.triggers, overlay.triggers);
}

fn validate_catalog(catalog: &ProfileCatalog) -> Result<(), PwrctlError> {
    validate_config_with(&catalog.config, |target| catalog.contains_target(target))
}

fn validate_config(config: &Config) -> Result<(), PwrctlError> {
    validate_config_with(config, |target| config.profiles.contains_key(target))
}

fn validate_config_with(
    config: &Config,
    has_profile: impl Fn(&str) -> bool,
) -> Result<(), PwrctlError> {
    if !has_profile(&config.auto.ac_profile) {
        return Err(PwrctlError::Validation(format!(
            "auto.ac_profile '{}' does not exist in profiles",
            config.auto.ac_profile
        )));
    }
    if !has_profile(&config.auto.bat_profile) {
        return Err(PwrctlError::Validation(format!(
            "auto.bat_profile '{}' does not exist in profiles",
            config.auto.bat_profile
        )));
    }
    if !has_profile(&config.workload_detection.profile) {
        return Err(PwrctlError::Validation(format!(
            "workload_detection.profile '{}' does not exist in profiles",
            config.workload_detection.profile
        )));
    }
    if !(1..=100).contains(&config.workload_detection.dgpu_busy_threshold_pct) {
        return Err(PwrctlError::Validation(format!(
            "workload_detection.dgpu_busy_threshold_pct ({}) must be 1..=100",
            config.workload_detection.dgpu_busy_threshold_pct
        )));
    }

    for (name, profile) in &config.profiles {
        validate_safe_identifier("profile name", name)?;
        validate_profile(name, profile)?;
    }
    for rule in &config.triggers {
        if !has_profile(&rule.profile) {
            return Err(PwrctlError::Validation(format!(
                "trigger '{}' references unknown profile '{}'",
                rule.name, rule.profile
            )));
        }
        validate_trigger_bounds(rule)?;
    }
    Ok(())
}

fn check_opt_ident(ctx: &str, field: &str, val: Option<&str>) -> Result<(), PwrctlError> {
    if let Some(v) = val {
        validate_safe_identifier(&format!("{ctx} {field}"), v)?;
    }
    Ok(())
}

fn check_range<T: PartialOrd + fmt::Display>(
    ctx: &str,
    field: &str,
    val: Option<T>,
    min: T,
    max: T,
    unit: &str,
) -> Result<(), PwrctlError> {
    if let Some(v) = val
        && (v < min || v > max)
    {
        let suffix = if unit.is_empty() {
            String::new()
        } else {
            format!(" {unit}")
        };
        return Err(PwrctlError::Validation(format!(
            "{ctx}: {field} ({v}) must be {min}..={max}{suffix}"
        )));
    }
    Ok(())
}

fn validate_trigger_bounds(rule: &TriggerRule) -> Result<(), PwrctlError> {
    let ctx = format!("trigger '{}'", rule.name);
    check_range(&ctx, "battery_below", rule.battery_below, 1, 100, "")?;
    check_range(&ctx, "battery_above", rule.battery_above, 0, 100, "")?;
    if let (Some(above), Some(below)) = (rule.battery_above, rule.battery_below)
        && above > below
    {
        return Err(PwrctlError::Validation(format!(
            "{ctx}: battery_above ({above}) > battery_below ({below})"
        )));
    }
    check_range(&ctx, "temp_above_c", rule.temp_above_c, 40, 105, "C")
}

fn validate_safe_identifier(field: &str, value: &str) -> Result<(), PwrctlError> {
    let valid = !value.is_empty()
        && !value.contains("..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'));
    if !valid {
        return Err(PwrctlError::Validation(format!(
            "invalid {field} '{value}': allowed characters [a-zA-Z0-9_.:-], no '..'"
        )));
    }
    Ok(())
}

fn validate_profile(name: &str, profile: &Profile) -> Result<(), PwrctlError> {
    let ctx = format!("profile '{name}'");
    check_opt_ident(
        &ctx,
        "platform_profile",
        profile.platform_profile.as_deref(),
    )?;

    if let Some(cpu) = &profile.cpu {
        check_opt_ident(&ctx, "cpu.governor", cpu.governor.as_deref())?;
        check_opt_ident(&ctx, "cpu.epp", cpu.epp.as_deref())?;
        if let (Some(min_khz), Some(max_khz)) = (cpu.min_freq_khz, cpu.max_freq_khz)
            && min_khz > max_khz
        {
            return Err(PwrctlError::Validation(format!(
                "{ctx}: cpu.min_freq_khz ({min_khz}) > cpu.max_freq_khz ({max_khz})"
            )));
        }
    }

    if let Some(ryzen) = &profile.ryzenadj {
        check_range(
            &ctx,
            "ryzenadj.stapm_limit_mw",
            ryzen.stapm_limit_mw,
            5_000,
            u32::MAX,
            "mW",
        )?;
        check_range(
            &ctx,
            "ryzenadj.tctl_temp_c",
            ryzen.tctl_temp_c,
            50,
            105,
            "C",
        )?;
    }

    if let Some(rapl) = &profile.intel_rapl {
        check_range(
            &ctx,
            "intel_rapl.pl1_mw",
            rapl.pl1_mw,
            5_000,
            u32::MAX,
            "mW",
        )?;
        check_range(
            &ctx,
            "intel_rapl.pl2_mw",
            rapl.pl2_mw,
            5_000,
            u32::MAX,
            "mW",
        )?;
    }

    if let Some(igpu) = &profile.igpu {
        check_opt_ident(&ctx, "igpu.dpm_level", igpu.dpm_level.as_deref())?;
        check_opt_ident(&ctx, "igpu.dpm_state", igpu.dpm_state.as_deref())?;
        check_range(
            &ctx,
            "igpu.panel_power_savings",
            igpu.panel_power_savings,
            0,
            4,
            "",
        )?;
    }

    if let Some(sys) = &profile.system {
        if let Some(aspm) = &sys.pcie_aspm
            && !VALID_ASPM_POLICIES.contains(&aspm.as_str())
        {
            return Err(PwrctlError::Validation(format!(
                "{ctx}: invalid system.pcie_aspm '{aspm}'"
            )));
        }
        for (field, list) in [
            (
                "pci_pm_exclude_drivers",
                sys.pci_pm_exclude_drivers.as_deref(),
            ),
            (
                "pci_pm_exclude_devices",
                sys.pci_pm_exclude_devices.as_deref(),
            ),
        ] {
            for item in list.unwrap_or_default() {
                validate_safe_identifier(&format!("{ctx} {field}"), item)?;
            }
        }
    }

    if let Some(disp) = &profile.display {
        check_range(
            &ctx,
            "display.brightness_percent",
            disp.brightness_percent,
            1,
            100,
            "%",
        )?;
    }

    if let Some(wm) = &profile.wm {
        check_opt_ident(&ctx, "wm.compositor", wm.compositor.as_deref())?;
        check_opt_ident(&ctx, "wm.output_name", wm.output_name.as_deref())?;
        check_range(
            &ctx,
            "wm.refresh_rate_hz",
            wm.refresh_rate_hz,
            30,
            360,
            "Hz",
        )?;
        if let Some(gpu_env) = &wm.gpu_env
            && !matches!(gpu_env.as_str(), "igpu" | "auto")
        {
            return Err(PwrctlError::Validation(format!(
                "{ctx}: wm.gpu_env '{gpu_env}' must be 'igpu' or 'auto'"
            )));
        }
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RefreshRateSelection {
    pub ultra_eco_hz: Option<u32>,
    pub eco_work_hz: Option<u32>,
    pub ac_performance_hz: Option<u32>,
}

pub fn generate_config_toml(hw: &HardwareInfo, rates: Option<RefreshRateSelection>) -> String {
    let mut cfg = default_config_for_hw(hw);
    if let Some(sel) = rates {
        for (name, hz) in [
            ("ultra-eco", sel.ultra_eco_hz),
            ("eco-work", sel.eco_work_hz),
            ("ac-performance", sel.ac_performance_hz),
        ] {
            if let Some(profile) = cfg.profiles.get_mut(name)
                && let Some(wm) = profile.wm.as_mut()
            {
                wm.refresh_rate_hz = hz;
            }
        }
    }
    let body = toml::to_string_pretty(&cfg).unwrap_or_default();
    let dgpu_label = match (&hw.dgpu, &hw.igpu) {
        (Some(d), _) => d.gpu.display_name.as_str(),
        (None, Some(_)) => "None (UMA/iGPU-only)",
        (None, None) => "None",
    };
    format!(
        "# Auto-generated pwrctl configuration\n\
         # Machine  : {}\n\
         # CPU      : {} ({})\n\
         # GPU Mode : {}\n\
         # dGPU     : {}\n\
         #\n\
         # Layering order:\n\
         #   1. Built-in adaptive defaults\n\
         #   2. /etc/pwrctl/profiles.toml\n\
         #   3. ~/.config/pwrctl/profiles.toml\n\
         #   4. ~/.config/pwrctl/profiles.d/*.toml (drop-in profiles)\n\n\
         {body}",
        hw.machine_name,
        hw.cpu_model,
        hw.cpu_vendor.as_str(),
        hw.gpu_topology.display_label(),
        dgpu_label
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{DGpuDevice, GpuDevice};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn fixture_amd_nvidia_hw() -> HardwareInfo {
        HardwareInfo {
            machine_name: "Test AMD+NVIDIA Laptop".to_string(),
            cpu_vendor: CpuVendor::Amd,
            cpu_model: "AMD Ryzen 9 8945HS".to_string(),
            cpu_min_khz: Some(402_786),
            cpu_max_khz: Some(5_263_061),
            cpu_base_khz: None,
            cpu_lowest_nonlinear_khz: Some(1_100_947),
            boost_knob: None,
            intel_rapl_dir: None,
            platform_profile_choices: vec![
                "low-power".to_string(),
                "balanced".to_string(),
                "performance".to_string(),
            ],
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
                display_name: "AMD Radeon GPU".to_string(),
            }),
            dgpu: Some(DGpuDevice {
                gpu: GpuDevice {
                    pci_addr: "0000:01:00.0".to_string(),
                    vendor_id: "10de".to_string(),
                    device_id: "28a0".to_string(),
                    driver: Some("nvidia".to_string()),
                    drm_card: Some("card0".to_string()),
                    drm_render: Some("renderD129".to_string()),
                    display_name: "NVIDIA RTX 4060".to_string(),
                },
                audio_pci_addr: Some("0000:01:00.1".to_string()),
                parent_bridge_addr: Some("0000:00:01.1".to_string()),
                is_nvidia: true,
            }),
            wifi_devices: vec![("0000:04:00.0".to_string(), "mt7921e".to_string())],
            internal_output: Some("eDP-1".to_string()),
            internal_refresh_rates: vec![60, 144],
            cpu_temp_source: None,
            apu_power_hwmon: None,
            fan_hwmon: None,
            fan_pwm_path: None,
            fan_pwm_enable_path: None,
            backlight_dir: None,
        }
    }

    fn fixture_intel_igpu_hw() -> HardwareInfo {
        HardwareInfo {
            machine_name: "Test Intel Ultrabook".to_string(),
            cpu_vendor: CpuVendor::Intel,
            cpu_model: "Intel Core Ultra 7".to_string(),
            cpu_min_khz: Some(400_000),
            cpu_max_khz: Some(4_800_000),
            cpu_base_khz: Some(3_000_000),
            cpu_lowest_nonlinear_khz: Some(800_000),
            boost_knob: None,
            intel_rapl_dir: Some(Path::new("/sys/class/powercap/intel-rapl:0")),
            platform_profile_choices: vec![
                "quiet".to_string(),
                "balanced".to_string(),
                "performance".to_string(),
            ],
            ac_supply_path: None,
            battery_supply_path: None,
            gpu_topology: GpuTopology::IntegratedOnly,
            igpu: Some(GpuDevice {
                pci_addr: "0000:00:02.0".to_string(),
                vendor_id: "8086".to_string(),
                device_id: "7d55".to_string(),
                driver: Some("i915".to_string()),
                drm_card: Some("card0".to_string()),
                drm_render: Some("renderD128".to_string()),
                display_name: "Intel Graphics".to_string(),
            }),
            dgpu: None,
            wifi_devices: vec![("0000:00:14.3".to_string(), "iwlwifi".to_string())],
            internal_output: Some("eDP-1".to_string()),
            internal_refresh_rates: vec![60],
            cpu_temp_source: None,
            apu_power_hwmon: None,
            fan_hwmon: None,
            fan_pwm_path: None,
            fan_pwm_enable_path: None,
            backlight_dir: None,
        }
    }

    fn fixture_discrete_only_nvidia_hw() -> HardwareInfo {
        HardwareInfo {
            machine_name: "Test Discrete-Only PC".to_string(),
            cpu_vendor: CpuVendor::Amd,
            cpu_model: "AMD Ryzen 7 7800X3D".to_string(),
            cpu_min_khz: Some(400_000),
            cpu_max_khz: Some(5_050_000),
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
                    display_name: "NVIDIA GeForce RTX 4080".to_string(),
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
        }
    }

    #[test]
    fn generated_toml_validates_for_hybrid_uma_and_discrete_only_fixtures() {
        for hw in [
            fixture_amd_nvidia_hw(),
            fixture_intel_igpu_hw(),
            fixture_discrete_only_nvidia_hw(),
        ] {
            let mut cfg = default_config_for_hw(&hw);
            let toml_str = generate_config_toml(&hw, None);
            let parsed: PartialConfig = toml::from_str(&toml_str).unwrap();
            merge_config(&mut cfg, parsed);
            assert!(validate_config(&cfg).is_ok());
        }
        let intel_cfg = default_config_for_hw(&fixture_intel_igpu_hw());
        assert_eq!(
            intel_cfg.profiles["ultra-eco"].platform_profile.as_deref(),
            Some("quiet")
        );
    }

    #[test]
    fn discrete_only_defaults_omit_dual_gpu_knobs_and_protect_driver() {
        let hw = fixture_discrete_only_nvidia_hw();
        let cfg = default_config_for_hw(&hw);

        assert!(cfg.workload_detection.detect_dgpu_busy);
        for name in ["ultra-eco", "eco-work", "ac-performance"] {
            let p = &cfg.profiles[name];
            assert!(p.dgpu.is_none(), "{name} should not emit [dgpu]");
            let wm = p.wm.as_ref().unwrap();
            assert_eq!(wm.detach_dgpu_outputs, Some(false));
            assert!(wm.gpu_env.is_none());
            let excl = p
                .system
                .as_ref()
                .unwrap()
                .pci_pm_exclude_drivers
                .as_ref()
                .unwrap();
            assert!(
                excl.iter().any(|d| d == "nvidia"),
                "{name} must exclude primary nvidia driver from PCI runtime PM"
            );
        }
        let crit = cfg
            .triggers
            .iter()
            .find(|t| t.name == "critical-battery")
            .unwrap();
        assert_eq!(crit.force, Some(false));
    }

    #[test]
    fn gpu_mode_override_parses_and_resolves_topology() {
        let hw = fixture_amd_nvidia_hw();
        let mut cfg = default_config_for_hw(&hw);
        let over: PartialConfig = toml::from_str(
            r#"
[gpu]
mode = "discrete_only"
"#,
        )
        .unwrap();
        merge_config(&mut cfg, over);
        assert_eq!(cfg.gpu.mode, GpuModeOverride::DiscreteOnly);
        assert_eq!(
            resolve_effective_topology(&hw, &cfg.gpu),
            GpuTopology::DiscreteOnly
        );
    }

    #[test]
    fn safe_identifier_rejects_traversal_and_shell_chars() {
        let mut cfg = default_config_for_hw(&fixture_intel_igpu_hw());
        let bad: PartialConfig = toml::from_str(
            r#"
[profiles.eco-work.cpu]
epp = "power; rm -rf /"
"#,
        )
        .unwrap();
        merge_config(&mut cfg, bad);
        assert!(validate_config(&cfg).is_err());

        let mut cfg2 = default_config_for_hw(&fixture_intel_igpu_hw());
        let bad_path: PartialConfig = toml::from_str(
            r#"
[profiles.eco-work.wm]
output_name = "../evil"
"#,
        )
        .unwrap();
        merge_config(&mut cfg2, bad_path);
        assert!(validate_config(&cfg2).is_err());
    }

    #[test]
    fn isolated_profile_groups_keep_duplicate_names_separate() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = env::temp_dir().join(format!("pwrctl_isolated_{nanos}"));
        let dropin_dir = tmp_dir.join("profiles.d");
        fs::create_dir_all(&dropin_dir).unwrap();

        fs::write(
            tmp_dir.join("travel.toml"),
            r#"
[profiles.eco-work]
description = "Travel eco"
platform_profile = "low-power"

[profiles.eco-work.cpu]
max_freq_khz = 2600000
"#,
        )
        .unwrap();

        fs::write(
            dropin_dir.join("quiet.toml"),
            r#"
description = "Quiet standalone"
platform_profile = "low-power"

[cpu]
max_freq_khz = 2400000
"#,
        )
        .unwrap();

        fs::write(dropin_dir.join("broken.toml"), "this is = [not valid toml").unwrap();

        let hw = fixture_amd_nvidia_hw();
        let base_cfg = default_config_for_hw(&hw);
        let mut groups = vec![build_primary_group(
            "profiles",
            "profiles.toml",
            "built-in",
            &base_cfg,
        )];
        let mut used: BTreeSet<String> = ["profiles".to_string()].into_iter().collect();
        for (path, is_dropin) in discover_extra_profile_files(&tmp_dir) {
            let stem = path.file_stem().unwrap().to_str().unwrap().to_string();
            let id = allocate_group_id(&stem, is_dropin, &mut used);
            let label = if is_dropin {
                format!("profiles.d/{stem}.toml")
            } else {
                format!("{stem}.toml")
            };
            groups.push(parse_isolated_profile_file(
                &path, &id, &label, &stem, &base_cfg,
            ));
        }

        let catalog = ProfileCatalog {
            config: base_cfg,
            groups,
        };
        assert_eq!(catalog.groups.len(), 4);

        let (t1, p1) = catalog.resolve_profile("eco-work").unwrap();
        assert_eq!(t1, "eco-work");
        assert_eq!(p1.cpu.as_ref().unwrap().max_freq_khz, Some(3_420_989));

        let (t2, p2) = catalog.resolve_profile("travel:eco-work").unwrap();
        assert_eq!(t2, "travel:eco-work");
        assert_eq!(p2.cpu.as_ref().unwrap().max_freq_khz, Some(2_600_000));

        let (t3, _) = catalog.resolve_profile("quiet").unwrap();
        assert_eq!(t3, "quiet:quiet");

        let broken = catalog.groups.iter().find(|g| g.id == "broken").unwrap();
        assert!(broken.error.is_some());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn ambiguous_bare_profile_name_requires_file_prefix() {
        let hw = fixture_amd_nvidia_hw();
        let base_cfg = default_config_for_hw(&hw);
        let p = base_cfg.profiles["eco-work"].clone();
        let catalog = ProfileCatalog {
            config: base_cfg,
            groups: vec![
                ProfileFileGroup {
                    id: "work".to_string(),
                    label: "work.toml".to_string(),
                    path: "/tmp/work.toml".to_string(),
                    is_primary: false,
                    error: None,
                    profiles: vec![ProfileEntry {
                        name: "focus".to_string(),
                        target: "work:focus".to_string(),
                        profile: p.clone(),
                    }],
                },
                ProfileFileGroup {
                    id: "travel".to_string(),
                    label: "travel.toml".to_string(),
                    path: "/tmp/travel.toml".to_string(),
                    is_primary: false,
                    error: None,
                    profiles: vec![ProfileEntry {
                        name: "focus".to_string(),
                        target: "travel:focus".to_string(),
                        profile: p,
                    }],
                },
            ],
        };
        assert!(catalog.resolve_profile("focus").is_err());
        assert_eq!(
            catalog.resolve_profile("work:focus").unwrap().0,
            "work:focus"
        );
    }

    #[test]
    fn adaptive_refresh_rates_depend_on_detected_modes() {
        let cfg_dual = default_config_for_hw(&fixture_amd_nvidia_hw());
        assert_eq!(
            cfg_dual.profiles["ultra-eco"]
                .wm
                .as_ref()
                .and_then(|w| w.refresh_rate_hz),
            Some(60)
        );
        assert_eq!(
            cfg_dual.profiles["eco-work"]
                .wm
                .as_ref()
                .and_then(|w| w.refresh_rate_hz),
            Some(60)
        );
        assert_eq!(
            cfg_dual.profiles["ac-performance"]
                .wm
                .as_ref()
                .and_then(|w| w.refresh_rate_hz),
            Some(144)
        );

        let mut hw_165 = fixture_amd_nvidia_hw();
        hw_165.internal_refresh_rates = vec![60, 120, 165];
        let cfg_165 = default_config_for_hw(&hw_165);
        assert_eq!(
            cfg_165.profiles["ac-performance"]
                .wm
                .as_ref()
                .and_then(|w| w.refresh_rate_hz),
            Some(165)
        );

        let cfg_single = default_config_for_hw(&fixture_intel_igpu_hw());
        assert_eq!(
            cfg_single.profiles["ultra-eco"]
                .wm
                .as_ref()
                .and_then(|w| w.refresh_rate_hz),
            None
        );
        assert_eq!(
            cfg_single.profiles["ac-performance"]
                .wm
                .as_ref()
                .and_then(|w| w.refresh_rate_hz),
            None
        );
    }

    #[test]
    fn generate_config_with_refresh_applies_user_selection() {
        let hw = fixture_amd_nvidia_hw();
        let toml_str = generate_config_toml(
            &hw,
            Some(RefreshRateSelection {
                ultra_eco_hz: Some(60),
                eco_work_hz: None,
                ac_performance_hz: Some(120),
            }),
        );
        let parsed: PartialConfig = toml::from_str(&toml_str).unwrap();
        let mut cfg = default_config_for_hw(&hw);
        assert_eq!(
            parsed.profiles["ultra-eco"]
                .wm
                .as_ref()
                .and_then(|w| w.refresh_rate_hz),
            Some(60)
        );
        assert_eq!(
            parsed.profiles["eco-work"]
                .wm
                .as_ref()
                .and_then(|w| w.refresh_rate_hz),
            None
        );
        assert_eq!(
            parsed.profiles["ac-performance"]
                .wm
                .as_ref()
                .and_then(|w| w.refresh_rate_hz),
            Some(120)
        );
        merge_config(&mut cfg, parsed);
        assert!(validate_config(&cfg).is_ok());
    }
}
