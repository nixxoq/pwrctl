use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{DEFAULT_CONFIG_PATH, resolve_user_config_dir};
use crate::hardware::{CpuVendor, HardwareInfo, UNSTABLE_WIFI_DRIVERS};
use crate::{apply, sysfs, telemetry};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CheckLevel {
    Pass,
    Warn,
}

#[derive(Debug, Clone)]
pub struct DiagnosticCheck {
    pub name: String,
    pub level: CheckLevel,
    pub message: String,
}

pub fn run_diagnostics(config_path: &Path, hw: &HardwareInfo) -> Vec<DiagnosticCheck> {
    let mut checks = Vec::new();

    check_conflicting_service("tlp.service", "may conflict with pwrctl", &mut checks);
    check_conflicting_service(
        "power-profiles-daemon.service",
        "may conflict with pwrctl",
        &mut checks,
    );
    if let Some(dgpu) = &hw.dgpu {
        if dgpu.is_nvidia {
            check_conflicting_service(
                "nvidia-persistenced.service",
                "holds /dev/nvidia* open and blocks RTD3 D3cold",
                &mut checks,
            );
            check_nvidia_params(&mut checks);
        }
        check_dgpu_rtd3(dgpu, hw, &mut checks);
    }
    check_aspm(&mut checks);
    check_cpu_driver(hw, &mut checks);
    check_tdp_backend(hw, &mut checks);
    check_wifi_stability(hw, &mut checks);
    check_timer(&mut checks);
    check_config_layers(config_path, hw, &mut checks);

    checks
}

fn systemctl_query(subcmd: &str, unit: &str) -> String {
    Command::new("systemctl")
        .args([subcmd, unit])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string())
}

fn systemctl_unit_state(unit: &str) -> (String, String) {
    (
        systemctl_query("is-active", unit),
        systemctl_query("is-enabled", unit),
    )
}

fn check_conflicting_service(service: &str, reason: &str, checks: &mut Vec<DiagnosticCheck>) {
    let (active, enabled) = systemctl_unit_state(service);

    if active == "active" || enabled == "enabled" {
        checks.push(DiagnosticCheck {
            name: service.to_string(),
            level: CheckLevel::Warn,
            message: format!(
                "service is {active}/{enabled} — {reason} (run: sudo systemctl disable --now {service})"
            ),
        });
    } else {
        checks.push(DiagnosticCheck {
            name: service.to_string(),
            level: CheckLevel::Pass,
            message: format!("inactive/disabled ({active}/{enabled})"),
        });
    }
}

fn check_dgpu_rtd3(
    dgpu: &crate::hardware::DGpuDevice,
    hw: &HardwareInfo,
    checks: &mut Vec<DiagnosticCheck>,
) {
    if let Some(aud_addr) = &dgpu.audio_pci_addr {
        let ctrl_path = Path::new("/sys/bus/pci/devices")
            .join(aud_addr)
            .join("power/control");
        match sysfs::read_trimmed(&ctrl_path).as_deref() {
            Some("auto") => checks.push(DiagnosticCheck {
                name: format!("dGPU Audio PM ({aud_addr})"),
                level: CheckLevel::Pass,
                message: "power/control=auto (allows dGPU D3cold)".to_string(),
            }),
            Some(other) => checks.push(DiagnosticCheck {
                name: format!("dGPU Audio PM ({aud_addr})"),
                level: CheckLevel::Warn,
                message: format!("power/control={other} — blocks dGPU from entering D3cold"),
            }),
            None => {}
        }
    }

    let dgpu_dir = Path::new("/sys/bus/pci/devices").join(&dgpu.gpu.pci_addr);
    let dgpu_state = sysfs::read_trimmed(&dgpu_dir.join("power_state"));
    let dgpu_rt = sysfs::read_trimmed(&dgpu_dir.join("power/runtime_status"));
    if dgpu_rt.as_deref() == Some("suspended") {
        checks.push(DiagnosticCheck {
            name: format!("{} Runtime State", dgpu.gpu.display_name),
            level: CheckLevel::Pass,
            message: format!("suspended ({})", dgpu_state.as_deref().unwrap_or("D3cold")),
        });
    } else {
        let holders: Vec<String> = apply::find_dgpu_holders(hw)
            .into_iter()
            .map(|h| format!("{}({})", h.comm, h.pid))
            .collect();
        let holder_msg = if holders.is_empty() {
            "no open GPU handles visible to current user".to_string()
        } else {
            format!("held open by: {}", holders.join(", "))
        };
        checks.push(DiagnosticCheck {
            name: format!("{} Runtime State", dgpu.gpu.display_name),
            level: CheckLevel::Warn,
            message: format!(
                "currently {} / {} ({holder_msg})",
                dgpu_state.as_deref().unwrap_or("?"),
                dgpu_rt.as_deref().unwrap_or("?")
            ),
        });
    }
}

