use std::fs;
use std::path::Path;

use crate::config::WorkloadDetectionConfig;
use crate::hardware::HardwareInfo;
use crate::{sysfs, telemetry};

#[derive(Debug, Clone, PartialEq)]
pub struct DetectedWorkload {
    pub reason: String,
}

pub fn detect_active_workload(
    cfg: &WorkloadDetectionConfig,
    hw: &HardwareInfo,
) -> Option<DetectedWorkload> {
    if !cfg.enabled {
        return None;
    }

    if let Some(found) = scan_proc_for_workload(cfg) {
        return Some(found);
    }

    if cfg.detect_dgpu_busy
        && let Some(util) = query_dgpu_utilization_if_active(hw)
        && util >= cfg.dgpu_busy_threshold_pct
    {
        return Some(DetectedWorkload {
            reason: format!("dGPU util {util}%"),
        });
    }

    None
}

fn scan_proc_for_workload(cfg: &WorkloadDetectionConfig) -> Option<DetectedWorkload> {
    let entries = fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid_str = name.to_string_lossy();
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let proc_dir = entry.path();
        let Some(comm) = sysfs::read_trimmed(&proc_dir.join("comm")) else {
            continue;
        };
        let cmdline = read_cmdline_spaced(&proc_dir.join("cmdline"));
        if let Some(matched) = match_process_workload(&comm, cmdline.as_deref(), cfg) {
            return Some(matched);
        }
    }
    None
}

fn read_cmdline_spaced(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let parts: Vec<String> = bytes
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).to_string())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn match_process_workload(
    comm: &str,
    cmdline: Option<&str>,
    cfg: &WorkloadDetectionConfig,
) -> Option<DetectedWorkload> {
    let comm_lower = comm.to_ascii_lowercase();
    for target in &cfg.processes {
        if comm_lower == target.to_ascii_lowercase() {
            return Some(DetectedWorkload {
                reason: format!("process:{comm}"),
            });
        }
    }

    if cfg.detect_proton_wine {
        if matches!(comm_lower.as_str(), "gamescope" | "gamemoded") {
            return Some(DetectedWorkload {
                reason: format!("game-runtime:{comm}"),
            });
        }
        if let Some(cmd) = cmdline {
            if cmd.contains("SteamLaunch") && cmd.contains("reaper") {
                return Some(DetectedWorkload {
                    reason: format!("steam-game:{comm}"),
                });
            }
            if cmd.contains("wine64-preloader")
                || cmd.contains("wine-preloader")
                || cmd.contains("proton")
            {
                return Some(DetectedWorkload {
                    reason: format!("wine/proton:{comm}"),
                });
            }
        }
    }

    None
}

fn query_dgpu_utilization_if_active(hw: &HardwareInfo) -> Option<u32> {
    telemetry::query_nvidia_smi_if_active(hw, "utilization.gpu")?
        .parse::<u32>()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_steam_does_not_trigger_but_steam_game_and_apps_do() {
        let cfg = WorkloadDetectionConfig::default();

        assert_eq!(
            match_process_workload("steam", Some("/usr/lib/steam/steam -silent"), &cfg),
            None
        );
        assert!(
            match_process_workload(
                "reaper",
                Some("/home/u/.local/share/Steam/ubuntu12_32/reaper SteamLaunch AppId=730 --"),
                &cfg
            )
            .is_some()
        );
        assert!(
            match_process_workload(
                "wine64-preloade",
                Some("/opt/proton/bin/wine64-preloader game.exe"),
                &cfg
            )
            .is_some()
        );
        assert!(match_process_workload("blender", Some("blender"), &cfg).is_some());
    }
}
