use std::borrow::Cow;
use std::fs;
use std::path::Path;
use std::process::Command;

use crate::config::{DEFAULT_CONFIG_PATH, resolve_user_config_dir};
use crate::hardware::{CpuVendor, HardwareInfo, UNSTABLE_WIFI_DRIVERS};
use crate::{apply, sysfs, telemetry, wm};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CheckLevel {
    Pass,
    Warn,
}

#[derive(Debug, Clone)]
pub struct DiagnosticCheck {
    pub name: Cow<'static, str>,
    pub level: CheckLevel,
    pub message: Cow<'static, str>,
}

impl DiagnosticCheck {
    fn pass(name: impl Into<Cow<'static, str>>, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            name: name.into(),
            level: CheckLevel::Pass,
            message: message.into(),
        }
    }

    fn warn(name: impl Into<Cow<'static, str>>, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            name: name.into(),
            level: CheckLevel::Warn,
            message: message.into(),
        }
    }
}

pub fn run_diagnostics(config_path: &Path, hw: &HardwareInfo) -> Vec<DiagnosticCheck> {
    let mut checks = Vec::new();

    if hw.is_hybrid() {
        checks.push(DiagnosticCheck::pass(
            "GPU Topology",
            hw.gpu_topology.display_label(),
        ));
    } else {
        checks.push(DiagnosticCheck::pass(
            "GPU Topology",
            format!(
                "{} — dual-GPU RTD3 checks skipped",
                hw.gpu_topology.display_label()
            ),
        ));
    }

    check_conflicting_service("tlp.service", "may conflict with pwrctl", &mut checks);
    check_conflicting_service(
        "power-profiles-daemon.service",
        "may conflict with pwrctl",
        &mut checks,
    );
    if hw.is_hybrid()
        && let Some(dgpu) = &hw.dgpu
    {
        if dgpu.is_nvidia {
            check_conflicting_service(
                "nvidia-persistenced.service",
                "holds /dev/nvidia* open and blocks RTD3 D3cold",
                &mut checks,
            );
            check_nvidia_params(&mut checks);
        }
        check_dgpu_rtd3(dgpu, hw, &mut checks);
    } else if !hw.is_hybrid() {
        check_single_gpu_session_safety(hw, &mut checks);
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

fn check_conflicting_service(
    service: &'static str,
    reason: &str,
    checks: &mut Vec<DiagnosticCheck>,
) {
    let (active, enabled) = systemctl_unit_state(service);

    if active == "active" || enabled == "enabled" {
        checks.push(DiagnosticCheck::warn(
            service,
            format!(
                "service is {active}/{enabled} — {reason} (run: sudo systemctl disable --now {service})"
            ),
        ));
    } else {
        checks.push(DiagnosticCheck::pass(
            service,
            format!("inactive/disabled ({active}/{enabled})"),
        ));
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
            Some("auto") => checks.push(DiagnosticCheck::pass(
                format!("dGPU Audio PM ({aud_addr})"),
                "power/control=auto (allows dGPU D3cold)",
            )),
            Some(other) => checks.push(DiagnosticCheck::warn(
                format!("dGPU Audio PM ({aud_addr})"),
                format!("power/control={other} — blocks dGPU from entering D3cold"),
            )),
            None => {}
        }
    }

    let dgpu_dir = Path::new("/sys/bus/pci/devices").join(&dgpu.gpu.pci_addr);
    let dgpu_state = sysfs::read_trimmed(&dgpu_dir.join("power_state"));
    let dgpu_rt = sysfs::read_trimmed(&dgpu_dir.join("power/runtime_status"));
    if dgpu_rt.as_deref() == Some("suspended") {
        checks.push(DiagnosticCheck::pass(
            format!("{} Runtime State", dgpu.gpu.display_name),
            format!("suspended ({})", dgpu_state.as_deref().unwrap_or("D3cold")),
        ));
    } else {
        let holders = apply::find_dgpu_holders(hw);
        let holder_msg: Cow<'static, str> = if holders.is_empty() {
            Cow::Borrowed("no open GPU handles visible to current user")
        } else {
            Cow::Owned(format!("held open by: {}", apply::format_holders(&holders)))
        };
        checks.push(DiagnosticCheck::warn(
            format!("{} Runtime State", dgpu.gpu.display_name),
            format!(
                "currently {} / {} ({holder_msg})",
                dgpu_state.as_deref().unwrap_or("?"),
                dgpu_rt.as_deref().unwrap_or("?")
            ),
        ));
    }
}

