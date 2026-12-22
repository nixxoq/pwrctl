mod apply;
mod cli;
mod config;
mod doctor;
mod error;
mod fan;
mod hardware;
mod prompt;
mod sysfs;
mod telemetry;
mod wm;
mod workload;

use std::fmt::Write as _;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, process};

use clap::Parser;
use serde::Serialize;

use crate::apply::{ApplyContext, ApplySource, AutoDecision, ForceMode, NotifyMode};
use crate::cli::{Cli, CommandKind, EffectsAction, FanCommand, FanToggle, TurboAction};
use crate::config::{DEFAULT_CONFIG_PATH, RefreshRateSelection, TriggerPower};
use crate::doctor::CheckLevel;
use crate::error::PwrctlError;
use crate::fan::{ApplyPolicy, DEFAULT_CUSTOM_CURVE, FanMode};
use crate::hardware::HardwareInfo;
use crate::prompt::SelectOption;
use crate::sysfs::{ApplyMode, KnobOutcome, KnobReport};

const INSTALLED_BIN_PATH: &str = "/usr/local/bin/pwrctl";

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        process::exit(1);
    }
}

fn run() -> Result<(), PwrctlError> {
    let args = Cli::parse();
    let detected_hw = HardwareInfo::detect();
    let gpu_cfg = config::load_gpu_config(&args.config);
    let effective_topology = config::resolve_effective_topology(&detected_hw, &gpu_cfg);
    let hw = detected_hw.with_gpu_topology(effective_topology);

    match &args.command {
        CommandKind::Apply {
            profile,
            dry_run,
            force,
        } => {
            let mode = if *dry_run {
                ApplyMode::DryRun
            } else {
                ApplyMode::Live
            };
            if mode == ApplyMode::Live && !is_effective_root() {
                return reexec_with_sudo();
            }
            let force_mode = if *force {
                ForceMode::Force
            } else {
                ForceMode::Off
            };
            let catalog = config::load_profile_catalog(&args.config, &hw)?;
            let (resolved_name, target) = catalog.resolve_profile(profile)?;
            let ctx = ApplyContext {
                source: ApplySource::Manual,
                mode,
                force_mode,
                notify_mode: if catalog.config.notifications.enabled {
                    NotifyMode::Send
                } else {
                    NotifyMode::Off
                },
                active_workload: None,
                last_workload_epoch: None,
            };
            let reports = apply::apply_profile(&resolved_name, target, &hw, &ctx)?;
            print_apply_reports(&resolved_name, ApplySource::Manual, mode, &reports);
        }
        CommandKind::Auto { dry_run, force } => {
            let mode = if *dry_run {
                ApplyMode::DryRun
            } else {
                ApplyMode::Live
            };
            if mode == ApplyMode::Live && !is_effective_root() {
                return reexec_with_sudo();
            }
            let force_mode = if *force {
                ForceMode::Force
            } else {
                ForceMode::Off
            };
            let catalog = config::load_profile_catalog(&args.config, &hw)?;
            let ctx = apply::read_trigger_context(&hw)?;
            let prev_state = apply::read_runtime_state();
            let detected_wl =
                workload::detect_active_workload(&catalog.config.workload_detection, &hw);
            let now_epoch = apply::now_epoch_secs();
            match apply::evaluate_auto(
                &catalog.config,
                &ctx,
                prev_state.as_ref(),
                detected_wl.as_ref(),
                now_epoch,
                force_mode,
            ) {
                AutoDecision::KeepManual { profile } => {
                    let sync_reports = wm::sync_wayland_gpu_env(hw.gpu_topology, mode);
                    if !sync_reports.is_empty() {
                        print_apply_reports(&profile, ApplySource::Auto, mode, &sync_reports);
                    }
                    println!("Keeping manual profile '{profile}' (no overriding trigger matched)");
                }
                AutoDecision::AlreadyActive { profile } => {
                    let sync_reports = wm::sync_wayland_gpu_env(hw.gpu_topology, mode);
                    if !sync_reports.is_empty() {
                        print_apply_reports(&profile, ApplySource::Auto, mode, &sync_reports);
                    }
                    println!("Profile '{profile}' is already active (no changes needed)");
                }
                AutoDecision::Apply {
                    profile,
                    trigger_name,
                    force: eff_force,
                    active_workload,
                    last_workload_epoch,
                } => {
                    let (resolved_name, target) = catalog.resolve_profile(&profile)?;
                    let apply_ctx = ApplyContext {
                        source: ApplySource::Auto,
                        mode,
                        force_mode: eff_force,
                        notify_mode: if catalog.config.notifications.enabled {
                            NotifyMode::Send
                        } else {
                            NotifyMode::Off
                        },
                        active_workload,
                        last_workload_epoch,
                    };
                    let reports = apply::apply_profile(&resolved_name, target, &hw, &apply_ctx)?;
                    println!("Matched trigger: {trigger_name}");
                    print_apply_reports(&resolved_name, ApplySource::Auto, mode, &reports);
                }
            }
        }
        CommandKind::Status { json } => {
            let snap = telemetry::collect_snapshot(&hw);
            if *json {
                println!("{}", telemetry::format_snapshot_json(&snap));
            } else {
                print!("{}", telemetry::format_snapshot(&snap));
            }
        }
        CommandKind::Watch { interval } => {
            telemetry::run_watch(*interval, &hw);
        }
        CommandKind::Doctor => {
            let checks = doctor::run_diagnostics(&args.config, &hw);
            let mut warn_count = 0usize;
            for check in &checks {
                let tag = match check.level {
                    CheckLevel::Pass => "PASS",
                    CheckLevel::Warn => {
                        warn_count += 1;
                        "WARN"
                    }
                };
                println!("[{tag}] {}: {}", check.name, check.message);
            }
            if warn_count > 0 {
                println!("\n{warn_count} warning(s) found.");
            } else {
                println!("\nAll checks passed.");
            }
        }
        CommandKind::List { json } => {
            let catalog = config::load_profile_catalog(&args.config, &hw)?;
            if *json {
                println!("{}", format_list_json(&catalog));
                return Ok(());
            }
            let cfg = &catalog.config;
            println!(
                "Machine: {} | Auto profiles: AC -> '{}', Battery -> '{}'\n",
                hw.machine_name, cfg.auto.ac_profile, cfg.auto.bat_profile
            );
            for group in &catalog.groups {
                println!("[{}] ({})", group.label, group.path);
                if let Some(err) = &group.error {
                    println!("  [ERR] {err}");
                    continue;
                }
                for entry in &group.profiles {
                    let profile = &entry.profile;
                    let desc = profile.description.as_deref().unwrap_or("-");
                    let plat = profile.platform_profile.as_deref().unwrap_or("-");
                    let epp = profile
                        .cpu
                        .as_ref()
                        .and_then(|c| c.epp.as_deref())
                        .unwrap_or("-");
                    let max_ghz = profile
                        .cpu
                        .as_ref()
                        .and_then(|c| c.max_freq_khz)
                        .map_or_else(|| "-".to_string(), |k| format!("{:.2}GHz", k as f64 / 1e6));
                    let tdp = profile
                        .ryzenadj
                        .as_ref()
                        .and_then(|r| r.stapm_limit_mw)
                        .or_else(|| profile.intel_rapl.as_ref().and_then(|r| r.pl1_mw))
                        .map_or_else(|| "-".to_string(), |m| format!("{}W", m / 1000));
                    println!(
                        "  {:<18} | platform={plat:<11} epp={epp:<19} max={max_ghz:<8} tdp={tdp:<4}",
                        entry.target
                    );
                    println!("    {desc}");
                }
            }
            if !cfg.triggers.is_empty() {
                println!("\nTriggers (evaluated top-to-bottom):");
                for rule in &cfg.triggers {
                    let power = match rule.power {
                        TriggerPower::Any => "any",
                        TriggerPower::Ac => "ac",
                        TriggerPower::Battery => "battery",
                    };
                    let mut conds = String::from("power=");
                    conds.push_str(power);
                    if let Some(b) = rule.battery_below {
                        let _ = write!(conds, ", bat<={b}%");
                    }
                    if let Some(a) = rule.battery_above {
                        let _ = write!(conds, ", bat>={a}%");
                    }
                    if let Some(t) = rule.temp_above_c {
                        let _ = write!(conds, ", temp>={t}C");
                    }
                    let force_str = if rule.force.unwrap_or(false) {
                        " [force]"
                    } else {
                        ""
                    };
                    let ovr_str = if rule.override_manual.unwrap_or(false) {
                        " [override_manual]"
                    } else {
                        ""
                    };
                    println!(
                        "  {:<18} -> {:<15} ({conds}){force_str}{ovr_str}",
                        rule.name, rule.profile,
                    );
                }
            }
        }
        CommandKind::HwInfo { json } => {
            if *json {
                println!("{}", format_hw_info_json(&hw));
            } else {
                print!("{}", format_hw_info_human(&hw));
            }
        }
        CommandKind::WmSetup { apply, clean } => {
            wm::run_wm_setup(*apply, *clean, &hw)?;
        }
        CommandKind::InitConfig {
            system,
            output,
            force,
            auto_refresh,
        } => {
            let target = if let Some(out) = output {
                out.clone()
            } else if *system {
                PathBuf::from(DEFAULT_CONFIG_PATH)
            } else if let Some(user_dir) = config::resolve_user_config_dir() {
                let dropin_dir = user_dir.join("profiles.d");
                fs::create_dir_all(&dropin_dir).map_err(|source| PwrctlError::Io {
                    path: dropin_dir,
                    source,
                })?;
                user_dir.join("profiles.toml")
            } else {
                PathBuf::from(DEFAULT_CONFIG_PATH)
            };

            if target.exists() && !force {
                return Err(PwrctlError::Validation(format!(
                    "{} already exists (pass --force to overwrite)",
                    target.display()
                )));
            }

            let selection =
                if !*auto_refresh && io::stdin().is_terminal() && io::stdout().is_terminal() {
                    Some(prompt_refresh_rates(&hw)?)
                } else {
                    None
                };
            let toml_content = config::generate_config_toml(&hw, selection);

            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|source| PwrctlError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            fs::write(&target, toml_content).map_err(|source| PwrctlError::Io {
                path: target.clone(),
                source,
            })?;
            println!(
                "Wrote hardware-customized configuration to {}",
                target.display()
            );
        }
        CommandKind::Turbo { action, json } => {
            handle_turbo(*action, *json, &hw)?;
        }
        CommandKind::Fan { command } => {
            handle_fan(command, &hw)?;
        }
        CommandKind::Effects {
            action,
            compositor,
            dry_run,
        } => {
            let mode = if *dry_run {
                ApplyMode::DryRun
            } else {
                ApplyMode::Live
            };
            if mode == ApplyMode::Live && !is_effective_root() && can_sudo_pwrctl() {
                return reexec_with_sudo();
            }
            let current = apply::read_runtime_state()
                .and_then(|s| s.visual_effects)
                .unwrap_or(true);
            let target_enabled = match action {
                EffectsAction::On => true,
                EffectsAction::Off => false,
                EffectsAction::Toggle => !current,
            };
            let report = apply::set_visual_effects(target_enabled, compositor, &hw, mode)?;
            print_apply_reports(
                if target_enabled {
                    "effects:on"
                } else {
                    "effects:off"
                },
                ApplySource::Manual,
                mode,
                &[report],
            );
        }
    }

    Ok(())
}

