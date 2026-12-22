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
    elif pgrep -x Hyprland >/dev/null 2>&1 || pgrep -x hyprland >/dev/null 2>&1; then
        printf 'hyprland\n'
    elif pgrep -x sway >/dev/null 2>&1; then
        printf 'sway\n'
    elif pgrep -x mango >/dev/null 2>&1 || pgrep -x mangowc >/dev/null 2>&1; then
        printf 'mangowc\n'
    elif pgrep -x river >/dev/null 2>&1; then
        printf 'river\n'
    elif pgrep -x wayfire >/dev/null 2>&1; then
        printf 'wayfire\n'
    elif pgrep -x labwc >/dev/null 2>&1; then
        printf 'labwc\n'
    elif pgrep -x dwl >/dev/null 2>&1; then
        printf 'dwl\n'
    elif pgrep -x kwin_wayland >/dev/null 2>&1; then
        printf 'kde\n'
    elif pgrep -x gnome-shell >/dev/null 2>&1; then
        printf 'gnome\n'
    elif pgrep -x cosmic-comp >/dev/null 2>&1; then
        printf 'cosmic\n'
    elif command -v wlr-randr >/dev/null 2>&1 && wlr-randr >/dev/null 2>&1; then
        printf 'wlroots\n'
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
            umbriel|sway|swayfx|mangowc|river|wayfire|labwc|dwl|wlroots)
                if command -v wlr-randr >/dev/null 2>&1; then
                    wlr-randr --output "$out_name" --off || true
                elif [[ "$comp" == sway* ]] && command -v swaymsg >/dev/null 2>&1; then
                    swaymsg output "$out_name" disable >/dev/null 2>&1 || true
                fi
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
            cosmic)
                if command -v cosmic-randr >/dev/null 2>&1; then
                    cosmic-randr disable "$out_name" || true
                elif command -v wlr-randr >/dev/null 2>&1; then
                    wlr-randr --output "$out_name" --off || true
                fi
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
        umbriel|sway|swayfx|mangowc|river|wayfire|labwc|dwl|wlroots)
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
            elif [[ "$comp" == sway* ]] && command -v swaymsg >/dev/null 2>&1; then
                swaymsg output "$output" mode "--custom" "*@${hz}Hz" >/dev/null 2>&1 || true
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

clear_gpu_env() {
    if systemctl --user show-environment 2>/dev/null | grep -q '^MESA_VK_DEVICE_SELECT='; then
        set_gpu_env auto
    fi
}

set_desktop_animations() {
    local enabled="$1"
    if command -v gsettings >/dev/null 2>&1; then
        gsettings set org.gnome.desktop.interface enable-animations "$enabled" >/dev/null 2>&1 || true
    fi
}

set_effects() {
    local comp state
    comp="$(detect_compositor "${1:-auto}")"
    state="${2:-on}"

    case "$state" in
        on|off) ;;
        *)
            printf 'invalid visual effects state: %s (expected on or off)\n' "$state" >&2
            exit 2
            ;;
    esac

    case "$comp" in
        umbriel)
            if command -v umbriel >/dev/null 2>&1; then
                if [[ "$state" == "off" ]]; then
                    umbriel config set animation.enabled false >/dev/null 2>&1 || true
                    umbriel config set appearance.blur.enabled false >/dev/null 2>&1 || true
                    umbriel config set appearance.shadow.enabled false >/dev/null 2>&1 || true
                    set_desktop_animations false
                else
                    umbriel config unset animation.enabled >/dev/null 2>&1 || true
                    umbriel config unset appearance.blur.enabled >/dev/null 2>&1 || true
                    umbriel config unset appearance.shadow.enabled >/dev/null 2>&1 || true
                    set_desktop_animations true
                fi
                printf 'umbriel visual effects: %s\n' "$state"
            fi
            ;;
        niri)
            local niri_dir="${XDG_CONFIG_HOME:-$HOME/.config}/niri"
            local effects_file="${niri_dir}/pwrctl-effects.kdl"
            local main_cfg="${niri_dir}/config.kdl"
            mkdir -p "$niri_dir"

            if [[ -f "$main_cfg" ]] && ! grep -Fq 'pwrctl-effects.kdl' "$main_cfg"; then
                printf '\ninclude optional=true "./pwrctl-effects.kdl"\n' >> "$main_cfg"
            fi

            if [[ "$state" == "off" ]]; then
                cat > "$effects_file" <<'EOF'
// Managed by pwrctl (visual_effects = false: battery eco mode)
animations {
    off
}
layout {
    shadow {
        off
    }
}
blur {
    off
}
window-rule {
    opacity 1.0
    background-effect {
        blur false
        xray false
    }
}
layer-rule {
    background-effect {
        blur false
        xray false
    }
}
EOF
                set_desktop_animations false
            else
                cat > "$effects_file" <<'EOF'
