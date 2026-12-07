mod apply;
mod cli;
mod config;
mod doctor;
mod error;
mod hardware;
mod prompt;
mod sysfs;
mod telemetry;
mod wm;
mod workload;

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, process};

use clap::Parser;

use crate::apply::{ApplyContext, ApplySource, AutoDecision, ForceMode, NotifyMode};
use crate::cli::{Cli, CommandKind};
use crate::config::{DEFAULT_CONFIG_PATH, RefreshRateSelection, TriggerPower};
use crate::doctor::CheckLevel;
use crate::error::PwrctlError;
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
    let hw = HardwareInfo::detect();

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
                    println!("Keeping manual profile '{profile}' (no overriding trigger matched)");
                }
                AutoDecision::AlreadyActive { profile } => {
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
                    let mut conds = vec![format!("power={power}")];
                    if let Some(b) = rule.battery_below {
                        conds.push(format!("bat<={b}%"));
                    }
                    if let Some(a) = rule.battery_above {
                        conds.push(format!("bat>={a}%"));
                    }
                    if let Some(t) = rule.temp_above_c {
                        conds.push(format!("temp>={t}C"));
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
                        "  {:<18} -> {:<15} ({}){force_str}{ovr_str}",
                        rule.name,
                        rule.profile,
                        conds.join(", ")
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
        CommandKind::WmSetup { apply } => {
            wm::run_wm_setup(*apply, &hw)?;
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
    }

    Ok(())
}

fn format_hw_info_human(hw: &HardwareInfo) -> String {
    let mut out = String::new();
    out.push_str(&format!("Machine   : {}\n", hw.machine_name));
    out.push_str(&format!(
        "CPU       : {} ({})\n",
        hw.cpu_model,
        hw.cpu_vendor.as_str()
    ));
    if let (Some(min_k), Some(max_k)) = (hw.cpu_min_khz, hw.cpu_max_khz) {
        out.push_str(&format!(
            "CPU Freq  : {:.0}..{:.0} MHz\n",
            min_k as f64 / 1000.0,
            max_k as f64 / 1000.0
        ));
    }
    if let Some(igpu) = &hw.igpu {
        out.push_str(&format!(
            "iGPU      : {} ({}, pci={}, drm={})\n",
            igpu.display_name,
            igpu.vk_device_id(),
            igpu.pci_addr,
            igpu.drm_card.as_deref().unwrap_or("-")
        ));
    }
    if let Some(dgpu) = &hw.dgpu {
        out.push_str(&format!(
            "dGPU      : {} ({}, pci={}, audio={}, bridge={})\n",
            dgpu.gpu.display_name,
            dgpu.gpu.vk_device_id(),
            dgpu.gpu.pci_addr,
            dgpu.audio_pci_addr.as_deref().unwrap_or("-"),
            dgpu.parent_bridge_addr.as_deref().unwrap_or("-")
        ));
    } else {
        out.push_str("dGPU      : None (iGPU-only)\n");
    }
    let backlight_name = hw
        .backlight_dir
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("N/A");
    let rates_suffix = if hw.internal_refresh_rates.is_empty() {
        String::new()
    } else {
        let joined: Vec<String> = hw
            .internal_refresh_rates
            .iter()
            .map(ToString::to_string)
            .collect();
        format!(", rates={} Hz", joined.join("/"))
    };
    out.push_str(&format!(
        "Display   : {} (backlight={backlight_name}{rates_suffix})\n",
        hw.internal_output.as_deref().unwrap_or("N/A"),
    ));
    out.push_str(&format!(
        "Supplies  : AC={}, BAT={}\n",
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
    ));
    let wifi_list: Vec<String> = hw
        .wifi_devices
        .iter()
        .map(|(a, d)| format!("{d}@{a}"))
        .collect();
    out.push_str(&format!(
        "Wi-Fi     : {}\n",
        if wifi_list.is_empty() {
            "None".to_string()
        } else {
            wifi_list.join(", ")
        }
    ));
    out
}

fn format_hw_info_json(hw: &HardwareInfo) -> String {
    let igpu_json = hw.igpu.as_ref().map_or_else(
        || "null".to_string(),
        |g| {
            format!(
                "\"{} ({})\"",
                telemetry::json_escape(&g.display_name),
                telemetry::json_escape(&g.pci_addr)
            )
        },
    );
    let dgpu_json = hw.dgpu.as_ref().map_or_else(
        || "null".to_string(),
        |d| {
            format!(
                "\"{} ({})\"",
                telemetry::json_escape(&d.gpu.display_name),
                telemetry::json_escape(&d.gpu.pci_addr)
            )
        },
    );
    let rates_json: Vec<String> = hw
        .internal_refresh_rates
        .iter()
        .map(ToString::to_string)
        .collect();
    format!(
        "{{\n  \"machine_name\": \"{}\",\n  \"cpu_vendor\": \"{}\",\n  \"cpu_model\": \"{}\",\n  \"igpu\": {igpu_json},\n  \"dgpu\": {dgpu_json},\n  \"internal_output\": \"{}\",\n  \"internal_refresh_rates\": [{}]\n}}",
        telemetry::json_escape(&hw.machine_name),
        hw.cpu_vendor.as_str(),
        telemetry::json_escape(&hw.cpu_model),
        telemetry::json_escape(hw.internal_output.as_deref().unwrap_or("eDP-1")),
        rates_json.join(", ")
    )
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

fn format_list_json(catalog: &config::ProfileCatalog) -> String {
    let cfg = &catalog.config;
    let mut group_json = Vec::new();

    for group in &catalog.groups {
        let mut items_json = Vec::new();
        for entry in &group.profiles {
            let desc = entry.profile.description.as_deref().unwrap_or("");
            items_json.push(format!(
                "{{\"name\": \"{}\", \"target\": \"{}\", \"description\": \"{}\"}}",
                telemetry::json_escape(&entry.name),
                telemetry::json_escape(&entry.target),
                telemetry::json_escape(desc)
            ));
        }
        let err_json = group.error.as_deref().map_or_else(
            || "null".to_string(),
            |e| format!("\"{}\"", telemetry::json_escape(e)),
        );
        group_json.push(format!(
            "{{\"id\": \"{}\", \"label\": \"{}\", \"path\": \"{}\", \"is_primary\": {}, \"error\": {err_json}, \"profiles\": [{}]}}",
            telemetry::json_escape(&group.id),
            telemetry::json_escape(&group.label),
            telemetry::json_escape(&group.path),
            group.is_primary,
            items_json.join(", ")
        ));
    }

    format!(
        "{{\n  \"ac_profile\": \"{}\",\n  \"bat_profile\": \"{}\",\n  \"groups\": [{}]\n}}",
        telemetry::json_escape(&cfg.auto.ac_profile),
        telemetry::json_escape(&cfg.auto.bat_profile),
        group_json.join(", "),
    )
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
    let forward_args: Vec<_> = env::args_os().skip(1).collect();
    let status = Command::new("sudo")
        .arg("-n")
        .arg(INSTALLED_BIN_PATH)
        .args(&forward_args)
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