fn handle_turbo(action: TurboAction, as_json: bool, hw: &HardwareInfo) -> Result<(), PwrctlError> {
    if action != TurboAction::Status {
        if !is_effective_root() {
            return reexec_with_sudo();
        }
        let target = match action {
            TurboAction::On => true,
            TurboAction::Off => false,
            TurboAction::Toggle => !fan::read_turbo_enabled(hw).unwrap_or(false),
            TurboAction::Status => unreachable!(),
        };
        fan::set_turbo_enabled(hw, target)?;
    }

    let status = fan::turbo_status(hw);
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&status).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        let state = match status.turbo_enabled {
            Some(true) => "ON",
            Some(false) => "OFF",
            None => "N/A",
        };
        println!("Turbo Boost: {state}");
    }
    Ok(())
}

fn print_fan_status(status: &fan::FanStatus, as_json: bool) {
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(status).unwrap_or_else(|_| "{}".to_string())
        );
        return;
    }
    let tb = match status.turbo_enabled {
        Some(true) => "ON",
        Some(false) => "OFF",
        None => "N/A",
    };
    let fn_state = if status.fan_enabled { "ON" } else { "OFF" };
    let temp = status
        .cpu_temp_c
        .map_or_else(|| "N/A".to_string(), |t| format!("{t:.1} C"));
    let rpm = status
        .fan_rpm
        .map_or_else(|| "N/A".to_string(), |r| format!("{r} RPM"));
    println!(
        "Turbo: {tb} | Fan: {fn_state} | Mode: {} ({}) | Temp: {temp} | {rpm} | Target: {}% [{} · {}]",
        status.mode,
        status.effective_preset,
        status.target_speed_pct,
        status.backend,
        status.applied_tier,
    );
}