// Managed by pwrctl (visual_effects = true: user defaults restored)
EOF
                set_desktop_animations true
            fi

            if [[ -z "${NIRI_SOCKET:-}" && -n "${XDG_RUNTIME_DIR:-}" ]]; then
                for sock in "${XDG_RUNTIME_DIR}"/niri.*.sock; do
                    if [[ -S "$sock" ]]; then
                        export NIRI_SOCKET="$sock"
                        break
                    fi
                done
            fi

            if command -v niri >/dev/null 2>&1 && [[ -n "${NIRI_SOCKET:-}" ]]; then
                niri msg action load-config-file >/dev/null 2>&1 || true
            fi
            printf 'niri visual effects: %s\n' "$state"
            ;;
        hyprland)
            if command -v hyprctl >/dev/null 2>&1; then
                if [[ "$state" == "off" ]]; then
                    hyprctl --batch "keyword animations:enabled 0; keyword decoration:blur:enabled 0; keyword decoration:shadow:enabled 0" >/dev/null 2>&1 || true
                    set_desktop_animations false
                else
                    hyprctl reload >/dev/null 2>&1 || true
                    set_desktop_animations true
                fi
                printf 'hyprland visual effects: %s\n' "$state"
            fi
            ;;
        sway|swayfx)
            if [[ -z "${SWAYSOCK:-}" && -n "${XDG_RUNTIME_DIR:-}" ]]; then
                for sock in "${XDG_RUNTIME_DIR}"/sway-ipc.*.sock; do
                    if [[ -S "$sock" ]]; then
                        export SWAYSOCK="$sock"
                        break
                    fi
                done
            fi
            if command -v swaymsg >/dev/null 2>&1; then
                if [[ "$state" == "off" ]]; then
                    swaymsg 'blur disable' >/dev/null 2>&1 || true
                    swaymsg 'shadows disable' >/dev/null 2>&1 || true
                    swaymsg 'dim_inactive 0.0' >/dev/null 2>&1 || true
                    swaymsg '[app_id=".*"] opacity 1.0' >/dev/null 2>&1 || true
                    swaymsg '[class=".*"] opacity 1.0' >/dev/null 2>&1 || true
                    set_desktop_animations false
                else
                    swaymsg reload >/dev/null 2>&1 || true
                    set_desktop_animations true
                fi
                printf '%s visual effects: %s\n' "$comp" "$state"
            fi
            ;;
        mangowc)
            local mango_dir="${XDG_CONFIG_HOME:-$HOME/.config}/mango"
            local effects_file="${mango_dir}/pwrctl-effects.conf"
            local main_cfg="${mango_dir}/config.conf"
            mkdir -p "$mango_dir"

            if [[ -f "$main_cfg" ]] && ! grep -Fq 'pwrctl-effects.conf' "$main_cfg"; then
                printf '\nsource=~/.config/mango/pwrctl-effects.conf\n' >> "$main_cfg"
            fi

            if [[ "$state" == "off" ]]; then
                cat > "$effects_file" <<'EOF'
# Managed by pwrctl (visual_effects = false: battery eco mode)
animations=0
blur=0
shadows=0
EOF
                set_desktop_animations false
            else
                cat > "$effects_file" <<'EOF'
# Managed by pwrctl (visual_effects = true: user defaults restored)
EOF
                set_desktop_animations true
            fi

            if command -v mmsg >/dev/null 2>&1; then
                mmsg -d reload_config >/dev/null 2>&1 || true
            fi
            printf 'mangowc visual effects: %s\n' "$state"
            ;;
        kde)
            if command -v kwriteconfig6 >/dev/null 2>&1; then
                if [[ "$state" == "off" ]]; then
                    kwriteconfig6 --file kdeglobals --group KDE --key AnimationDurationFactor 0 || true
                else
                    kwriteconfig6 --file kdeglobals --group KDE --key AnimationDurationFactor --delete || true
                fi
                command -v qdbus6 >/dev/null 2>&1 && qdbus6 org.kde.KWin /KWin reconfigure >/dev/null 2>&1 || true
                printf 'kde visual effects: %s\n' "$state"
            fi
            ;;
        gnome|cosmic|river|wayfire|labwc|dwl|wlroots)
            if [[ "$state" == "off" ]]; then
                set_desktop_animations false
            else
                set_desktop_animations true
            fi
            printf '%s visual effects (toolkit animations): %s\n' "$comp" "$state"
            ;;
        *)
            printf 'visual effects toggle not supported for compositor: %s\n' "$comp"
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
    clear-gpu-env)
        clear_gpu_env
        ;;
    set-effects)
        set_effects "$@"
        ;;
    notify)
        send_notify "$@"
        ;;
    *)
        printf 'usage: %s {detach-dgpu-outputs|set-refresh|set-gpu-env|clear-gpu-env|set-effects|notify} ...\n' "$0" >&2
        exit 2
        ;;
esac