fn check_nvidia_params(checks: &mut Vec<DiagnosticCheck>) {
    let Ok(raw) = fs::read_to_string("/proc/driver/nvidia/params") else {
        checks.push(DiagnosticCheck {
            name: "NVIDIA Driver Params".to_string(),
            level: CheckLevel::Warn,
            message: "/proc/driver/nvidia/params unreadable".to_string(),
        });
        return;
    };
    let mut dpm = None;
    let mut s0ix = None;
    for line in raw.lines() {
        if let Some(v) = line.strip_prefix("DynamicPowerManagement:") {
            dpm = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("EnableS0ixPowerManagement:") {
            s0ix = Some(v.trim().to_string());
        }
    }
    let dpm_val = dpm.as_deref().unwrap_or("?");
    let s0ix_val = s0ix.as_deref().unwrap_or("?");
    if (dpm_val == "2" || dpm_val == "3") && s0ix_val == "1" {
        checks.push(DiagnosticCheck {
            name: "NVIDIA RTD3 / S0ix".to_string(),
            level: CheckLevel::Pass,
            message: format!("DynamicPowerManagement={dpm_val}, S0ix={s0ix_val}"),
        });
    } else {
        checks.push(DiagnosticCheck {
            name: "NVIDIA RTD3 / S0ix".to_string(),
            level: CheckLevel::Warn,
            message: format!(
                "DynamicPowerManagement={dpm_val}, S0ix={s0ix_val} (install 99-pwrctl-nvidia.conf + rebuild initramfs)"
            ),
        });
    }
}

fn check_aspm(checks: &mut Vec<DiagnosticCheck>) {
    match sysfs::read_trimmed(Path::new("/sys/module/pcie_aspm/parameters/policy")) {
        Some(raw) => {
            let active = telemetry::extract_active_bracketed(&raw);
            checks.push(DiagnosticCheck {
                name: "PCIe ASPM Policy".to_string(),
                level: CheckLevel::Pass,
                message: format!("active={active}"),
            });
        }
        None => checks.push(DiagnosticCheck {
            name: "PCIe ASPM Policy".to_string(),
            level: CheckLevel::Warn,
            message: "pcie_aspm sysfs policy not available".to_string(),
        }),
    }
}

fn check_cpu_driver(hw: &HardwareInfo, checks: &mut Vec<DiagnosticCheck>) {
    let driver = sysfs::read_trimmed(Path::new(
        "/sys/devices/system/cpu/cpu0/cpufreq/scaling_driver",
    ))
    .unwrap_or_else(|| "unknown".to_string());
    let detail = match hw.cpu_vendor {
        CpuVendor::Amd => {
            let status =
                sysfs::read_trimmed(Path::new("/sys/devices/system/cpu/amd_pstate/status"))
                    .unwrap_or_else(|| "unknown".to_string());
            format!("{driver} (amd_pstate={status})")
        }
        CpuVendor::Intel => {
            let status =
                sysfs::read_trimmed(Path::new("/sys/devices/system/cpu/intel_pstate/status"))
                    .unwrap_or_else(|| "unknown".to_string());
            format!("{driver} (intel_pstate={status})")
        }
        CpuVendor::Unknown => driver,
    };
    checks.push(DiagnosticCheck {
        name: "CPU Scaling Driver".to_string(),
        level: CheckLevel::Pass,
        message: detail,
    });
}

fn check_tdp_backend(hw: &HardwareInfo, checks: &mut Vec<DiagnosticCheck>) {
    match hw.cpu_vendor {
        CpuVendor::Amd => {
            if Path::new("/usr/bin/ryzenadj").exists() {
                checks.push(DiagnosticCheck {
                    name: "TDP Backend (ryzenadj)".to_string(),
                    level: CheckLevel::Pass,
                    message: "/usr/bin/ryzenadj installed".to_string(),
                });
            } else {
                checks.push(DiagnosticCheck {
                    name: "TDP Backend (ryzenadj)".to_string(),
                    level: CheckLevel::Warn,
                    message: "/usr/bin/ryzenadj missing (PPT/STAPM limits skipped)".to_string(),
                });
            }
        }
        CpuVendor::Intel => {
            if let Some(dir) = &hw.intel_rapl_dir {
                checks.push(DiagnosticCheck {
                    name: "TDP Backend (Intel RAPL)".to_string(),
                    level: CheckLevel::Pass,
                    message: dir.display().to_string(),
                });
            } else {
                checks.push(DiagnosticCheck {
                    name: "TDP Backend (Intel RAPL)".to_string(),
                    level: CheckLevel::Warn,
                    message: "/sys/class/powercap/intel-rapl:0 not available".to_string(),
                });
            }
        }
        CpuVendor::Unknown => {}
    }
}

fn check_wifi_stability(hw: &HardwareInfo, checks: &mut Vec<DiagnosticCheck>) {
    for (addr, drv) in &hw.wifi_devices {
        if UNSTABLE_WIFI_DRIVERS.contains(&drv.as_str()) {
            let ctrl = sysfs::read_trimmed(
                &Path::new("/sys/bus/pci/devices")
                    .join(addr)
                    .join("power/control"),
            );
            if ctrl.as_deref() == Some("on") {
                checks.push(DiagnosticCheck {
                    name: format!("Wi-Fi {drv} Stability"),
                    level: CheckLevel::Pass,
                    message: format!("{addr} power/control=on (excluded from PCI runtime PM)"),
                });
            } else {
                checks.push(DiagnosticCheck {
                    name: format!("Wi-Fi {drv} Stability"),
                    level: CheckLevel::Warn,
                    message: format!(
                        "{addr} power/control={} (recommend 'on' to prevent dropouts)",
                        ctrl.as_deref().unwrap_or("N/A")
                    ),
                });
            }
        }
    }
}

fn check_timer(checks: &mut Vec<DiagnosticCheck>) {
    let (active, enabled) = systemctl_unit_state("pwrctl-auto.timer");
    if active == "active" && enabled == "enabled" {
        checks.push(DiagnosticCheck {
            name: "pwrctl-auto.timer".to_string(),
            level: CheckLevel::Pass,
            message: "active/enabled (30s trigger polling)".to_string(),
        });
    } else {
        checks.push(DiagnosticCheck {
            name: "pwrctl-auto.timer".to_string(),
            level: CheckLevel::Warn,
            message: format!(
                "status={active}/{enabled} (enable with: sudo systemctl enable --now pwrctl-auto.timer)"
            ),
        });
    }
}

fn check_config_layers(config_path: &Path, hw: &HardwareInfo, checks: &mut Vec<DiagnosticCheck>) {
    let user_dir = resolve_user_config_dir();
    let user_toml = user_dir.as_ref().map(|d| d.join("profiles.toml"));
    let user_dropin = user_dir.as_ref().map(|d| d.join("profiles.d"));

    let mut expected: Vec<(PathBuf, &str)> = vec![
        (PathBuf::from(DEFAULT_CONFIG_PATH), "System config"),
        (
            PathBuf::from("/etc/systemd/system/pwrctl-auto.service"),
            "systemd auto unit",
        ),
        (
            PathBuf::from("/etc/systemd/system/pwrctl-auto.timer"),
            "systemd auto timer",
        ),
        (
            PathBuf::from("/etc/udev/rules.d/80-pwrctl.rules"),
            "udev rules",
        ),
    ];
    if config_path != Path::new(DEFAULT_CONFIG_PATH) {
        expected.insert(0, (config_path.to_path_buf(), "Explicit config"));
    }
    if hw.dgpu.as_ref().is_some_and(|d| d.is_nvidia) {
        expected.push((
            PathBuf::from("/etc/modprobe.d/99-pwrctl-nvidia.conf"),
            "NVIDIA RTD3/S0ix modprobe",
        ));
    }

    for (path, label) in expected {
        if path.exists() {
            checks.push(DiagnosticCheck {
                name: label.to_string(),
                level: CheckLevel::Pass,
                message: path.display().to_string(),
            });
        } else {
            checks.push(DiagnosticCheck {
                name: label.to_string(),
                level: CheckLevel::Warn,
                message: format!("missing {}", path.display()),
            });
        }
    }

    if let Some(u_toml) = user_toml {
        let msg = if u_toml.exists() {
            u_toml.display().to_string()
        } else {
            "not created yet (optional: run 'pwrctl init-config')".to_string()
        };
        checks.push(DiagnosticCheck {
            name: "User config".to_string(),
            level: CheckLevel::Pass,
            message: msg,
        });
    }
    if let Some(u_dir) = user_dropin {
        let count = fs::read_dir(&u_dir).ok().map_or(0, |entries| {
            entries
                .flatten()
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("toml"))
                .count()
        });
        checks.push(DiagnosticCheck {
            name: "User profiles.d".to_string(),
            level: CheckLevel::Pass,
            message: format!("{} ({count} drop-in file(s))", u_dir.display()),
        });
    }
}