fn run_sudo_fan_tick(force: bool, as_json: bool) -> bool {
    if !Path::new(INSTALLED_BIN_PATH).exists() {
        return false;
    }
    let mut cmd = Command::new("sudo");
    cmd.args(["-n", INSTALLED_BIN_PATH, "fan", "tick"]);
    if force {
        cmd.arg("--force");
    }
    if as_json {
        cmd.arg("--json");
    }
    cmd.status().is_ok_and(|s| s.success())
}

fn handle_fan(command: &FanCommand, hw: &HardwareInfo) -> Result<(), PwrctlError> {
    match command {
        FanCommand::Status { json } => {
            let needs_sudo = !is_effective_root() && !can_sudo_pwrctl();
            let status = fan::read_fan_status(hw, needs_sudo);
            print_fan_status(&status, *json);
        }
        FanCommand::Tick { force, json } => {
            if !is_effective_root() {
                if run_sudo_fan_tick(*force, *json) {
                    return Ok(());
                }
                let status = fan::read_fan_status(hw, true);
                print_fan_status(&status, *json);
                return Ok(());
            }
            let policy = if *force {
                ApplyPolicy::ExplicitChange
            } else {
                ApplyPolicy::BackgroundTick
            };
            let status = fan::apply_fan_tick(hw, policy);
            print_fan_status(&status, *json);
        }
        FanCommand::Mode { mode, json } => {
            let mut cfg = fan::load_fan_config();
            cfg.mode = FanMode::from(*mode);
            fan::save_fan_config(&cfg)?;
            apply_fan_after_config_save(hw, *json)?;
        }
        FanCommand::Set { state, json } => {
            let mut cfg = fan::load_fan_config();
            cfg.fan_enabled = match state {
                FanToggle::On => true,
                FanToggle::Off => false,
                FanToggle::Toggle => !cfg.fan_enabled,
            };
            fan::save_fan_config(&cfg)?;
            apply_fan_after_config_save(hw, *json)?;
        }
        FanCommand::CurvePoint {
            index,
            temp,
            speed,
            json,
        } => {
            let mut cfg = fan::load_fan_config();
            fan::update_curve_point(&mut cfg, *index, *temp, *speed)?;
            fan::save_fan_config(&cfg)?;
            apply_fan_after_config_save(hw, *json)?;
        }
        FanCommand::CurveReset { json } => {
            let mut cfg = fan::load_fan_config();
            cfg.custom_curve = DEFAULT_CUSTOM_CURVE;
            fan::save_fan_config(&cfg)?;
            apply_fan_after_config_save(hw, *json)?;
        }
    }
    Ok(())
}

