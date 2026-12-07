# pwrctl

A simple power profile manager for linux.

Supports `amd-pstate`/`ryzenadj` and `intel_pstate`/RAPL, hybrid NVIDIA/AMD dGPU RTD3 (`D3cold`)

## Features
- **[Experimental]** Hardware auto-detection (`pwrctl hw-info`)
- Automatic switching (`[[triggers]]`) via `udev` AC/battery events and a 30s `systemd` timer (`battery_below`, `battery_above`, `temp_above_c`).
- **[Experimental]** Workload detection: holds `ac-performance` (with cooldown) when Steam/Proton/Wine games, `obs`/`blender`/`gamescope`, or heavy dGPU load are active.
- Pins compositors (`umbriel`, `niri`, `Hyprland`, `sway`, `KDE`) to `/dev/dri/igpu` and toggles `MESA_VK_DEVICE_SELECT` on battery vs AC.
- Own Noctalia v5 plugin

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

- TOML configuration locations:
  1. `/etc/pwrctl/profiles.toml` (system-wide)
  2. `~/.config/pwrctl/profiles.toml` (primary user profiles)
  3. `~/.config/pwrctl/*.toml` and `~/.config/pwrctl/profiles.d/*.toml` (isolated per-file groups applied via `pwrctl apply <file>:<profile>`)
