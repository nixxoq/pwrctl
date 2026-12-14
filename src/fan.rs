use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{env, fmt, fs, thread};

use serde::{Deserialize, Serialize};

use crate::error::PwrctlError;
use crate::hardware::{BoostKnob, HardwareInfo};
use crate::{apply, config, sysfs};

const FAN_STATE_PATH: &str = "/run/pwrctl/fan_state.toml";
const ASUS_POLICY_PATH: &str = "/sys/devices/platform/asus-nb-wmi/throttle_thermal_policy";
const NBFC_SOCKET_PATH: &str = "/run/nbfc_service.socket";

pub const SAFETY_TEMP_C: f64 = 88.0;
const HYSTERESIS_C: f64 = 3.0;
const MIN_CURVE_TEMP: u8 = 25;
const MAX_CURVE_TEMP: u8 = 95;
const MIN_TEMP_GAP: u8 = 2;

pub const SILENT_CURVE: [CurvePoint; 5] = [
    CurvePoint { temp: 50, speed: 0 },
    CurvePoint {
        temp: 60,
        speed: 20,
    },
    CurvePoint {
        temp: 70,
        speed: 40,
    },
    CurvePoint {
        temp: 80,
        speed: 65,
    },
    CurvePoint {
        temp: 88,
        speed: 100,
    },
];

pub const NORMAL_CURVE: [CurvePoint; 5] = [
    CurvePoint { temp: 45, speed: 0 },
    CurvePoint {
        temp: 55,
        speed: 35,
    },
    CurvePoint {
        temp: 65,
        speed: 55,
    },
    CurvePoint {
        temp: 75,
        speed: 75,
    },
    CurvePoint {
        temp: 85,
        speed: 100,
    },
];

pub const PERFORMANCE_CURVE: [CurvePoint; 5] = [
    CurvePoint {
        temp: 40,
        speed: 30,
    },
    CurvePoint {
        temp: 50,
        speed: 55,
    },
    CurvePoint {
        temp: 60,
        speed: 75,
    },
    CurvePoint {
        temp: 70,
        speed: 90,
    },
    CurvePoint {
        temp: 80,
        speed: 100,
    },
];

