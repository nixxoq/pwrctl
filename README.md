# pwrctl

Linux laptop power profile manager written in Rust. Supports `amd-pstate`/`ryzenadj` and `intel_pstate`/RAPL, hybrid NVIDIA/AMD dGPU RTD3 (`D3cold`), Wayland compositor hooks, and a Noctalia v5 bar/panel plugin.

## Features
- Hardware auto-detection (`pwrctl hw-info`): CPU vendor/frequency bounds, iGPU/dGPU PCI & DRM topology, `Mains`/`Battery` supplies, `hwmon` sensors, Wi-Fi stability guards (`mt7921e`/`mt7925e`), and internal display EDID refresh rates.
- Layered TOML configuration:
  1. Built-in adaptive defaults (`ultra-eco`, `eco-work`, `ac-performance`)
  2. `/etc/pwrctl/profiles.toml` (system-wide)
  3. `~/.config/pwrctl/profiles.toml` (primary user profiles)
  4. `~/.config/pwrctl/*.toml` and `~/.config/pwrctl/profiles.d/*.toml` (isolated per-file groups applied via `pwrctl apply <file>:<profile>`)
- Automatic switching (`[[triggers]]`) via `udev` AC/battery events and a 30s `systemd` timer (`battery_below`, `battery_above`, `temp_above_c`).
- Workload detection: holds `ac-performance` (with cooldown) when Steam/Proton/Wine games, `obs`/`blender`/`gamescope`, or heavy dGPU load are active.
- dGPU sleep (`--force`): detaches dGPU outputs via WM hooks, terminates non-protected processes holding the dGPU (leaving compositors, `systemd-logind`, and `uid < 1000` untouched), and optionally removes/rescans the PCI device.
- Wayland WM setup (`pwrctl wm-setup --apply`): pins compositors (`umbriel`, `niri`, `Hyprland`, `sway`, `KDE`) to `/dev/dri/igpu` and toggles `MESA_VK_DEVICE_SELECT` on battery vs AC.

## Installation
```bash
cargo build --release
sudo ./install.sh
```

## Usage
```bash
pwrctl hw-info                     # Detected hardware summary
pwrctl status                      # Live power, thermal, CPU, and dGPU telemetry
pwrctl watch                       # Live terminal monitor
pwrctl doctor                      # Check D3cold blockers and conflicting services
pwrctl list                        # List profile files and triggers
pwrctl apply ultra-eco             # Apply profile
pwrctl apply ultra-eco --force     # Freeze dGPU (kill non-protected GPU holders)
pwrctl init-config                 # Interactive setup (arrow-key refresh rate picker)
pwrctl init-config --auto-refresh  # Non-interactive setup using detected min/max Hz (-y)
pwrctl wm-setup --apply            # Configure iGPU-first Wayland environment
```