fn apply_fan_after_config_save(hw: &HardwareInfo, as_json: bool) -> Result<(), PwrctlError> {
    if is_effective_root() {
        let status = fan::apply_fan_tick(hw, ApplyPolicy::ExplicitChange);
        print_fan_status(&status, as_json);
        return Ok(());
    }
    if run_sudo_fan_tick(true, as_json) {
        return Ok(());
    }
    Err(PwrctlError::PrivilegeRequired(
        "passwordless sudo failed; run 'sudo ./install.sh' or 'sudo pwrctl fan ...'".to_string(),
    ))
}

fn can_sudo_pwrctl() -> bool {
    Command::new("sudo")
        .args(["-n", "-l", INSTALLED_BIN_PATH])
        .stdout(process::Stdio::null())
        .stderr(process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn format_hw_info_human(hw: &HardwareInfo) -> String {
    let mut out = String::with_capacity(512);
    let _ = writeln!(out, "Machine   : {}", hw.machine_name);
    let _ = writeln!(
        out,
        "CPU       : {} ({})",
        hw.cpu_model,
        hw.cpu_vendor.as_str()
    );
    if let (Some(min_k), Some(max_k)) = (hw.cpu_min_khz, hw.cpu_max_khz) {
        let _ = writeln!(
            out,
            "CPU Freq  : {:.0}..{:.0} MHz",
            min_k as f64 / 1000.0,
            max_k as f64 / 1000.0
        );
    }
    let _ = writeln!(out, "GPU Mode  : {}", hw.gpu_topology.display_label());
    if let Some(igpu) = &hw.igpu {
        let _ = writeln!(
            out,
            "iGPU      : {} ({}, pci={}, drm={})",
            igpu.display_name,
            igpu.vk_device_id(),
            igpu.pci_addr,
            igpu.drm_card.as_deref().unwrap_or("-")
        );
    } else if hw.gpu_topology == crate::hardware::GpuTopology::DiscreteOnly {
        out.push_str("iGPU      : None (discrete-only)\n");
    }
    if let Some(dgpu) = &hw.dgpu {
        let role_tag = if hw.is_hybrid() {
            ""
        } else {
            "primary, single-GPU, "
        };
        let _ = writeln!(
            out,
            "dGPU      : {} ({role_tag}{}, pci={}, audio={}, bridge={})",
            dgpu.gpu.display_name,
            dgpu.gpu.vk_device_id(),
            dgpu.gpu.pci_addr,
            dgpu.audio_pci_addr.as_deref().unwrap_or("-"),
            dgpu.parent_bridge_addr.as_deref().unwrap_or("-")
        );
    } else if hw.igpu.is_some() {
        out.push_str("dGPU      : None (UMA/iGPU-only)\n");
    } else {
        out.push_str("dGPU      : None\n");
    }
    let backlight_name = hw
        .backlight_dir
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("N/A");
    let _ = write!(
        out,
        "Display   : {} (backlight={backlight_name}",
        hw.internal_output.as_deref().unwrap_or("N/A"),
    );
    if !hw.internal_refresh_rates.is_empty() {
        out.push_str(", rates=");
        for (idx, hz) in hw.internal_refresh_rates.iter().enumerate() {
            if idx > 0 {
                out.push('/');
            }
            let _ = write!(out, "{hz}");
        }
        out.push_str(" Hz");
    }
    out.push_str(")\n");
    let _ = writeln!(
        out,
        "Supplies  : AC={}, BAT={}",
        hw.ac_supply_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("N/A"),
        hw.battery_supply_path
            .as_ref()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("N/A")
    );
    out.push_str("Wi-Fi     : ");
    if hw.wifi_devices.is_empty() {
        out.push_str("None");
    } else {
        for (idx, (a, d)) in hw.wifi_devices.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{d}@{a}");
        }
    }
    out.push('\n');
    out
}

#[derive(Serialize)]
struct HwInfoJson<'a> {
    machine_name: &'a str,
    cpu_vendor: &'a str,
    cpu_model: &'a str,
    gpu_topology: &'a str,
    is_hybrid: bool,
    igpu: Option<String>,
    dgpu: Option<String>,
    internal_output: &'a str,
    internal_refresh_rates: &'a [u32],
}

