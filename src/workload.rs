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
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut proc_path = entry.path();
        proc_path.push("comm");
        let Some(comm) = sysfs::read_trimmed(&proc_path) else {
            continue;
        };
        if let Some(matched) = match_process_comm(&comm, cfg) {
            return Some(matched);
        }
        if cfg.detect_proton_wine {
            proc_path.set_file_name("cmdline");
            if let Some(cmdline) = read_cmdline_spaced(&proc_path)
                && let Some(matched) = match_proton_cmdline(&comm, &cmdline)
            {
                return Some(matched);
            }
        }
    }
    None
}

fn read_cmdline_spaced(path: &Path) -> Option<String> {
    let mut bytes = fs::read(path).ok()?;
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    if bytes.is_empty() {
        return None;
    }
    for b in &mut bytes {
        if *b == 0 {
            *b = b' ';
        }
    }
    Some(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(err) => String::from_utf8_lossy(err.as_bytes()).into_owned(),
    })
}

fn match_process_comm(comm: &str, cfg: &WorkloadDetectionConfig) -> Option<DetectedWorkload> {
    for target in &cfg.processes {
        if comm.eq_ignore_ascii_case(target) {
            return Some(DetectedWorkload {
                reason: format!("process:{comm}"),
            });
        }
    }
    if cfg.detect_proton_wine
        && (comm.eq_ignore_ascii_case("gamescope") || comm.eq_ignore_ascii_case("gamemoded"))
    {
        return Some(DetectedWorkload {
            reason: format!("game-runtime:{comm}"),
        });
    }
    None
}

fn match_proton_cmdline(comm: &str, cmd: &str) -> Option<DetectedWorkload> {
    if cmd.contains("SteamLaunch") && cmd.contains("reaper") {
        return Some(DetectedWorkload {
            reason: format!("steam-game:{comm}"),
        });
    }
    if cmd.contains("wine64-preloader") || cmd.contains("wine-preloader") || cmd.contains("proton")
    {
        return Some(DetectedWorkload {
            reason: format!("wine/proton:{comm}"),
        });
    }
    None
}

#[cfg(test)]
fn match_process_workload(
    comm: &str,
    cmdline: Option<&str>,
    cfg: &WorkloadDetectionConfig,
) -> Option<DetectedWorkload> {
    if let Some(matched) = match_process_comm(comm, cfg) {
        return Some(matched);
    }
    if cfg.detect_proton_wine
        && let Some(cmd) = cmdline
    {
        return match_proton_cmdline(comm, cmd);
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
