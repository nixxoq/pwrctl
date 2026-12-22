#!/usr/bin/env bash
set -euo pipefail

if [[ "${EUID}" -ne 0 ]]; then
    printf 'Please run as root: sudo %s\n' "$0" >&2
    exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET_USER="${SUDO_USER:-${USER}}"
TARGET_HOME="$(getent passwd "$TARGET_USER" | cut -d: -f6 || true)"

if [[ ! -x "${SCRIPT_DIR}/target/release/pwrctl" ]]; then
    if command -v cargo >/dev/null 2>&1; then
        printf 'Building pwrctl release binary...\n'
        (cd "$SCRIPT_DIR" && cargo build --release)
    else
        printf 'error: target/release/pwrctl not found and cargo is unavailable\n' >&2
        exit 1
    fi
fi

install -Dm755 "${SCRIPT_DIR}/target/release/pwrctl" /usr/local/bin/pwrctl
install -Dm755 "${SCRIPT_DIR}/system/wm-hook.sh" /usr/local/lib/pwrctl/wm-hook.sh
install -Dm644 "${SCRIPT_DIR}/system/pwrctl-auto.service" /etc/systemd/system/pwrctl-auto.service
install -Dm644 "${SCRIPT_DIR}/system/pwrctl-auto.timer" /etc/systemd/system/pwrctl-auto.timer

GPU_COUNT=0
IGPU_PCI=""
DGPU_HAS_PRIMARY_DISPLAY=0
IGPU_HAS_CONNECTED=0
HAS_NVIDIA=0
for dev in /sys/bus/pci/devices/*; do
    cls="$(cat "$dev/class" 2>/dev/null || true)"
    [[ "$cls" == 0x0300* || "$cls" == 0x0302* ]] || continue
    GPU_COUNT=$((GPU_COUNT + 1))
    bdf="$(basename "$dev")"
    vendor="$(cat "$dev/vendor" 2>/dev/null || true)"
    boot_vga="$(cat "$dev/boot_vga" 2>/dev/null || true)"
    card_name=""
    if [[ -d "$dev/drm" ]]; then
        for entry in "$dev/drm"/card[0-9]*; do
            [[ -e "$entry" ]] || continue
            base="$(basename "$entry")"
            [[ "$base" == *-* ]] && continue
            card_name="$base"
            break
        done
    fi
    card_connected=0
    card_internal=0
    if [[ -n "$card_name" ]]; then
        for status_file in "/sys/class/drm/${card_name}"-*/status; do
            [[ -f "$status_file" ]] || continue
            st="$(cat "$status_file" 2>/dev/null || true)"
            if [[ "$st" == "connected" ]]; then
                card_connected=1
                cname="$(basename "$(dirname "$status_file")")"
                if [[ "$cname" == *-eDP-* || "$cname" == *-LVDS-* ]]; then
                    card_internal=1
                fi
            fi
        done
    fi
    if [[ "$vendor" == "0x10de" ]]; then
        HAS_NVIDIA=1
        if [[ "$card_internal" -eq 1 || "$card_connected" -eq 1 || "$boot_vga" == "1" ]]; then
            DGPU_HAS_PRIMARY_DISPLAY=1
        fi
    else
        if [[ -z "$IGPU_PCI" || "$card_internal" -eq 1 || "$boot_vga" == "1" ]]; then
            IGPU_PCI="$bdf"
        fi
        if [[ "$card_connected" -eq 1 || "$card_internal" -eq 1 ]]; then
            IGPU_HAS_CONNECTED=1
        fi
    fi
done

IS_HYBRID=0
if [[ "$GPU_COUNT" -ge 2 && -n "$IGPU_PCI" ]]; then
    if [[ "$IGPU_HAS_CONNECTED" -eq 1 || "$DGPU_HAS_PRIMARY_DISPLAY" -eq 0 ]]; then
        IS_HYBRID=1
    fi
fi

{
    if [[ "$IS_HYBRID" -eq 1 && "$HAS_NVIDIA" -eq 1 ]]; then
        cat <<'EOF'
ACTION=="bind", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x030000", TEST=="power/control", ATTR{power/control}="auto"
ACTION=="bind", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x030200", TEST=="power/control", ATTR{power/control}="auto"
ACTION=="bind", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x040300", TEST=="power/control", ATTR{power/control}="auto"
EOF
    fi
    if [[ "$IS_HYBRID" -eq 1 && -n "$IGPU_PCI" ]]; then
        printf 'SUBSYSTEM=="drm", KERNEL=="card[0-9]*", KERNELS=="%s", SYMLINK+="dri/igpu"\n' "$IGPU_PCI"
    fi
    printf 'ACTION=="change", SUBSYSTEM=="power_supply", ATTR{type}=="Mains", RUN+="/usr/bin/systemctl start --no-block pwrctl-auto.service"\n'
} > /etc/udev/rules.d/80-pwrctl.rules
chmod 644 /etc/udev/rules.d/80-pwrctl.rules

if [[ "$IS_HYBRID" -eq 1 && "$HAS_NVIDIA" -eq 1 ]]; then
    install -Dm644 "${SCRIPT_DIR}/system/99-pwrctl-nvidia.conf" /etc/modprobe.d/99-pwrctl-nvidia.conf
fi

if [[ -n "$TARGET_USER" && "$TARGET_USER" != "root" ]]; then
    TMP_SUDOERS="$(mktemp)"
    printf '%s ALL=(root) NOPASSWD: /usr/local/bin/pwrctl\n' "$TARGET_USER" > "$TMP_SUDOERS"
    visudo -cf "$TMP_SUDOERS"
    install -Dm440 "$TMP_SUDOERS" /etc/sudoers.d/pwrctl
    rm -f "$TMP_SUDOERS"
fi

if [[ ! -f /etc/pwrctl/profiles.toml ]]; then
    /usr/local/bin/pwrctl init-config --system --auto-refresh
fi

if [[ -n "$TARGET_USER" && "$TARGET_USER" != "root" && -n "$TARGET_HOME" ]]; then
    if [[ ! -f "${TARGET_HOME}/.config/pwrctl/profiles.toml" ]]; then
        runuser -u "$TARGET_USER" -- /usr/local/bin/pwrctl init-config --auto-refresh
    fi
    if command -v noctalia >/dev/null 2>&1; then
        NOCTALIA_DIR="${TARGET_HOME}/.local/share/noctalia/plugins/pwrctl"
        mkdir -p "$NOCTALIA_DIR"
        cp -a "${SCRIPT_DIR}/noctalia-plugin/." "$NOCTALIA_DIR/"
        chown -R "${TARGET_USER}:${TARGET_USER}" "${TARGET_HOME}/.local/share/noctalia/plugins/pwrctl"
    fi
fi

if [[ "$IS_HYBRID" -eq 1 ]]; then
    systemctl disable --now tlp.service nvidia-persistenced.service 2>/dev/null || true
else
    systemctl disable --now tlp.service 2>/dev/null || true
fi
systemctl mask --now power-profiles-daemon.service 2>/dev/null || true

udevadm control --reload-rules
udevadm trigger --subsystem-match=drm || true
systemctl daemon-reload
systemctl enable --now pwrctl-auto.timer
systemctl enable pwrctl-auto.service

printf '\nInstalled pwrctl successfully.\n'
/usr/local/bin/pwrctl hw-info
