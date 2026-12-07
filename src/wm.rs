use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use crate::error::PwrctlError;
use crate::hardware::HardwareInfo;
use crate::sysfs::{ApplyMode, KnobOutcome, KnobReport};

const WM_HOOK_PATH: &str = "/usr/local/lib/pwrctl/wm-hook.sh";

#[derive(Debug, Clone, PartialEq)]
pub struct UserSession {
    pub username: String,
    wayland_display: String,
    xdg_runtime_dir: String,
    dbus_addr: Option<String>,
}

pub fn discover_wayland_session() -> Option<UserSession> {
    let entries = fs::read_dir("/run/user").ok()?;
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let uid_str = entry.file_name().to_string_lossy().to_string();
        if !uid_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(uid) = uid_str.parse::<u32>() else {
            continue;
        };
        if uid < 1000 {
            continue;
        }
        candidates.push((uid, entry.path()));
    }
    candidates.sort_by_key(|(uid, _)| *uid);

    for (uid, runtime_dir) in candidates {
        let Ok(rt_entries) = fs::read_dir(&runtime_dir) else {
            continue;
        };
        let mut wayland_sock = None;
        for rt_entry in rt_entries.flatten() {
            let name = rt_entry.file_name().to_string_lossy().to_string();
            if name.starts_with("wayland-") && !name.ends_with(".lock") {
                wayland_sock = Some(name);
                break;
            }
        }
        let Some(wayland_display) = wayland_sock else {
            continue;
        };
        let username = lookup_username_by_uid(uid)?;
        let xdg_runtime_dir = runtime_dir.display().to_string();
        let bus_path = runtime_dir.join("bus");
        let dbus_addr = if bus_path.exists() {
            Some(format!("unix:path={}", bus_path.display()))
        } else {
            None
        };
        return Some(UserSession {
            username,
            wayland_display,
            xdg_runtime_dir,
            dbus_addr,
        });
    }
    None
}

fn lookup_username_by_uid(target_uid: u32) -> Option<String> {
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let user = fields.next()?;
        let _pw = fields.next()?;
        let uid_str = fields.next()?;
        if uid_str.parse::<u32>().ok() == Some(target_uid) {
            return Some(user.to_string());
        }
    }
    None
}

pub fn run_wm_hook(args: &[&str], mode: ApplyMode) -> KnobReport {
    let target = format!("wm-hook:{}", args.first().copied().unwrap_or(""));
    let val = args.get(1..).map(|s| s.join(" ")).unwrap_or_default();

    if !Path::new(WM_HOOK_PATH).exists() {
        return KnobReport {
            target,
            value: val,
            outcome: KnobOutcome::Skipped,
            detail: Some(format!("{WM_HOOK_PATH} not installed")),
        };
    }

    if mode == ApplyMode::DryRun {
        return KnobReport {
            target,
            value: val,
            outcome: KnobOutcome::DryRun,
            detail: None,
        };
    }

    let Some(session) = discover_wayland_session() else {
        return KnobReport {
            target,
            value: val,
            outcome: KnobOutcome::Skipped,
            detail: Some("no active Wayland session found".to_string()),
        };
    };

    let current_user = env::var("USER").unwrap_or_default();
    let output = if current_user == session.username {
        Command::new(WM_HOOK_PATH).args(args).output()
    } else {
        let mut env_args = vec![
            "-u".to_string(),
            session.username.clone(),
            "--".to_string(),
            "env".to_string(),
            format!("WAYLAND_DISPLAY={}", session.wayland_display),
            format!("XDG_RUNTIME_DIR={}", session.xdg_runtime_dir),
        ];
        if let Some(bus) = &session.dbus_addr {
            env_args.push(format!("DBUS_SESSION_BUS_ADDRESS={bus}"));
        }
        env_args.push(WM_HOOK_PATH.to_string());
        for a in args {
            env_args.push((*a).to_string());
        }
        Command::new("/usr/bin/runuser").args(&env_args).output()
    };

    match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            KnobReport {
                target,
                value: val,
                outcome: KnobOutcome::Applied,
                detail: if stdout.is_empty() {
                    None
                } else {
                    Some(stdout)
                },
            }
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            KnobReport {
                target,
                value: val,
                outcome: KnobOutcome::Warning,
                detail: Some(if stderr.is_empty() {
                    format!("exit {}", out.status)
                } else {
                    stderr
                }),
            }
        }
        Err(err) => KnobReport {
            target,
            value: val,
            outcome: KnobOutcome::Warning,
            detail: Some(err.to_string()),
        },
    }
}

