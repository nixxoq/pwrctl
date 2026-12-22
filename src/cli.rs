use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

use crate::config::DEFAULT_CONFIG_PATH;
use crate::fan::FanMode;

#[derive(Debug, Parser)]
#[command(
    name = "pwrctl",
    version,
    about = "Universal Linux laptop power profile manager"
)]
pub struct Cli {
    /// Path to system profiles TOML configuration file.
    #[arg(long, global = true, default_value = DEFAULT_CONFIG_PATH)]
    pub config: PathBuf,

    #[command(subcommand)]
    pub command: CommandKind,
}

#[derive(Debug, Subcommand)]
pub enum CommandKind {
    /// Apply a named power profile.
    Apply {
        /// Profile name (e.g. ultra-eco, eco-work, ac-performance).
        profile: String,
        /// Show planned changes without writing sysfs or invoking ryzenadj.
        #[arg(long)]
        dry_run: bool,
        /// Kill non-protected processes holding dGPU and force dGPU sleep.
        #[arg(long)]
        force: bool,
    },
    /// Automatically select and apply profile from triggers / AC state.
    Auto {
        /// Show planned changes without writing sysfs or invoking ryzenadj.
        #[arg(long)]
        dry_run: bool,
        /// Force re-apply and dGPU sleep even if already active or manual.
        #[arg(long)]
        force: bool,
    },
    /// Show live hardware power, thermal, CPU, and GPU telemetry.
    Status {
        /// Output telemetry as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Continuously refresh live telemetry in the terminal.
    Watch {
        /// Refresh interval in seconds.
        #[arg(long, default_value_t = 2)]
        interval: u64,
    },
    /// Diagnose power-saving blockers and conflicting daemons.
    Doctor,
    /// List available profiles and key limits.
    List {
        /// Output profiles and triggers as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show auto-detected laptop hardware (CPU, GPUs, sensors, power supplies).
    HwInfo {
        /// Output detected hardware as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Generate iGPU-first environment.d & compositor config for Wayland WMs (Hybrid dual-GPU only).
    WmSetup {
        /// Write ~/.config/environment.d/90-pwrctl-igpu.conf and umbriel drop-in.
        #[arg(long)]
        apply: bool,
        /// Remove pwrctl-managed iGPU pinning files (safe cleanup for single-GPU / MUX switches).
        #[arg(long)]
        clean: bool,
    },
    /// Generate a hardware-customized profiles.toml template (defaults to ~/.config/pwrctl/profiles.toml).
    InitConfig {
        /// Write to /etc/pwrctl/profiles.toml instead of user config directory.
        #[arg(long)]
        system: bool,
        /// Explicit target file path.
        #[arg(long)]
        output: Option<PathBuf>,
        /// Overwrite existing file.
        #[arg(long)]
        force: bool,
        /// Skip interactive prompts and automatically use detected min/max display refresh rates.
        #[arg(long, short = 'y', alias = "yes")]
        auto_refresh: bool,
    },
    /// Toggle or query CPU Turbo Boost (intel_pstate/no_turbo or cpufreq/boost).
    Turbo {
        /// Action to perform (defaults to toggle).
        #[arg(value_enum, default_value_t = TurboAction::Toggle)]
        action: TurboAction,
        /// Output turbo status as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Control CPU fan curves, presets, and safety limits.
    Fan {
        #[command(subcommand)]
        command: FanCommand,
    },
    /// Toggle compositor visual effects and animations (Umbriel, Niri, Hyprland, Sway/SwayFX, MangoWC, KDE, GNOME, wlroots).
    Effects {
        /// Action: on (restore effects), off (disable animations/blur/shadows), or toggle.
        #[arg(value_enum, default_value_t = EffectsAction::Toggle)]
        action: EffectsAction,
        /// Compositor override (auto, umbriel, niri, hyprland, sway, swayfx, mangowc, river, wayfire, labwc, dwl, wlroots, kde, gnome, cosmic).
        #[arg(long, default_value = "auto")]
        compositor: String,
        /// Show planned changes without applying them.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
pub enum EffectsAction {
    On,
    Off,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
pub enum TurboAction {
    On,
    Off,
    Toggle,
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
pub enum FanToggle {
    On,
    Off,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
pub enum FanModeArg {
    Auto,
    Silent,
    Normal,
    Performance,
    Custom,
}

impl From<FanModeArg> for FanMode {
    fn from(arg: FanModeArg) -> Self {
        match arg {
            FanModeArg::Auto => FanMode::Auto,
            FanModeArg::Silent => FanMode::Silent,
            FanModeArg::Normal => FanMode::Normal,
            FanModeArg::Performance => FanMode::Performance,
            FanModeArg::Custom => FanMode::Custom,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum FanCommand {
    /// Show current fan curve state without writing hardware controls.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Apply fan curve for current temperature and load.
    Tick {
        /// Force hardware write even if target tier did not change.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// Select fan mode preset (auto, silent, normal, performance, custom).
    Mode {
        #[arg(value_enum)]
        mode: FanModeArg,
        #[arg(long)]
        json: bool,
    },
    /// Enable, disable, or toggle fan cooling (with 88 C safety override).
    Set {
        #[arg(value_enum, default_value_t = FanToggle::Toggle)]
        state: FanToggle,
        #[arg(long)]
        json: bool,
    },
    /// Update a point (0..4) in the custom temperature-to-speed curve.
    CurvePoint {
        /// Point index (0..4).
        index: usize,
        /// Temperature in Celsius (25..95).
        temp: u8,
        /// Target fan speed percentage (0..100).
        speed: u8,
        #[arg(long)]
        json: bool,
    },
    /// Reset the custom fan curve to defaults.
    CurveReset {
        #[arg(long)]
        json: bool,
    },
}
