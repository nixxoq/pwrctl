use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs};

use crate::error::PwrctlError;
use crate::hardware::{GpuTopology, HardwareInfo};
use crate::sysfs::{ApplyMode, KnobOutcome, KnobReport};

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

pub const WM_SETUP_MARKER: &str = "# Generated by `pwrctl wm-setup`";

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

pub fn wm_setup_managed_paths(home_dir: &Path) -> [PathBuf; 2] {
    [
        home_dir.join(".config/environment.d/90-pwrctl-igpu.conf"),
        home_dir.join(".config/systemd/user/umbriel.service.d/10-pwrctl-igpu.conf"),
    ]
}

pub fn disabled_env_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".pwrctl-disabled");
    PathBuf::from(os)
}

pub fn is_pwrctl_managed_file(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|raw| raw.starts_with(WM_SETUP_MARKER))
}

fn is_effective_root_uid() -> bool {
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

fn lookup_home_for_user(username: &str) -> Option<PathBuf> {
    let passwd = fs::read_to_string("/etc/passwd").ok()?;
    for line in passwd.lines() {
        let mut fields = line.split(':');
        let user = fields.next()?;
        let _pw = fields.next()?;
        let _uid = fields.next()?;
        let _gid = fields.next()?;
        let _gecos = fields.next()?;
        let home = fields.next()?;
        if user == username && !home.is_empty() {
            return Some(PathBuf::from(home));
        }
    }
    None
}

fn collect_target_home_dirs() -> Vec<PathBuf> {
    let mut homes = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if p.is_dir() && !homes.contains(&p) {
            homes.push(p);
        }
    };

    if is_effective_root_uid() {
        if let Ok(sudo_user) = env::var("SUDO_USER")
            && !sudo_user.is_empty()
            && sudo_user != "root"
            && let Some(home) = lookup_home_for_user(&sudo_user)
        {
            push_unique(home);
        }
        if let Ok(passwd) = fs::read_to_string("/etc/passwd") {
            for line in passwd.lines() {
                let mut fields = line.split(':');
                let Some(_user) = fields.next() else { continue };
                let Some(_pw) = fields.next() else { continue };
                let Some(uid_str) = fields.next() else {
                    continue;
                };
                let Some(_gid) = fields.next() else { continue };
                let Some(_gecos) = fields.next() else {
                    continue;
                };
                let Some(home) = fields.next() else { continue };
                if let Ok(uid) = uid_str.parse::<u32>()
                    && (1000..65534).contains(&uid)
                    && !home.is_empty()
                {
                    push_unique(PathBuf::from(home));
                }
            }
        }
    } else if let Ok(home) = env::var("HOME")
        && !home.is_empty()
    {
        push_unique(PathBuf::from(home));
    }

    homes
}

fn sync_wayland_env_for_home(
    home_dir: &Path,
    topology: GpuTopology,
    mode: ApplyMode,
    reports: &mut Vec<KnobReport>,
) {
    for active_path in wm_setup_managed_paths(home_dir) {
        let dis_path = disabled_env_path(&active_path);
        if !topology.is_hybrid() {
            if active_path.exists() && is_pwrctl_managed_file(&active_path) {
                let target = active_path.display().to_string();
                if mode == ApplyMode::DryRun {
                    reports.push(KnobReport::dry_run(
                        target,
                        "disable (.pwrctl-disabled)",
                        Some(Cow::Owned(format!(
                            "single-GPU mode ({}): prevent compositor crash from stale iGPU pinning",
                            topology.as_str()
                        ))),
                    ));
                } else {
                    match fs::rename(&active_path, &dis_path) {
                        Ok(()) => reports.push(KnobReport::applied(
                            target,
                            "disabled (.pwrctl-disabled)",
                            Some(Cow::Owned(format!(
                                "single-GPU mode ({}): auto-disabled hybrid iGPU pinning",
                                topology.as_str()
                            ))),
                        )),
                        Err(err) => {
                            reports.push(KnobReport::warning(target, "disable", err.to_string()))
                        }
                    }
                }
            }
        } else if !active_path.exists() && dis_path.exists() && is_pwrctl_managed_file(&dis_path) {
            let target = active_path.display().to_string();
            if mode == ApplyMode::DryRun {
                reports.push(KnobReport::dry_run(
                    target,
                    "restore (.conf)",
                    Some(Cow::Borrowed(
                        "hybrid mode detected: would restore previously disabled iGPU pinning",
                    )),
                ));
            } else {
                match fs::rename(&dis_path, &active_path) {
                    Ok(()) => reports.push(KnobReport::applied(
                        target,
                        "restored (.conf)",
                        Some(Cow::Borrowed(
                            "hybrid mode detected: restored previously disabled iGPU pinning",
                        )),
                    )),
                    Err(err) => {
                        reports.push(KnobReport::warning(target, "restore", err.to_string()))
                    }
                }
            }
        }
    }
}