fn check_nvidia_params(checks: &mut Vec<DiagnosticCheck>) {
    let Ok(raw) = fs::read_to_string("/proc/driver/nvidia/params") else {
        checks.push(DiagnosticCheck::warn(
            "NVIDIA Driver Params",
            "/proc/driver/nvidia/params unreadable",
        ));
        return;
    };
    let mut dpm = None;
    let mut s0ix = None;
    for line in raw.lines() {
        if let Some(v) = line.strip_prefix("DynamicPowerManagement:") {
            dpm = Some(v.trim());
        } else if let Some(v) = line.strip_prefix("EnableS0ixPowerManagement:") {
            s0ix = Some(v.trim());
        }
    }
    let dpm_val = dpm.unwrap_or("?");
    let s0ix_val = s0ix.unwrap_or("?");
    if (dpm_val == "2" || dpm_val == "3") && s0ix_val == "1" {
        checks.push(DiagnosticCheck::pass(
            "NVIDIA RTD3 / S0ix",
            format!("DynamicPowerManagement={dpm_val}, S0ix={s0ix_val}"),
        ));
    } else {
        checks.push(DiagnosticCheck::warn(
            "NVIDIA RTD3 / S0ix",
            format!(
                "DynamicPowerManagement={dpm_val}, S0ix={s0ix_val} (install 99-pwrctl-nvidia.conf + rebuild initramfs)"
            ),
        ));
    }
}

fn check_aspm(checks: &mut Vec<DiagnosticCheck>) {
    match sysfs::read_trimmed(Path::new("/sys/module/pcie_aspm/parameters/policy")) {
        Some(raw) => {
            let active = telemetry::extract_active_bracketed(&raw);
            checks.push(DiagnosticCheck::pass(
                "PCIe ASPM Policy",
                format!("active={active}"),
            ));
        }
        None => checks.push(DiagnosticCheck::warn(
            "PCIe ASPM Policy",
            "pcie_aspm sysfs policy not available",
        )),
    }
}

fn check_cpu_driver(hw: &HardwareInfo, checks: &mut Vec<DiagnosticCheck>) {
    let driver = sysfs::read_trimmed(Path::new(
        "/sys/devices/system/cpu/cpu0/cpufreq/scaling_driver",
    ))
    .unwrap_or_else(|| "unknown".to_string());
    let pstate = match hw.cpu_vendor {
        CpuVendor::Amd => Some(("amd_pstate", "/sys/devices/system/cpu/amd_pstate/status")),
        CpuVendor::Intel => Some((
            "intel_pstate",
            "/sys/devices/system/cpu/intel_pstate/status",
        )),
        CpuVendor::Unknown => None,
    };
    let detail = match pstate {
        Some((label, path)) => {
            let status = sysfs::read_trimmed(Path::new(path));
            format!(
                "{driver} ({label}={})",
                status.as_deref().unwrap_or("unknown")
            )
        }
        None => driver,
    };
    checks.push(DiagnosticCheck::pass("CPU Scaling Driver", detail));
}

fn check_tdp_backend(hw: &HardwareInfo, checks: &mut Vec<DiagnosticCheck>) {
    match hw.cpu_vendor {
        CpuVendor::Amd => {
            if Path::new("/usr/bin/ryzenadj").exists() {
                checks.push(DiagnosticCheck::pass(
                    "TDP Backend (ryzenadj)",
                    "/usr/bin/ryzenadj installed",
                ));
            } else {
                checks.push(DiagnosticCheck::warn(
                    "TDP Backend (ryzenadj)",
                    "/usr/bin/ryzenadj missing (PPT/STAPM limits skipped)",
                ));
            }
        }
        CpuVendor::Intel => {
            if let Some(dir) = &hw.intel_rapl_dir {
                checks.push(DiagnosticCheck::pass(
                    "TDP Backend (Intel RAPL)",
                    dir.display().to_string(),
                ));
            } else {
                checks.push(DiagnosticCheck::warn(
                    "TDP Backend (Intel RAPL)",
                    "/sys/class/powercap/intel-rapl:0 not available",
                ));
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
                checks.push(DiagnosticCheck::pass(
                    format!("Wi-Fi {drv} Stability"),
                    format!("{addr} power/control=on (excluded from PCI runtime PM)"),
                ));
            } else {
                checks.push(DiagnosticCheck::warn(
                    format!("Wi-Fi {drv} Stability"),
                    format!(
                        "{addr} power/control={} (recommend 'on' to prevent dropouts)",
                        ctrl.as_deref().unwrap_or("N/A")
                    ),
                ));
            }
        }
    }
}

fn check_timer(checks: &mut Vec<DiagnosticCheck>) {
    let (active, enabled) = systemctl_unit_state("pwrctl-auto.timer");
    if active == "active" && enabled == "enabled" {
        checks.push(DiagnosticCheck::pass(
            "pwrctl-auto.timer",
            "active/enabled (30s trigger polling)",
        ));
    } else {
        checks.push(DiagnosticCheck::warn(
            "pwrctl-auto.timer",
            format!(
                "status={active}/{enabled} (enable with: sudo systemctl enable --now pwrctl-auto.timer)"
            ),
        ));
    }
}