const WM_SETUP_ENV: &str = r#"# Generated by `pwrctl wm-setup`
# Keeps Wayland compositors on the iGPU (/dev/dri/igpu, colon-free symlink)
# so dGPU can sleep in D3cold when idle, while Vulkan games still pick dGPU on AC.
# (On battery profiles, `pwrctl` dynamically sets MESA_VK_DEVICE_SELECT=<igpu_id>!.)
WLR_DRM_DEVICES=/dev/dri/igpu
AQ_DRM_DEVICES=/dev/dri/igpu
KWIN_DRM_DEVICES=/dev/dri/igpu
"#;

const UMBRIEL_DROPIN: &str = r#"# Generated by `pwrctl wm-setup`
# Prevents umbriel from loading libEGL_nvidia.so (10_nvidia.json) so dGPU can enter D3cold.
# Does not block Vulkan games (Steam/Proton/DXVK) from using dGPU on AC.
[Service]
Environment="WLR_DRM_DEVICES=/dev/dri/igpu"
Environment="__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json"
"#;

fn niri_config_snippet(hw: &HardwareInfo) -> String {
    let igpu_render = hw.igpu.as_ref().map_or_else(
        || "/dev/dri/by-path/pci-<IGPU_PCI_BDF>-render".to_string(),
        |g| format!("/dev/dri/by-path/pci-{}-render", g.pci_addr),
    );
    let mut lines = vec![
        "// Add to ~/.config/niri/config.kdl to keep dGPU out of niri:".to_string(),
        "debug {".to_string(),
        format!("    render-drm-device \"{igpu_render}\""),
    ];
    if let Some(dgpu) = &hw.dgpu {
        lines.push(format!(
            "    ignore-drm-device \"/dev/dri/by-path/pci-{}-card\"",
            dgpu.gpu.pci_addr
        ));
        lines.push(format!(
            "    ignore-drm-device \"/dev/dri/by-path/pci-{}-render\"",
            dgpu.gpu.pci_addr
        ));
    }
    lines.push("}".to_string());
    lines.join("\n")
}

pub fn run_wm_setup(apply: bool, hw: &HardwareInfo) -> Result<(), PwrctlError> {
    let home = env::var("HOME")
        .map_err(|_| PwrctlError::Validation("HOME environment variable not set".to_string()))?;
    let home_dir = PathBuf::from(home);
    let target_path = home_dir.join(".config/environment.d/90-pwrctl-igpu.conf");
    let dropin_path = home_dir.join(".config/systemd/user/umbriel.service.d/10-pwrctl-igpu.conf");

    if apply {
        for (path, content) in [(&target_path, WM_SETUP_ENV), (&dropin_path, UMBRIEL_DROPIN)] {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|source| PwrctlError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            fs::write(path, content).map_err(|source| PwrctlError::Io {
                path: path.clone(),
                source,
            })?;
            println!("Wrote {}", path.display());
        }
        println!("Re-login to your Wayland session for compositor changes to take effect.");
    } else {
        println!(
            "Target files (pass --apply to write):\n1) {}\n\n{WM_SETUP_ENV}\n2) {}\n\n{UMBRIEL_DROPIN}",
            target_path.display(),
            dropin_path.display()
        );
    }
    println!("\n{}", niri_config_snippet(hw));
    Ok(())
}
