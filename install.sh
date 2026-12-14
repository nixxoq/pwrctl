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

IGPU_PCI=""
HAS_NVIDIA=0
for dev in /sys/bus/pci/devices/*; do
    cls="$(cat "$dev/class" 2>/dev/null || true)"
    [[ "$cls" == 0x0300* || "$cls" == 0x0302* ]] || continue
    vendor="$(cat "$dev/vendor" 2>/dev/null || true)"
    [[ "$vendor" == "0x10de" ]] && HAS_NVIDIA=1
    if [[ "$(cat "$dev/boot_vga" 2>/dev/null || true)" == "1" ]] || [[ -z "$IGPU_PCI" && "$vendor" != "0x10de" ]]; then
        IGPU_PCI="$(basename "$dev")"
    fi
done

{
    if [[ "$HAS_NVIDIA" -eq 1 ]]; then
        cat <<'EOF'
ACTION=="bind", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x030000", TEST=="power/control", ATTR{power/control}="auto"
ACTION=="bind", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x030200", TEST=="power/control", ATTR{power/control}="auto"
ACTION=="bind", SUBSYSTEM=="pci", ATTR{vendor}=="0x10de", ATTR{class}=="0x040300", TEST=="power/control", ATTR{power/control}="auto"
EOF
    fi
    if [[ -n "$IGPU_PCI" ]]; then
        printf 'SUBSYSTEM=="drm", KERNEL=="card[0-9]*", KERNELS=="%s", SYMLINK+="dri/igpu"\n' "$IGPU_PCI"
    fi
    printf 'ACTION=="change", SUBSYSTEM=="power_supply", ATTR{type}=="Mains", RUN+="/usr/bin/systemctl start --no-block pwrctl-auto.service"\n'
} > /etc/udev/rules.d/80-pwrctl.rules
chmod 644 /etc/udev/rules.d/80-pwrctl.rules

if [[ "$HAS_NVIDIA" -eq 1 ]]; then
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

systemctl disable --now tlp.service nvidia-persistenced.service 2>/dev/null || true
systemctl mask --now power-profiles-daemon.service 2>/dev/null || true

udevadm control --reload-rules
udevadm trigger --subsystem-match=drm || true
systemctl daemon-reload
systemctl enable --now pwrctl-auto.timer
systemctl enable pwrctl-auto.service

printf '\nInstalled pwrctl successfully.\n'
/usr/local/bin/pwrctl hw-info
