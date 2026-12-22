# pwrctl

A simple power profile manager for linux.

Supports `amd-pstate`/`ryzenadj` and `intel_pstate`/RAPL, hybrid NVIDIA/AMD dGPU RTD3 (`D3cold`)

## Features
- **[Experimental]** Hardware auto-detection (`pwrctl hw-info`)
- Automatic switching (`[[triggers]]`) via `udev` AC/battery events and a 30s `systemd` timer (`battery_below`, `battery_above`, `temp_above_c`).
- **[Experimental]** Workload detection: holds `ac-performance` (with cooldown) when Steam/Proton/Wine games, `obs`/`blender`/`gamescope`, or heavy dGPU load are active.
- Pins compositors (`umbriel`, `niri`, `Hyprland`, `sway`, `KDE`) to `/dev/dri/igpu` on Hybrid dual-GPU setups and automatically disables/restores iGPU pinning on single-GPU (`discrete-only` / `UMA-only`) or BIOS MUX switches so Wayland sessions never crash.
- Own Noctalia v5 plugin

## Installation
```bash
cargo build --release
sudo ./install.sh
```

## Usage
```bash
pwrctl hw-info                     # Detected hardware & GPU topology summary
pwrctl status                      # Live power, thermal, CPU, and GPU telemetry
pwrctl watch                       # Live terminal monitor
pwrctl doctor                      # Check D3cold blockers, single-GPU session safety, and conflicting services
pwrctl list                        # List profile files and triggers
pwrctl apply ultra-eco             # Apply profile
pwrctl apply ultra-eco --force     # Freeze dGPU (Hybrid dual-GPU only; safely skipped on single-GPU)
pwrctl init-config                 # Interactive setup (arrow-key refresh rate picker)
pwrctl init-config --auto-refresh  # Non-interactive setup using detected min/max Hz (-y)
pwrctl wm-setup --apply            # Configure iGPU-first Wayland environment (Hybrid dual-GPU only)
pwrctl wm-setup --clean            # Remove pwrctl-managed Wayland iGPU pinning files
```

- TOML configuration locations:
  1. `/etc/pwrctl/profiles.toml` (system-wide)
  2. `~/.config/pwrctl/profiles.toml` (primary user profiles)
  3. `~/.config/pwrctl/*.toml` and `~/.config/pwrctl/profiles.d/*.toml` (isolated per-file groups applied via `pwrctl apply <file>:<profile>`)