fn check_config_layers(config_path: &Path, hw: &HardwareInfo, checks: &mut Vec<DiagnosticCheck>) {
    let user_dir = resolve_user_config_dir();
    let user_toml = user_dir.as_ref().map(|d| d.join("profiles.toml"));
    let user_dropin = user_dir.as_ref().map(|d| d.join("profiles.d"));

    let mut expected: Vec<(&Path, &'static str)> = vec![
        (Path::new(DEFAULT_CONFIG_PATH), "System config"),
        (
            Path::new("/etc/systemd/system/pwrctl-auto.service"),
            "systemd auto unit",
        ),
        (
            Path::new("/etc/systemd/system/pwrctl-auto.timer"),
            "systemd auto timer",
        ),
        (Path::new("/etc/udev/rules.d/80-pwrctl.rules"), "udev rules"),
    ];
    if config_path != Path::new(DEFAULT_CONFIG_PATH) {
        expected.insert(0, (config_path, "Explicit config"));
    }
    if hw.is_hybrid() && hw.dgpu.as_ref().is_some_and(|d| d.is_nvidia) {
        expected.push((
            Path::new("/etc/modprobe.d/99-pwrctl-nvidia.conf"),
            "NVIDIA RTD3/S0ix modprobe",
        ));
    }

    for (path, label) in expected {
        if path.exists() {
            checks.push(DiagnosticCheck::pass(label, path.display().to_string()));
        } else {
            checks.push(DiagnosticCheck::warn(
                label,
                format!("missing {}", path.display()),
            ));
        }
    }

    if let Some(u_toml) = user_toml {
        let msg: Cow<'static, str> = if u_toml.exists() {
            Cow::Owned(u_toml.display().to_string())
        } else {
            Cow::Borrowed("not created yet (optional: run 'pwrctl init-config')")
        };
        checks.push(DiagnosticCheck::pass("User config", msg));
    }
    if let Some(u_dir) = user_dropin {
        let count = fs::read_dir(&u_dir).ok().map_or(0, |entries| {
            entries
                .flatten()
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("toml"))
                .count()
        });
        checks.push(DiagnosticCheck::pass(
            "User profiles.d",
            format!("{} ({count} drop-in file(s))", u_dir.display()),
        ));
    }
}

fn check_single_gpu_session_safety(hw: &HardwareInfo, checks: &mut Vec<DiagnosticCheck>) {
    if let Some(pci_addr) = hw.primary_gpu_pci_addr() {
        let ctrl_path = Path::new("/sys/bus/pci/devices")
            .join(pci_addr)
            .join("power/control");
        match sysfs::read_trimmed(&ctrl_path).as_deref() {
            Some("auto") => checks.push(DiagnosticCheck::warn(
                format!("Primary GPU PM ({pci_addr})"),
                "power/control=auto in single-GPU mode — run 'pwrctl auto' to restore 'on'",
            )),
            Some(val) => checks.push(DiagnosticCheck::pass(
                format!("Primary GPU PM ({pci_addr})"),
                format!("power/control={val} (protected from runtime suspend)"),
            )),
            None => {}
        }
    }

    let Some(user_cfg_dir) = resolve_user_config_dir() else {
        return;
    };
    let Some(config_root) = user_cfg_dir.parent() else {
        return;
    };
    let Some(home_dir) = config_root.parent() else {
        return;
    };

    let mut stale_env_files = Vec::new();
    for path in wm::wm_setup_managed_paths(home_dir) {
        if path.exists() {
            stale_env_files.push(path.display().to_string());
        }
    }
    if stale_env_files.is_empty() {
        checks.push(DiagnosticCheck::pass(
            "Wayland Single-GPU Env",
            "no stale dual-GPU iGPU pinning files active",
        ));
    } else {
        checks.push(DiagnosticCheck::warn(
            "Wayland Single-GPU Env",
            format!(
                "active dual-GPU pinning file(s) found ({}) — may crash Wayland on single-GPU (run: pwrctl wm-setup --clean or pwrctl auto)",
                stale_env_files.join(", ")
            ),
        ));
    }

    if let Some(pci_addr) = hw.primary_gpu_pci_addr() {
        let niri_cfg = config_root.join("niri/config.kdl");
        if let Ok(raw) = fs::read_to_string(&niri_cfg) {
            let blocks_primary = raw.lines().any(|line| {
                let trimmed = line.trim_start();
                !trimmed.starts_with("//")
                    && trimmed.contains("ignore-drm-device")
                    && trimmed.contains(pci_addr)
            });
            if blocks_primary {
                checks.push(DiagnosticCheck::warn(
                    "Niri Single-GPU Safety",
                    format!(
                        "{} ignores your active primary GPU ({pci_addr}) — remove ignore-drm-device to prevent niri crash",
                        niri_cfg.display()
                    ),
                ));
            }
        }
    }
}