fn format_hw_info_json(hw: &HardwareInfo) -> String {
    let payload = HwInfoJson {
        machine_name: &hw.machine_name,
        cpu_vendor: hw.cpu_vendor.as_str(),
        cpu_model: &hw.cpu_model,
        gpu_topology: hw.gpu_topology.as_str(),
        is_hybrid: hw.is_hybrid(),
        igpu: hw
            .igpu
            .as_ref()
            .map(|g| format!("{} ({})", g.display_name, g.pci_addr)),
        dgpu: hw
            .dgpu
            .as_ref()
            .map(|d| format!("{} ({})", d.gpu.display_name, d.gpu.pci_addr)),
        internal_output: hw.internal_output.as_deref().unwrap_or("eDP-1"),
        internal_refresh_rates: &hw.internal_refresh_rates,
    };
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
}

fn prompt_refresh_rates(hw: &HardwareInfo) -> Result<RefreshRateSelection, PwrctlError> {
    let output_label = hw.internal_output.as_deref().unwrap_or("eDP-1");
    if hw.internal_refresh_rates.is_empty() {
        println!(
            "Display: {output_label} (refresh rates not detected — choose from presets or keep default)"
        );
    } else {
        let joined: Vec<String> = hw
            .internal_refresh_rates
            .iter()
            .map(|r| format!("{r} Hz"))
            .collect();
        println!("Display: {output_label} (detected: {})", joined.join(", "));
    }

    let mut options: Vec<SelectOption<Option<u32>>> = Vec::new();
    let multi_detected = hw.internal_refresh_rates.len() >= 2;
    if hw.internal_refresh_rates.is_empty() {
        for hz in [60u32, 90, 120, 144, 165, 240] {
            options.push(SelectOption {
                label: format!("{hz} Hz"),
                value: Some(hz),
            });
        }
    } else {
        let min_hz = hw.min_refresh_hz();
        let max_hz = hw.max_refresh_hz();
        for &hz in &hw.internal_refresh_rates {
            let tag = if multi_detected && Some(hz) == min_hz {
                " (min)"
            } else if multi_detected && Some(hz) == max_hz {
                " (max)"
            } else {
                ""
            };
            options.push(SelectOption {
                label: format!("{hz} Hz{tag}"),
                value: Some(hz),
            });
        }
    }
    let keep_idx = options.len();
    options.push(SelectOption {
        label: "Do not change (keep compositor default)".to_string(),
        value: None,
    });

    let (bat_default_idx, ac_default_idx) = if multi_detected {
        (0, keep_idx - 1)
    } else {
        (keep_idx, keep_idx)
    };

    let ultra_eco_hz = prompt::select_one(
        "Refresh rate for 'ultra-eco' (max battery)",
        &options,
        bat_default_idx,
    )?;
    let eco_work_hz = prompt::select_one(
        "Refresh rate for 'eco-work' (balanced battery)",
        &options,
        bat_default_idx,
    )?;
    let ac_performance_hz = prompt::select_one(
        "Refresh rate for 'ac-performance' (plugged in)",
        &options,
        ac_default_idx,
    )?;

    Ok(RefreshRateSelection {
        ultra_eco_hz,
        eco_work_hz,
        ac_performance_hz,
    })
}

