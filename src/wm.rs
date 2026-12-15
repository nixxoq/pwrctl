use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use crate::error::PwrctlError;
use crate::hardware::HardwareInfo;
use crate::sysfs::{ApplyMode, KnobReport};

const WM_HOOK_PATH: &str = "/usr/local/lib/pwrctl/wm-hook.sh";

#[derive(Debug, Clone, PartialEq)]
pub struct UserSession {
    pub username: String,
    wayland_display: String,
    xdg_runtime_dir: String,
    dbus_addr: Option<String>,
    niri_socket: Option<String>,
    sway_socket: Option<String>,
    hyprland_signature: Option<String>,
}

pub fn discover_wayland_session() -> Option<UserSession> {
    let entries = fs::read_dir("/run/user").ok()?;
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let os_name = entry.file_name();
        let Some(uid_str) = os_name.to_str() else {
            continue;
        };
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
        let mut niri_sock = None;
        let mut sway_sock = None;
        for rt_entry in rt_entries.flatten() {
            let os_name = rt_entry.file_name();
            if let Some(name) = os_name.to_str() {
                if wayland_sock.is_none()
                    && name.starts_with("wayland-")
                    && !name.ends_with(".lock")
                {
                    wayland_sock = Some(name.to_string());
                } else if niri_sock.is_none()
                    && name.starts_with("niri.")
                    && name.ends_with(".sock")
                {
                    niri_sock = Some(rt_entry.path().display().to_string());
                } else if sway_sock.is_none()
                    && name.starts_with("sway-ipc.")
                    && name.ends_with(".sock")
                {
                    sway_sock = Some(rt_entry.path().display().to_string());
                }
            }
        }
        let Some(wayland_display) = wayland_sock else {
            continue;
        };
        let hyprland_signature = detect_hyprland_signature(&runtime_dir);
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
            niri_socket: niri_sock,
            sway_socket: sway_sock,
            hyprland_signature,
        });
    }
    None
}

fn detect_hyprland_signature(runtime_dir: &Path) -> Option<String> {
    let hypr_dir = runtime_dir.join("hypr");
    let entries = fs::read_dir(&hypr_dir)
        .or_else(|_| fs::read_dir("/tmp/hypr"))
        .ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && path.join(".socket.sock").exists()
            && let Some(sig) = entry.file_name().to_str()
        {
            return Some(sig.to_string());
        }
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
        return KnobReport::skipped(target, val, format!("{WM_HOOK_PATH} not installed"));
    }

    if mode == ApplyMode::DryRun {
        return KnobReport::dry_run(target, val, None);
    }

    let Some(session) = discover_wayland_session() else {
        return KnobReport::skipped(target, val, "no active Wayland session found");
    };

    let current_user = env::var("USER").unwrap_or_default();
    let output = if current_user == session.username {
        let mut cmd = Command::new(WM_HOOK_PATH);
        for (key, val) in [
            ("NIRI_SOCKET", session.niri_socket.as_deref()),
            ("SWAYSOCK", session.sway_socket.as_deref()),
            (
                "HYPRLAND_INSTANCE_SIGNATURE",
                session.hyprland_signature.as_deref(),
            ),
        ] {
            if env::var_os(key).is_none()
                && let Some(v) = val
            {
                cmd.env(key, v);
            }
        }
        cmd.args(args).output()
    } else {
        let mut cmd = Command::new("/usr/bin/runuser");
        cmd.args(["-u", &session.username, "--", "env"])
            .arg(format!("WAYLAND_DISPLAY={}", session.wayland_display))
            .arg(format!("XDG_RUNTIME_DIR={}", session.xdg_runtime_dir));
        for (key, val) in [
            ("DBUS_SESSION_BUS_ADDRESS", session.dbus_addr.as_deref()),
            ("NIRI_SOCKET", session.niri_socket.as_deref()),
            ("SWAYSOCK", session.sway_socket.as_deref()),
            (
                "HYPRLAND_INSTANCE_SIGNATURE",
                session.hyprland_signature.as_deref(),
            ),
        ] {
            if let Some(v) = val {
                cmd.arg(format!("{key}={v}"));
            }
        }
        cmd.arg(WM_HOOK_PATH).args(args).output()
    };

    match output {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            KnobReport::applied(
                target,
                val,
                (!stdout.is_empty()).then_some(Cow::Owned(stdout)),
            )
        }
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                format!("exit {}", out.status)
            } else {
                stderr
            };
            KnobReport::warning(target, val, detail)
        }
        Err(err) => KnobReport::warning(target, val, err.to_string()),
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
    let mut out =
        String::from("// Add to ~/.config/niri/config.kdl to keep dGPU out of niri:\ndebug {\n");
    match &hw.igpu {
        Some(g) => {
            let _ = writeln!(
                out,
                "    render-drm-device \"/dev/dri/by-path/pci-{}-render\"",
                g.pci_addr
            );
        }
        None => {
            out.push_str("    render-drm-device \"/dev/dri/by-path/pci-<IGPU_PCI_BDF>-render\"\n")
        }
    }
    if let Some(dgpu) = &hw.dgpu {
        let _ = writeln!(
            out,
            "    ignore-drm-device \"/dev/dri/by-path/pci-{}-card\"",
            dgpu.gpu.pci_addr
        );
        let _ = writeln!(
            out,
            "    ignore-drm-device \"/dev/dri/by-path/pci-{}-render\"",
            dgpu.gpu.pci_addr
        );
    }
    out.push('}');
    out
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
