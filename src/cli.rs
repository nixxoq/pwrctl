use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::config::DEFAULT_CONFIG_PATH;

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
    /// Generate iGPU-first environment.d & compositor config for Wayland WMs.
    WmSetup {
        /// Write ~/.config/environment.d/90-pwrctl-igpu.conf and umbriel drop-in.
        #[arg(long)]
        apply: bool,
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
}