/// Automatically disables `pwrctl wm-setup` iGPU-pinning files in single-GPU modes
/// (preventing Wayland compositor crashes after BIOS MUX switches) and restores them
/// when returning to Hybrid mode. Also clears stale `MESA_VK_DEVICE_SELECT` in single-GPU mode.
pub fn sync_wayland_gpu_env(topology: GpuTopology, mode: ApplyMode) -> Vec<KnobReport> {
    let mut reports = Vec::new();
    for home in collect_target_home_dirs() {
        sync_wayland_env_for_home(&home, topology, mode, &mut reports);
    }
    if !topology.is_hybrid() && mode == ApplyMode::Live && discover_wayland_session().is_some() {
        let rep = run_wm_hook(&["clear-gpu-env"], mode);
        if rep.outcome == KnobOutcome::Applied && rep.detail.is_some() {
            reports.push(rep);
        }
    }
    reports
}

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

fn resolve_wm_setup_home() -> Result<PathBuf, PwrctlError> {
    if let Ok(sudo_user) = env::var("SUDO_USER")
        && !sudo_user.is_empty()
        && sudo_user != "root"
        && let Some(home) = lookup_home_for_user(&sudo_user)
    {
        return Ok(home);
    }
    let home = env::var("HOME")
        .map_err(|_| PwrctlError::Validation("HOME environment variable not set".to_string()))?;
    Ok(PathBuf::from(home))
}

pub fn run_wm_setup(apply: bool, clean: bool, hw: &HardwareInfo) -> Result<(), PwrctlError> {
    let home_dir = resolve_wm_setup_home()?;
    let [target_path, dropin_path] = wm_setup_managed_paths(&home_dir);

    if clean {
        let mut removed_any = false;
        for base in [&target_path, &dropin_path] {
            for candidate in [base.clone(), disabled_env_path(base)] {
                if !candidate.exists() {
                    continue;
                }
                if !is_pwrctl_managed_file(&candidate) {
                    println!(
                        "Skipped {} (not generated by `pwrctl wm-setup`)",
                        candidate.display()
                    );
                    continue;
                }
                fs::remove_file(&candidate).map_err(|source| PwrctlError::Io {
                    path: candidate.clone(),
                    source,
                })?;
                println!("Removed {}", candidate.display());
                removed_any = true;
            }
        }
        if !removed_any {
            println!("No pwrctl-managed Wayland iGPU env files found.");
        } else {
            println!("Re-login to your Wayland session for environment changes to take effect.");
        }
        return Ok(());
    }

    if !hw.is_hybrid() {
        println!(
            "GPU Mode: {} — skipping iGPU pinning (only needed on Hybrid dual-GPU systems).",
            hw.gpu_topology.display_label()
        );
        println!(
            "Pinning WLR_DRM_DEVICES=/dev/dri/igpu or 50_mesa.json on a single-GPU machine can crash your Wayland session."
        );
        let has_stale = [&target_path, &dropin_path]
            .iter()
            .any(|p| p.exists() && is_pwrctl_managed_file(p));
        if has_stale {
            if apply {
                let mut reports = Vec::new();
                sync_wayland_env_for_home(
                    &home_dir,
                    hw.gpu_topology,
                    ApplyMode::Live,
                    &mut reports,
                );
                for rep in reports {
                    println!("Disabled stale dual-GPU env file: {}", rep.target);
                }
                println!("Re-login to your Wayland session for changes to take effect.");
            } else {
                println!(
                    "Detected stale dual-GPU env files from a previous Hybrid setup. Run `pwrctl wm-setup --clean` (or `pwrctl auto`) to disable them."
                );
            }
        }
        return Ok(());
    }

    if apply {
        for (path, content) in [(&target_path, WM_SETUP_ENV), (&dropin_path, UMBRIEL_DROPIN)] {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|source| PwrctlError::Io {
                    path: parent.to_path_buf(),
                    source,
                })?;
            }
            let dis = disabled_env_path(path);
            if dis.exists() && is_pwrctl_managed_file(&dis) {
                let _ = fs::remove_file(&dis);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn sync_wayland_env_reversibly_toggles_managed_files_and_ignores_custom() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_home = env::temp_dir().join(format!("pwrctl_wm_sync_{nanos}"));
        let [env_conf, umbriel_conf] = wm_setup_managed_paths(&tmp_home);
        fs::create_dir_all(env_conf.parent().unwrap()).unwrap();
        fs::create_dir_all(umbriel_conf.parent().unwrap()).unwrap();

        fs::write(&env_conf, WM_SETUP_ENV).unwrap();
        // Custom user file without WM_SETUP_MARKER must never be touched.
        fs::write(&umbriel_conf, "[Service]\nEnvironment=\"FOO=bar\"\n").unwrap();

        let mut rep_disable = Vec::new();
        sync_wayland_env_for_home(
            &tmp_home,
            GpuTopology::DiscreteOnly,
            ApplyMode::Live,
            &mut rep_disable,
        );
        assert_eq!(rep_disable.len(), 1);
        assert!(!env_conf.exists());
        assert!(disabled_env_path(&env_conf).exists());
        assert!(umbriel_conf.exists());
        assert!(!disabled_env_path(&umbriel_conf).exists());

        // Switching back to Hybrid restores the disabled file automatically.
        let mut rep_restore = Vec::new();
        sync_wayland_env_for_home(
            &tmp_home,
            GpuTopology::Hybrid,
            ApplyMode::Live,
            &mut rep_restore,
        );
        assert_eq!(rep_restore.len(), 1);
        assert!(env_conf.exists());
        assert!(!disabled_env_path(&env_conf).exists());

        let _ = fs::remove_dir_all(&tmp_home);
    }
}
