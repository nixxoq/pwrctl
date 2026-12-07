#!/usr/bin/env bash
set -euo pipefail

cmd="${1:-}"
shift || true

detect_compositor() {
    local requested="${1:-auto}"
    if [[ "$requested" != "auto" && -n "$requested" ]]; then
        printf '%s\n' "$requested"
        return 0
    fi
    if pgrep -x umbriel >/dev/null 2>&1; then
        printf 'umbriel\n'
    elif pgrep -x niri >/dev/null 2>&1; then
        printf 'niri\n'
    elif pgrep -x Hyprland >/dev/null 2>&1; then
        printf 'hyprland\n'
    elif pgrep -x sway >/dev/null 2>&1; then
        printf 'sway\n'
    elif pgrep -x kwin_wayland >/dev/null 2>&1; then
        printf 'kde\n'
    else
        printf 'unknown\n'
    fi
}

detach_dgpu_outputs() {
    local comp dgpu_card
    comp="$(detect_compositor "${1:-auto}")"
    dgpu_card="${2:-}"
    if [[ -z "$dgpu_card" ]]; then
        printf 'no dGPU DRM card specified\n'
        return 0
    fi
    local found=0
    for status_file in "/sys/class/drm/${dgpu_card}"-*/status; do
        [[ -f "$status_file" ]] || continue
        if [[ "$(cat "$status_file" 2>/dev/null || true)" != "connected" ]]; then
            continue
        fi
        local dir_name out_name
        dir_name="$(basename "$(dirname "$status_file")")"
        out_name="${dir_name#${dgpu_card}-}"
        found=1
        case "$comp" in
            umbriel|sway)
                command -v wlr-randr >/dev/null 2>&1 && wlr-randr --output "$out_name" --off || true
                ;;
            niri)
                command -v niri >/dev/null 2>&1 && niri msg output "$out_name" off || true
                ;;
            hyprland)
                command -v hyprctl >/dev/null 2>&1 && hyprctl keyword monitor "$out_name,disable" || true
                ;;
            kde)
                command -v kscreen-doctor >/dev/null 2>&1 && kscreen-doctor "output.$out_name.disable" || true
                ;;
        esac
    done
    if [[ "$found" -eq 0 ]]; then
        printf 'no connected %s outputs\n' "$dgpu_card"
    fi
}

set_refresh() {
    local comp output hz
    comp="$(detect_compositor "${1:-auto}")"
    output="${2:-eDP-1}"
    hz="${3:-60}"

    case "$comp" in
        umbriel|sway)
            if command -v wlr-randr >/dev/null 2>&1; then
                local mode
                mode="$(wlr-randr | awk -v out="$output" -v target="$hz" '
                    $0 ~ "^"out" " { in_out=1; next }
                    in_out && /^[^ ]/ { in_out=0 }
                    in_out && $0 ~ /px,/ {
                        split($0, a, " ")
                        res=a[1]
                        for (i=1; i<=NF; i++) {
                            if ($i == "Hz") {
                                freq=$(i-1) + 0
                                diff = (freq > target) ? (freq - target) : (target - freq)
                                if (diff <= 2.5) {
                                    print res "@" $(i-1) "Hz"
                                    exit
                                }
                            }
                        }
                    }
                ')"
                if [[ -n "$mode" ]]; then
                    wlr-randr --output "$output" --mode "$mode"
                    printf 'set %s mode %s\n' "$output" "$mode"
                else
                    printf 'no mode near %sHz for %s\n' "$hz" "$output"
                fi
            fi
            ;;
        niri)
            if command -v niri >/dev/null 2>&1; then
                local mode
                mode="$(niri msg outputs 2>/dev/null | awk -v out="$output" -v target="$hz" '
                    $0 ~ "^Output .*" out "\\)" { in_out=1; in_modes=0; next }
                    in_out && /^Output / { in_out=0; in_modes=0 }
                    in_out && /Available modes:/ { in_modes=1; next }
                    in_out && in_modes && /^[[:space:]]+[0-9]+x[0-9]+@[0-9]+/ {
                        gsub(/^[[:space:]]+/, "")
                        split($1, parts, "@")
                        res=parts[1]
                        freq=parts[2] + 0
                        diff = (freq > target) ? (freq - target) : (target - freq)
                        if (diff <= 2.5) {
                            print res "@" parts[2]
                            exit
                        }
                    }
                ')"
                if [[ -n "$mode" ]]; then
                    niri msg output "$output" mode "$mode" || true
                    printf 'set %s mode %s\n' "$output" "$mode"
                else
                    printf 'no niri mode near %sHz for %s\n' "$hz" "$output"
                fi
            fi
            ;;
        hyprland)
            if command -v hyprctl >/dev/null 2>&1; then
                hyprctl keyword monitor "$output,preferred@${hz},auto,auto" || true
            fi
            ;;
        kde)
            if command -v kscreen-doctor >/dev/null 2>&1; then
                kscreen-doctor "output.$output.mode.${hz}" || true
            fi
            ;;
    esac
}

send_notify() {
    local title="${1:-pwrctl}"
    local body="${2:-}"
    if command -v notify-send >/dev/null 2>&1; then
        notify-send -a pwrctl -u low -t 3000 \
            -h string:x-canonical-private-synchronous:pwrctl \
            "$title" "$body" || true
    fi
}

set_gpu_env() {
    local mode="${1:-auto}"
    local vk_id="${2:-}"
    case "$mode" in
        igpu)
            if [[ -z "$vk_id" ]]; then
                printf 'no igpu vulkan id provided\n'
                return 0
            fi
            systemctl --user set-environment "MESA_VK_DEVICE_SELECT=${vk_id}!" || true
            if command -v dbus-update-activation-environment >/dev/null 2>&1; then
                dbus-update-activation-environment "MESA_VK_DEVICE_SELECT=${vk_id}!" || true
            fi
            printf 'MESA_VK_DEVICE_SELECT=%s!\n' "$vk_id"
            ;;
        auto)
            if command -v dbus-update-activation-environment >/dev/null 2>&1; then
                dbus-update-activation-environment MESA_VK_DEVICE_SELECT= || true
            fi
            systemctl --user unset-environment MESA_VK_DEVICE_SELECT || true
            printf 'MESA_VK_DEVICE_SELECT unset (auto)\n'
            ;;
        *)
            printf 'invalid gpu_env mode: %s\n' "$mode" >&2
            exit 2
            ;;
    esac
}

case "$cmd" in
    detach-dgpu-outputs)
        detach_dgpu_outputs "$@"
        ;;
    set-refresh)
        set_refresh "$@"
        ;;
    set-gpu-env)
        set_gpu_env "$@"
        ;;
    notify)
        send_notify "$@"
        ;;
    *)
        printf 'usage: %s {detach-dgpu-outputs|set-refresh|set-gpu-env|notify} ...\n' "$0" >&2
        exit 2
        ;;
esac