pub const DEFAULT_CUSTOM_CURVE: [CurvePoint; 5] = [
    CurvePoint { temp: 45, speed: 0 },
    CurvePoint {
        temp: 55,
        speed: 30,
    },
    CurvePoint {
        temp: 65,
        speed: 55,
    },
    CurvePoint {
        temp: 75,
        speed: 80,
    },
    CurvePoint {
        temp: 85,
        speed: 100,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub temp: u8,
    pub speed: u8,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FanMode {
    #[default]
    Auto,
    Silent,
    Normal,
    Performance,
    Custom,
}

impl FanMode {
    pub fn as_str(self) -> &'static str {
        match self {
            FanMode::Auto => "auto",
            FanMode::Silent => "silent",
            FanMode::Normal => "normal",
            FanMode::Performance => "performance",
            FanMode::Custom => "custom",
        }
    }
}

impl fmt::Display for FanMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ApplyPolicy {
    BackgroundTick,
    ExplicitChange,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FanConfig {
    #[serde(default = "default_true")]
    pub fan_enabled: bool,
    #[serde(default)]
    pub mode: FanMode,
    #[serde(default = "default_custom_curve")]
    pub custom_curve: [CurvePoint; 5],
}

impl Default for FanConfig {
    fn default() -> Self {
        Self {
            fan_enabled: true,
            mode: FanMode::Auto,
            custom_curve: DEFAULT_CUSTOM_CURVE,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_custom_curve() -> [CurvePoint; 5] {
    DEFAULT_CUSTOM_CURVE
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct FanRuntimeState {
    auto_preset: Option<FanMode>,
    last_target_speed: Option<u8>,
    last_temp_c: Option<f64>,
    last_mode: Option<FanMode>,
    last_fan_enabled: Option<bool>,
    last_applied: Option<String>,
    updated_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct PresetCurves {
    silent: &'static [CurvePoint; 5],
    normal: &'static [CurvePoint; 5],
    performance: &'static [CurvePoint; 5],
}

#[derive(Debug, Clone, Serialize)]
pub struct FanStatus {
    pub turbo_enabled: Option<bool>,
    pub fan_enabled: bool,
    pub mode: FanMode,
    pub effective_preset: FanMode,
    pub target_speed_pct: u8,
    pub cpu_temp_c: Option<f64>,
    pub fan_rpm: Option<u64>,
    pub ac_online: bool,
    pub cpu_load_pct: f64,
    pub platform_profile: Option<String>,
    pub backend: &'static str,
    pub applied_tier: Cow<'static, str>,
    pub safety_override: bool,
    pub needs_sudo_setup: bool,
    pub error: Option<String>,
    pub custom_curve: [CurvePoint; 5],
    presets: PresetCurves,
    pub cpu_max_ghz: Option<f64>,
    pub cpu_base_ghz: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TurboStatus {
    pub turbo_enabled: Option<bool>,
    pub cpu_max_ghz: Option<f64>,
    pub cpu_base_ghz: Option<f64>,
}

enum FanBackend<'a> {
    Nbfc(PathBuf),
    HwmonPwm {
        pwm_path: &'a Path,
        enable_path: &'a Path,
    },
    PlatformTier {
        asus_policy: Option<&'static Path>,
        profile_path: Option<PathBuf>,
        pwm_enable: Option<&'a Path>,
        name: &'static str,
    },
}

impl FanBackend<'_> {
    fn name(&self) -> &'static str {
        match self {
            FanBackend::Nbfc(_) => "nbfc",
            FanBackend::HwmonPwm { .. } => "hwmon-pwm",
            FanBackend::PlatformTier { name, .. } => name,
        }
    }
}

pub fn read_turbo_enabled(hw: &HardwareInfo) -> Option<bool> {
    let knob = hw.boost_knob?;
    let val = sysfs::read_trimmed(knob.path())?;
    match knob {
        BoostKnob::AmdBoost => Some(val == "1"),
        BoostKnob::IntelNoTurbo => Some(val == "0"),
    }
}

pub fn set_turbo_enabled(hw: &HardwareInfo, enabled: bool) -> Result<bool, PwrctlError> {
    let Some(knob) = hw.boost_knob else {
        return Err(PwrctlError::Validation(
            "CPU boost/turbo sysfs interface not found".to_string(),
        ));
    };
    let val = match knob {
        BoostKnob::AmdBoost => {
            if enabled {
                "1"
            } else {
                "0"
            }
        }
        BoostKnob::IntelNoTurbo => {
            if enabled {
                "0"
            } else {
                "1"
            }
        }
    };
    let path = knob.path();
    fs::write(path, val).map_err(|source| PwrctlError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(enabled)
}

pub fn turbo_status(hw: &HardwareInfo) -> TurboStatus {
    TurboStatus {
        turbo_enabled: read_turbo_enabled(hw),
        cpu_max_ghz: hw.cpu_max_khz.map(khz_to_ghz),
        cpu_base_ghz: hw
            .cpu_base_khz
            .or(hw.cpu_lowest_nonlinear_khz)
            .map(khz_to_ghz),
    }
}

fn khz_to_ghz(khz: u64) -> f64 {
    ((khz as f64 / 1_000_000.0) * 10.0).round() / 10.0
}

pub fn resolve_fan_config_path() -> PathBuf {
    config::resolve_user_config_dir()
        .unwrap_or_else(|| PathBuf::from("/etc/pwrctl"))
        .join("fan.toml")
}

pub fn load_fan_config() -> FanConfig {
    let path = resolve_fan_config_path();
    let Ok(raw) = fs::read_to_string(&path) else {
        return FanConfig::default();
    };
    let Ok(mut cfg) = toml::from_str::<FanConfig>(&raw) else {
        return FanConfig::default();
    };
    sanitize_curve(&mut cfg.custom_curve);
    cfg
}

pub fn save_fan_config(cfg: &FanConfig) -> Result<(), PwrctlError> {
    let path = resolve_fan_config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| PwrctlError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let body = toml::to_string_pretty(cfg).map_err(PwrctlError::TomlSerialize)?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, body).map_err(|source| PwrctlError::Io {
        path: tmp.clone(),
        source,
    })?;
    fs::rename(&tmp, &path).map_err(|source| PwrctlError::Io { path, source })
}

fn sanitize_curve(curve: &mut [CurvePoint; 5]) {
    for pt in curve.iter_mut() {
        pt.temp = pt.temp.clamp(MIN_CURVE_TEMP, MAX_CURVE_TEMP);
        pt.speed = pt.speed.min(100);
    }
    curve.sort_by_key(|p| p.temp);
}

pub fn update_curve_point(
    cfg: &mut FanConfig,
    idx: usize,
    raw_temp: u8,
    raw_speed: u8,
) -> Result<CurvePoint, PwrctlError> {
    if idx >= cfg.custom_curve.len() {
        return Err(PwrctlError::Validation(format!(
            "curve point index {idx} out of range 0..{}",
            cfg.custom_curve.len() - 1
        )));
    }
    let mut temp = raw_temp.clamp(MIN_CURVE_TEMP, MAX_CURVE_TEMP);
    let speed = raw_speed.min(100);
    if idx > 0 {
        let min_allowed = cfg.custom_curve[idx - 1].temp.saturating_add(MIN_TEMP_GAP);
        if temp < min_allowed {
            temp = min_allowed;
        }
    }
    if idx + 1 < cfg.custom_curve.len() {
        let max_allowed = cfg.custom_curve[idx + 1].temp.saturating_sub(MIN_TEMP_GAP);
        if temp > max_allowed {
            temp = max_allowed;
        }
    }
    let point = CurvePoint { temp, speed };
    cfg.custom_curve[idx] = point;
    cfg.mode = FanMode::Custom;
    Ok(point)
}

fn load_fan_runtime_state() -> FanRuntimeState {
    fs::read_to_string(FAN_STATE_PATH)
        .ok()
        .and_then(|raw| toml::from_str::<FanRuntimeState>(&raw).ok())
        .unwrap_or_default()
}

fn save_fan_runtime_state(state: &FanRuntimeState) {
    let path = Path::new(FAN_STATE_PATH);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(body) = toml::to_string_pretty(state) {
        let tmp = path.with_extension("toml.tmp");
        if fs::write(&tmp, body).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}

fn find_binary_in_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn detect_fan_backend(hw: &HardwareInfo) -> FanBackend<'_> {
    if Path::new(NBFC_SOCKET_PATH).exists()
        && let Some(nbfc) = find_binary_in_path("nbfc")
    {
        return FanBackend::Nbfc(nbfc);
    }
    if let (Some(pwm), Some(enable)) = (
        hw.fan_pwm_path.as_deref(),
        hw.fan_pwm_enable_path.as_deref(),
    ) {
        return FanBackend::HwmonPwm {
            pwm_path: pwm,
            enable_path: enable,
        };
    }
    let asus_policy = Path::new(ASUS_POLICY_PATH);
    let asus_opt = asus_policy.exists().then_some(asus_policy);
    let profile_path = sysfs::find_platform_profile_path();
    let name = if asus_opt.is_some() {
        "asus-nb-wmi"
    } else if hw.fan_pwm_enable_path.is_some() {
        "hwmon-tier"
    } else if profile_path.is_some() {
        "platform-profile"
    } else {
        "none"
    };
    FanBackend::PlatformTier {
        asus_policy: asus_opt,
        profile_path,
        pwm_enable: hw.fan_pwm_enable_path.as_deref(),
        name,
    }
}

fn read_cpu_load_pct() -> f64 {
    let Ok(raw) = fs::read_to_string("/proc/loadavg") else {
        return 0.0;
    };
    let Some(load1) = raw
        .split_whitespace()
        .next()
        .and_then(|s| s.parse::<f64>().ok())
    else {
        return 0.0;
    };
    let cpus = thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    let pct = ((load1 / cpus) * 100.0).clamp(0.0, 100.0);
    (pct * 10.0).round() / 10.0
}

pub fn resolve_auto_preset(
    temp_c: Option<f64>,
    ac_online: bool,
    load_pct: f64,
    prev_preset: Option<FanMode>,
) -> FanMode {
    let t = temp_c.unwrap_or(55.0);

    if !ac_online {
        if t >= 78.0 {
            return FanMode::Performance;
        }
        if t >= 70.0 || (prev_preset == Some(FanMode::Normal) && t >= 66.0) {
            return FanMode::Normal;
        }
        return FanMode::Silent;
    }

    match prev_preset {
        Some(FanMode::Performance) => {
            if t < 68.0 && load_pct < 55.0 {
                FanMode::Normal
            } else {
                FanMode::Performance
            }
        }
        Some(FanMode::Silent) => {
            if t >= 76.0 || load_pct >= 75.0 {
                FanMode::Performance
            } else if t >= 58.0 || load_pct >= 35.0 {
                FanMode::Normal
            } else {
                FanMode::Silent
            }
        }
        _ => {
            if t >= 75.0 || load_pct >= 75.0 {
                FanMode::Performance
            } else if t <= 50.0 && load_pct < 20.0 {
                FanMode::Silent
            } else {
                FanMode::Normal
            }
        }
    }
}

pub fn interpolate_speed(curve: &[CurvePoint], temp_c: Option<f64>) -> u8 {
    if curve.is_empty() {
        return 50;
    }
    let Some(temp) = temp_c else {
        return curve[curve.len() / 2].speed;
    };
    let first = curve[0];
    if temp <= f64::from(first.temp) {
        return first.speed;
    }
    let last = curve[curve.len() - 1];
    if temp >= f64::from(last.temp) {
        return last.speed;
    }
    for pair in curve.windows(2) {
        let p0 = pair[0];
        let p1 = pair[1];
        if f64::from(p0.temp) <= temp && temp <= f64::from(p1.temp) {
            if p1.temp == p0.temp {
                return p1.speed;
            }
            let ratio = (temp - f64::from(p0.temp)) / f64::from(p1.temp - p0.temp);
            let interp = f64::from(p0.speed) + ratio * (f64::from(p1.speed) - f64::from(p0.speed));
            return (interp.round() as i32).clamp(0, 100) as u8;
        }
    }
    last.speed
}

fn curve_for_mode(cfg: &FanConfig, effective: FanMode) -> &[CurvePoint; 5] {
    match effective {
        FanMode::Silent => &SILENT_CURVE,
        FanMode::Normal | FanMode::Auto => &NORMAL_CURVE,
        FanMode::Performance => &PERFORMANCE_CURVE,
        FanMode::Custom => &cfg.custom_curve,
    }
}

struct TierTarget {
    asus_policy: &'static str,
    profile_preferred: &'static [&'static str],
    pwm_enable: &'static str,
    label: &'static str,
}

fn speed_to_tier(speed_pct: u8, fan_enabled: bool, safety_override: bool) -> TierTarget {
    if !fan_enabled && !safety_override {
        return TierTarget {
            asus_policy: "2",
            profile_preferred: &["quiet", "low-power", "balanced"],
            pwm_enable: "2",
            label: "quiet",
        };
    }
    if safety_override || speed_pct >= 90 {
        return TierTarget {
            asus_policy: "1",
            profile_preferred: &["performance", "balanced"],
            pwm_enable: "0",
            label: "max (100%)",
        };
    }
    if speed_pct >= 66 {
        return TierTarget {
            asus_policy: "1",
            profile_preferred: &["performance", "balanced"],
            pwm_enable: "2",
            label: "performance",
        };
    }
    if speed_pct >= 36 {
        return TierTarget {
            asus_policy: "0",
            profile_preferred: &["balanced", "low-power", "quiet"],
            pwm_enable: "2",
            label: "balanced",
        };
    }
    TierTarget {
        asus_policy: "2",
        profile_preferred: &["quiet", "low-power", "balanced"],
        pwm_enable: "2",
        label: "quiet",
    }
}

fn pick_profile_choice<'a>(choices: &[String], preferred: &[&'a str]) -> Option<&'a str> {
    if choices.is_empty() {
        return preferred.first().copied();
    }
    preferred
        .iter()
        .copied()
        .find(|cand| choices.iter().any(|c| c == cand))
}

struct FanSample {
    temp_c: Option<f64>,
    ac_online: bool,
    load_pct: f64,
}

impl FanSample {
    fn collect(hw: &HardwareInfo) -> Self {
        Self {
            temp_c: hw.read_cpu_temp_c(),
            ac_online: apply::is_ac_online(hw).unwrap_or(true),
            load_pct: read_cpu_load_pct(),
        }
    }
}

struct FanDecision {
    effective: FanMode,
    target_speed: u8,
    safety_override: bool,
}

struct ApplyOutcome {
    backend: &'static str,
    applied_tier: Cow<'static, str>,
    needs_sudo_setup: bool,
    error: Option<String>,
}

fn compute_effective_target(
    cfg: &FanConfig,
    runtime: &FanRuntimeState,
    sample: &FanSample,
    policy: ApplyPolicy,
) -> FanDecision {
    let effective = match cfg.mode {
        FanMode::Auto => resolve_auto_preset(
            sample.temp_c,
            sample.ac_online,
            sample.load_pct,
            runtime.auto_preset,
        ),
        other => other,
    };
    let safety_override = sample.temp_c.is_some_and(|t| t >= SAFETY_TEMP_C);
    let mut target_speed = if !cfg.fan_enabled && !safety_override {
        0
    } else if safety_override {
        100
    } else {
        interpolate_speed(curve_for_mode(cfg, effective), sample.temp_c)
    };

    if policy == ApplyPolicy::BackgroundTick
        && let (Some(prev_speed), Some(prev_temp), Some(curr_temp)) = (
            runtime.last_target_speed,
            runtime.last_temp_c,
            sample.temp_c,
        )
        && target_speed < prev_speed
        && (prev_temp - curr_temp) < HYSTERESIS_C
        && runtime.last_mode == Some(cfg.mode)
        && runtime.last_fan_enabled == Some(cfg.fan_enabled)
    {
        target_speed = prev_speed;
    }

    FanDecision {
        effective,
        target_speed,
        safety_override,
    }
}

fn build_status(
    hw: &HardwareInfo,
    cfg: &FanConfig,
    sample: &FanSample,
    decision: &FanDecision,
    outcome: ApplyOutcome,
) -> FanStatus {
    let fan_rpm = hw
        .fan_hwmon
        .as_ref()
        .and_then(|d| sysfs::read_u64(&d.join("fan1_input")));
    let platform_profile =
        sysfs::find_platform_profile_path().and_then(|p| sysfs::read_trimmed(&p));
    FanStatus {
        turbo_enabled: read_turbo_enabled(hw),
        fan_enabled: cfg.fan_enabled,
        mode: cfg.mode,
        effective_preset: decision.effective,
        target_speed_pct: decision.target_speed,
        cpu_temp_c: sample.temp_c.map(|t| (t * 10.0).round() / 10.0),
        fan_rpm,
        ac_online: sample.ac_online,
        cpu_load_pct: sample.load_pct,
        platform_profile,
        backend: outcome.backend,
        applied_tier: outcome.applied_tier,
        safety_override: decision.safety_override,
        needs_sudo_setup: outcome.needs_sudo_setup,
        error: outcome.error,
        custom_curve: cfg.custom_curve,
        presets: PresetCurves {
            silent: &SILENT_CURVE,
            normal: &NORMAL_CURVE,
            performance: &PERFORMANCE_CURVE,
        },
        cpu_max_ghz: hw.cpu_max_khz.map(khz_to_ghz),
        cpu_base_ghz: hw
            .cpu_base_khz
            .or(hw.cpu_lowest_nonlinear_khz)
            .map(khz_to_ghz),
    }
}

pub fn read_fan_status(hw: &HardwareInfo, needs_sudo_setup: bool) -> FanStatus {
    let cfg = load_fan_config();
    let runtime = load_fan_runtime_state();
    let sample = FanSample::collect(hw);
    let decision = compute_effective_target(&cfg, &runtime, &sample, ApplyPolicy::ExplicitChange);
    let backend = detect_fan_backend(hw);
    let applied_tier = match backend {
        FanBackend::Nbfc(_) | FanBackend::HwmonPwm { .. } => {
            Cow::Owned(format!("{}%", decision.target_speed))
        }
        FanBackend::PlatformTier { .. } => {
            let t = speed_to_tier(
                decision.target_speed,
                cfg.fan_enabled,
                decision.safety_override,
            );
            Cow::Borrowed(t.label)
        }
    };
    build_status(
        hw,
        &cfg,
        &sample,
        &decision,
        ApplyOutcome {
            backend: backend.name(),
            applied_tier,
            needs_sudo_setup,
            error: None,
        },
    )
}

fn write_if_changed(path: &Path, value: &str) -> Result<(), String> {
    if sysfs::read_trimmed(path).as_deref() == Some(value) {
        return Ok(());
    }
    fs::write(path, value).map_err(|err| format!("{}: {err}", path.display()))
}

pub fn apply_fan_tick(hw: &HardwareInfo, policy: ApplyPolicy) -> FanStatus {
    let cfg = load_fan_config();
    let mut runtime = load_fan_runtime_state();
    let sample = FanSample::collect(hw);
    let decision = compute_effective_target(&cfg, &runtime, &sample, policy);

    let backend = detect_fan_backend(hw);
    let force_apply = policy == ApplyPolicy::ExplicitChange;
    let mut apply_error: Option<String> = None;

    let applied_tier: Cow<'static, str> = match &backend {
        FanBackend::Nbfc(nbfc_bin) => {
            let key = format!("nbfc:{}", decision.target_speed);
            if force_apply || runtime.last_applied.as_deref() != Some(key.as_str()) {
                let speed_arg = decision.target_speed.to_string();
                match Command::new(nbfc_bin)
                    .args(["set", "-s", &speed_arg])
                    .output()
                {
                    Ok(out) if out.status.success() => runtime.last_applied = Some(key),
                    Ok(out) => {
                        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        apply_error = Some(if msg.is_empty() {
                            format!("nbfc exited with {}", out.status)
                        } else {
                            msg
                        });
                    }
                    Err(err) => apply_error = Some(err.to_string()),
                }
            }
            Cow::Owned(format!("{}%", decision.target_speed))
        }
        FanBackend::HwmonPwm {
            pwm_path,
            enable_path,
        } => {
            let pwm_val = ((u16::from(decision.target_speed) * 255) + 50) / 100;
            let key = format!("pwm:{pwm_val}");
            if force_apply || runtime.last_applied.as_deref() != Some(key.as_str()) {
                let res = write_if_changed(enable_path, "1")
                    .and_then(|()| write_if_changed(pwm_path, &pwm_val.to_string()));
                match res {
                    Ok(()) => runtime.last_applied = Some(key),
                    Err(err) => apply_error = Some(err),
                }
            }
            Cow::Owned(format!("{}%", decision.target_speed))
        }
        FanBackend::PlatformTier {
            asus_policy,
            profile_path,
            pwm_enable,
            ..
        } => {
            let tier = speed_to_tier(
                decision.target_speed,
                cfg.fan_enabled,
                decision.safety_override,
            );
            let manage_platform_profile =
                asus_policy.is_some() || cfg.mode != FanMode::Auto || !cfg.fan_enabled;
            let key = format!(
                "tier:{}:{}:{manage_platform_profile}",
                tier.label, tier.pwm_enable
            );
            if force_apply || runtime.last_applied.as_deref() != Some(key.as_str()) {
                let mut err_out: Option<String> = None;
                if let Some(pol_path) = asus_policy {
                    if let Err(err) = write_if_changed(pol_path, tier.asus_policy) {
                        err_out = Some(err);
                    }
                } else if manage_platform_profile
                    && let Some(prof_path) = profile_path
                    && let Some(choice) =
                        pick_profile_choice(&hw.platform_profile_choices, tier.profile_preferred)
                    && let Err(err) = write_if_changed(prof_path, choice)
                {
                    err_out = Some(err);
                }

                if err_out.is_none()
                    && let Some(pwm_en_path) = pwm_enable
                    && let Err(err) = write_if_changed(pwm_en_path, tier.pwm_enable)
                {
                    err_out = Some(err);
                }

                if let Some(err) = err_out {
                    apply_error = Some(err);
                } else {
                    runtime.last_applied = Some(key);
                }
            }
            Cow::Borrowed(tier.label)
        }
    };

    if cfg.mode == FanMode::Auto {
        runtime.auto_preset = Some(decision.effective);
    }
    runtime.last_target_speed = Some(decision.target_speed);
    runtime.last_temp_c = sample.temp_c;
    runtime.last_mode = Some(cfg.mode);
    runtime.last_fan_enabled = Some(cfg.fan_enabled);
    runtime.updated_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs());
    save_fan_runtime_state(&runtime);

    build_status(
        hw,
        &cfg,
        &sample,
        &decision,
        ApplyOutcome {
            backend: backend.name(),
            applied_tier,
            needs_sudo_setup: false,
            error: apply_error,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolate_speed_clamps_and_interpolates_linearly() {
        assert_eq!(interpolate_speed(&NORMAL_CURVE, Some(30.0)), 0);
        assert_eq!(interpolate_speed(&NORMAL_CURVE, Some(45.0)), 0);
        assert_eq!(interpolate_speed(&NORMAL_CURVE, Some(50.0)), 18);
        assert_eq!(interpolate_speed(&NORMAL_CURVE, Some(65.0)), 55);
        assert_eq!(interpolate_speed(&NORMAL_CURVE, Some(95.0)), 100);
        assert_eq!(interpolate_speed(&NORMAL_CURVE, None), 55);
    }

    #[test]
    fn resolve_auto_preset_applies_ac_and_battery_hysteresis() {
        assert_eq!(
            resolve_auto_preset(Some(60.0), false, 20.0, None),
            FanMode::Silent
        );
        assert_eq!(
            resolve_auto_preset(Some(67.0), false, 20.0, Some(FanMode::Normal)),
            FanMode::Normal
        );
        assert_eq!(
            resolve_auto_preset(Some(80.0), false, 20.0, None),
            FanMode::Performance
        );

        assert_eq!(
            resolve_auto_preset(Some(70.0), true, 40.0, Some(FanMode::Performance)),
            FanMode::Performance
        );
        assert_eq!(
            resolve_auto_preset(Some(65.0), true, 40.0, Some(FanMode::Performance)),
            FanMode::Normal
        );
        assert_eq!(
            resolve_auto_preset(Some(48.0), true, 10.0, None),
            FanMode::Silent
        );
    }

    #[test]
    fn update_curve_point_enforces_monotonic_bounds() {
        let mut cfg = FanConfig::default();
        let pt = update_curve_point(&mut cfg, 1, 90, 60).unwrap();
        assert_eq!(pt.temp, 63);
        assert_eq!(pt.speed, 60);
        assert_eq!(cfg.mode, FanMode::Custom);

        let pt0 = update_curve_point(&mut cfg, 0, 10, 150).unwrap();
        assert_eq!(pt0.temp, MIN_CURVE_TEMP);
        assert_eq!(pt0.speed, 100);

        assert!(update_curve_point(&mut cfg, 5, 50, 50).is_err());
    }

    #[test]
    fn safety_override_forces_max_tier_even_when_fan_disabled() {
        let off = speed_to_tier(70, false, false);
        assert_eq!(off.pwm_enable, "2");
        assert_eq!(off.label, "quiet");

        let emergency = speed_to_tier(0, false, true);
        assert_eq!(emergency.pwm_enable, "0");
        assert_eq!(emergency.label, "max (100%)");
    }

    #[test]
    fn fan_config_roundtrips_through_toml() {
        let cfg = FanConfig {
            fan_enabled: false,
            mode: FanMode::Custom,
            custom_curve: SILENT_CURVE,
        };
        let encoded = toml::to_string_pretty(&cfg).unwrap();
        let decoded: FanConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, cfg);
    }
}
