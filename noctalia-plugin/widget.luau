local PANEL_ID = "local/pwrctl:panel"
local ICON_SIZE = 15

local function modeLabel(mode)
    if mode == "auto" then
        return noctalia.tr("modes.auto")
    elseif mode == "silent" then
        return noctalia.tr("modes.silent")
    elseif mode == "normal" then
        return noctalia.tr("modes.normal")
    elseif mode == "performance" then
        return noctalia.tr("modes.performance")
    elseif mode == "custom" then
        return noctalia.tr("modes.custom")
    end
    return tostring(mode or "-")
end

local function pickGlyph(st, fan)
    if fan and (fan.safety_override or (fan.cpu_temp_c and fan.cpu_temp_c >= 85)) then
        return "flame", "error"
    end
    if not st then
        return "bolt", "on_surface_variant"
    end
    if st.active_workload then
        return "device-gamepad-2", "tertiary"
    end
    local prof = st.active_profile
    local sub = prof and (prof:match(":(.+)$") or prof) or nil
    if sub == "ultra-eco" then
        return "leaf", "primary"
    elseif sub == "ac-performance" then
        return "flame", "warning"
    end
    return "bolt", "primary"
end

local function displayWatts(st)
    if not st then
        return nil, "on_surface_variant"
    end
    local w = nil
    if st.ac_online == false and st.battery_power_w then
        w = st.battery_power_w
    elseif st.apu_power_w then
        w = st.apu_power_w
    end
    if not w then
        return nil, "on_surface_variant"
    end
    local color = "on_surface"
    if w >= 40 then
        color = "error"
    elseif w >= 22 then
        color = "warning"
    elseif w <= 11 then
        color = "primary"
    end
    return string.format("%.0fW", w), color
end

local function shortProfileLabel(prof)
    local sub = prof and (prof:match(":(.+)$") or prof) or nil
    if sub == "ultra-eco" then
        return "ECO+"
    elseif sub == "eco-work" then
        return "ECO"
    elseif sub == "ac-performance" then
        return "PERF"
    end
    return sub or "pwr"
end

local function buildTooltip(st, fan)
    if not st then
        return noctalia.tr("widget.loading")
    end
    local na = noctalia.tr("common.na")
    local batStr = if st.battery_capacity_pct
        then string.format("%d%% (%s)", st.battery_capacity_pct, tostring(st.battery_status or "?"))
        else na
    if st.battery_power_w and st.ac_online == false then
        batStr = string.format("%s · %.1fW", batStr, st.battery_power_w)
    end
    local isHybrid = if st.is_hybrid ~= nil then st.is_hybrid == true else (st.has_dgpu ~= false)
    local dgpuStr
    if isHybrid then
        dgpuStr = string.format(
            "%s (%s)",
            tostring(st.dgpu_power_state or "?"),
            tostring(st.dgpu_runtime_status or "?")
        )
        if st.dgpu_smi_power_w then
            dgpuStr = string.format("%s · %.1fW", dgpuStr, st.dgpu_smi_power_w)
        end
    else
        dgpuStr = if st.dgpu_smi_power_w
            then string.format("%.1fW (%s)", st.dgpu_smi_power_w, tostring(st.dgpu_smi_pstate or "?"))
            else noctalia.tr("panel.dgpu_primary_active")
    end
    local pkgKey = if st.cpu_vendor == "Intel"
        then noctalia.tr("widget.tooltip_cpu_pkg")
        else noctalia.tr("widget.tooltip_apu_pkg")
    local rows = {
        {
            key = noctalia.tr("widget.tooltip_profile"),
            value = string.format("%s (%s)", tostring(st.active_profile or "none"), tostring(st.profile_source or "-")),
        },
        {
            key = noctalia.tr("widget.tooltip_power"),
            value = if st.ac_online then noctalia.tr("common.ac") else noctalia.tr("common.battery"),
        },
        { key = noctalia.tr("widget.tooltip_battery"), value = batStr },
        { key = pkgKey, value = if st.apu_power_w then string.format("%.1f W", st.apu_power_w) else na },
        { key = noctalia.tr("widget.tooltip_temp"), value = if st.cpu_temp_c then string.format("%.1f °C", st.cpu_temp_c) else na },
    }
    if fan then
        local turboTxt = if fan.turbo_enabled then noctalia.tr("common.on") else noctalia.tr("common.off")
        local fanModeTxt = if fan.mode == "auto" and fan.effective_preset
            then noctalia.tr("widget.tooltip_mode_auto", { preset = modeLabel(fan.effective_preset) })
            else modeLabel(fan.mode)
        table.insert(rows, { key = noctalia.tr("widget.tooltip_turbo"), value = turboTxt })
        table.insert(rows, {
            key = noctalia.tr("widget.tooltip_fan"),
            value = string.format("%s · %d%%", fanModeTxt, fan.target_speed_pct or 0),
        })
    end
    if st.has_dgpu ~= false then
        table.insert(rows, { key = tostring(st.dgpu_name or "dGPU"), value = dgpuStr })
    end
    if st.fan1_rpm or st.fan2_rpm then
        table.insert(rows, {
            key = noctalia.tr("widget.tooltip_rpm"),
            value = string.format("%s / %s RPM", tostring(st.fan1_rpm or "?"), tostring(st.fan2_rpm or "?")),
        })
    end
    if st.visual_effects ~= nil then
        table.insert(rows, {
            key = noctalia.tr("widget.tooltip_fx"),
            value = if st.visual_effects then noctalia.tr("common.on") else noctalia.tr("common.off"),
        })
    end
    if st.active_workload then
        table.insert(rows, { key = noctalia.tr("widget.tooltip_workload"), value = tostring(st.active_workload) })
    end
    return rows
end

local function isShowLabel()
    local override = noctalia.state.get("bar_show_label")
    if override ~= nil then
        return override == true
    end
    return noctalia.getConfig("show_label") ~= false
end

local function render()
    local st = noctalia.state.get("status")
    local fan = noctalia.state.get("fan_status")
    local showLabel = isShowLabel()
    local vertical = barWidget.isVertical()
    local glyph, glyphColor = pickGlyph(st, fan)
    local watts, wattsColor = displayWatts(st)
    local nodes = {
        ui.glyph({ name = glyph, size = ICON_SIZE, color = glyphColor }),
    }
    if showLabel then
        if watts then
            table.insert(nodes, ui.label({
                text = watts,
                fontSize = 12,
                fontWeight = "semibold",
                color = wattsColor,
            }))
        elseif not vertical then
            table.insert(nodes, ui.label({
                text = shortProfileLabel(st and st.active_profile),
                fontSize = 12,
                fontWeight = "medium",
                color = "on_surface_variant",
            }))
        end
    end

    local container = if vertical then ui.column else ui.row
    barWidget.render(container({ gap = 4, align = "center" }, nodes))
    barWidget.setTooltip(buildTooltip(st, fan))
end

noctalia.state.watch("status", render)
noctalia.state.watch("fan_status", render)
noctalia.state.watch("bar_show_label", render)

function onConfigChanged()
    noctalia.state.set("bar_show_label", noctalia.getConfig("show_label") ~= false)
    render()
end

function update()
    render()
end

function onClick()
    noctalia.togglePanel(PANEL_ID)
end

noctalia.state.set("bar_show_label", noctalia.getConfig("show_label") ~= false)
render()