#[derive(Serialize)]
struct ListEntryJson<'a> {
    name: &'a str,
    target: &'a str,
    description: &'a str,
}

#[derive(Serialize)]
struct ListGroupJson<'a> {
    id: &'a str,
    label: &'a str,
    path: &'a str,
    is_primary: bool,
    error: Option<&'a str>,
    profiles: Vec<ListEntryJson<'a>>,
}

#[derive(Serialize)]
struct ListJson<'a> {
    ac_profile: &'a str,
    bat_profile: &'a str,
    groups: Vec<ListGroupJson<'a>>,
}

fn format_list_json(catalog: &config::ProfileCatalog) -> String {
    let payload = ListJson {
        ac_profile: &catalog.config.auto.ac_profile,
        bat_profile: &catalog.config.auto.bat_profile,
        groups: catalog
            .groups
            .iter()
            .map(|group| ListGroupJson {
                id: &group.id,
                label: &group.label,
                path: &group.path,
                is_primary: group.is_primary,
                error: group.error.as_deref(),
                profiles: group
                    .profiles
                    .iter()
                    .map(|entry| ListEntryJson {
                        name: &entry.name,
                        target: &entry.target,
                        description: entry.profile.description.as_deref().unwrap_or(""),
                    })
                    .collect(),
            })
            .collect(),
    };
    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string())
}

fn is_effective_root() -> bool {
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return false;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let mut parts = rest.split_whitespace();
            let _real = parts.next();
            if let Some(effective) = parts.next() {
                return effective == "0";
            }
        }
    }
    false
}

fn reexec_with_sudo() -> Result<(), PwrctlError> {
    if !Path::new(INSTALLED_BIN_PATH).exists() {
        return Err(PwrctlError::PrivilegeRequired(
            "run with sudo (installed binary not found at /usr/local/bin/pwrctl)".to_string(),
        ));
    }
    let status = Command::new("sudo")
        .arg("-n")
        .arg(INSTALLED_BIN_PATH)
        .args(env::args_os().skip(1))
        .status()
        .map_err(|err| PwrctlError::CommandFailed {
            program: "sudo".to_string(),
            detail: err.to_string(),
        })?;
    if !status.success() {
        return Err(PwrctlError::PrivilegeRequired(
            "passwordless sudo failed; run with 'sudo pwrctl ...'".to_string(),
        ));
    }
    Ok(())
}

fn print_apply_reports(
    profile: &str,
    source: ApplySource,
    mode: ApplyMode,
    reports: &[KnobReport],
) {
    let header = match mode {
        ApplyMode::DryRun => format!(
            "[dry-run] Would apply profile '{profile}' ({})",
            source.as_str()
        ),
        ApplyMode::Live => format!("Applied profile '{profile}' ({})", source.as_str()),
    };
    println!("{header}");
    for r in reports {
        let tag = match r.outcome {
            KnobOutcome::Applied => "OK",
            KnobOutcome::DryRun => "DRY",
            KnobOutcome::Skipped => "SKIP",
            KnobOutcome::Warning => "WARN",
        };
        match &r.detail {
            Some(d) => println!("  [{tag:<4}] {} = {} ({d})", r.target, r.value),
            None => println!("  [{tag:<4}] {} = {}", r.target, r.value),
        }
    }
}
