local PWRCTL = "/usr/local/bin/pwrctl"

local CARD_FILL = "surface_container/0.45"
local TRACK = "on_surface/0.10"
local DIVIDER = "outline_variant/0.25"

local DEFAULT_GROUPS = {
    {
        id = "profiles",
        label = "profiles.toml",
        profiles = {
            { name = "ultra-eco", target = "ultra-eco", description = "Maximum battery life" },
            { name = "eco-work", target = "eco-work", description = "Balanced battery (BAT default)" },
            { name = "ac-performance", target = "ac-performance", description = "Full AC power (AC default)" },
        },
    },
}

local busy = false
local lastError = nil
local expandedGroupId = nil
local userToggled = false
local render

local function requestRefresh()
    noctalia.state.set("refresh_req", os.time() + math.random())
end

local function runAction(args, label)
    if busy then
        return
    end
    busy = true
    lastError = nil
    render()
    noctalia.runAsync(args, function(res)
        busy = false
        if res.exitCode == 0 then
            requestRefresh()
        else
            lastError = string.format("%s failed (exit %d)", label, res.exitCode or -1)
        end
        render()
    end)
end

local function caption(text, color)
    return ui.label({ text = text, fontSize = 11, color = color or "on_surface_variant", maxLines = 1 })
end

local function factRow(key, label, value, valueColor)
    return ui.row({ align = "center", gap = 8, key = key }, {
        ui.label({ text = label, fontSize = 11, color = "on_surface_variant", flexGrow = 1, maxLines = 1 }),
        ui.label({ text = value, fontSize = 11, fontWeight = "medium", color = valueColor or "on_surface", maxLines = 1 }),
    })
end

local function meterBlock(key, label, valueText, ratio, fillColor, subLeft, subRight)
    local clamped = math.max(0, math.min(1, ratio or 0))
    return ui.column({ gap = 5, key = key }, {
        ui.row({ align = "center", gap = 8 }, {
            ui.label({ text = label, fontSize = 13, color = "on_surface", flexGrow = 1, maxLines = 1 }),
            ui.label({ text = valueText, fontSize = 13, fontWeight = "semibold", color = fillColor }),
        }),
        ui.progress({
            progress = clamped,
            height = 8,
            radius = 4,
            fill = fillColor,
            track = TRACK,
        }),
        ui.row({ align = "center", gap = 8 }, {
            ui.label({ text = subLeft or "", fontSize = 11, color = "on_surface_variant", flexGrow = 1, maxLines = 1 }),
            ui.label({ text = subRight or "", fontSize = 11, color = "on_surface_variant", maxLines = 1 }),
        }),
    })
end

local function profileIcon(name)
    local sub = name:match(":(.+)$") or name
    if sub == "ultra-eco" then
        return "leaf"
    elseif sub == "ac-performance" then
        return "flame"
    end
    return "bolt"
end

local function findActiveGroupId(groups, current)
    for _, g in ipairs(groups) do
        for _, p in ipairs(g.profiles or {}) do
            if p.target == current then
                return g.id
            end
        end
    end
    return groups[1] and groups[1].id or nil
end

local function buildTelemetryCard(st)
    if not st then
        return ui.column({ gap = 8, padding = 14, radius = 12, fill = CARD_FILL }, {
            ui.label({ text = "Waiting for pwrctl telemetry...", fontSize = 12, color = "on_surface_variant" }),
        })
    end

    local isAc = st.ac_online == true
    local powerVal = if isAc then (st.apu_power_w or 0) else (st.battery_power_w or st.apu_power_w or 0)
    local powerMax = if isAc then 65.0 else 35.0
    local powerColor = if powerVal >= (powerMax * 0.75)
        then "error"
        elseif powerVal >= (powerMax * 0.45) then "warning"
        else "primary"
    local powerLabel = if isAc then "APU Package" else "Battery Draw"
    local batLeft = if st.battery_capacity_pct
        then string.format("Battery %d%% · %s", st.battery_capacity_pct, tostring(st.battery_status or "?"))
        else "Battery N/A"
    local batRight = if st.battery_remaining_hours
        then string.format("~%.1fh left", st.battery_remaining_hours)
        elseif st.apu_power_w and not isAc then string.format("APU %.1fW", st.apu_power_w)
        else tostring(st.platform_profile or "")

    local temp = st.cpu_temp_c or 0
    local tempColor = if temp >= 85 then "error" elseif temp >= 70 then "warning" else "primary"
    local cpuSubLeft = string.format(
        "%s · boost %s · %s",
        tostring(st.cpu_epp or "?"),
        if st.cpu_boost then "on" else "off",
        if st.cpu_avg_cur_mhz then string.format("%.0f MHz", st.cpu_avg_cur_mhz) else "?"
    )
    local cpuSubRight = if st.fan1_rpm or st.fan2_rpm
        then string.format("%s/%s RPM", tostring(st.fan1_rpm or "?"), tostring(st.fan2_rpm or "?"))
        else ""

    local dgpuState = tostring(st.dgpu_power_state or "?")
    local dgpuRt = tostring(st.dgpu_runtime_status or "?")
    local dgpuVal = if dgpuRt == "suspended"
        then "D3cold · 0.00 W (sleeping)"
        elseif st.dgpu_smi_power_w then string.format("%s · %.2f W (%s)", dgpuState, st.dgpu_smi_power_w, tostring(st.dgpu_smi_pstate or "?"))
        elseif dgpuRt == "active" then string.format("%s · idling → D3cold", dgpuState)
        else string.format("%s (%s)", dgpuState, dgpuRt)
    local dgpuColor = if dgpuRt == "suspended" then "primary" else "warning"

    local facts = {}
    if st.has_dgpu ~= false then
        table.insert(facts, factRow("dgpu", tostring(st.dgpu_name or "dGPU"), dgpuVal, dgpuColor))
    end
    table.insert(facts, factRow("plat", "Platform / ASPM", string.format("%s · %s", tostring(st.platform_profile or "?"), tostring(st.pcie_aspm or "?")), "on_surface"))
    if st.active_workload then
        table.insert(facts, factRow("wl", "Active Workload", tostring(st.active_workload), "tertiary"))
    end

    return ui.column({ gap = 12, padding = 14, radius = 12, fill = CARD_FILL }, {
        meterBlock(
            "power",
            powerLabel,
            string.format("%.1f W", powerVal),
            powerVal / powerMax,
            powerColor,
            batLeft,
            batRight
        ),
        meterBlock(
            "thermal",
            "CPU Thermal",
            string.format("%.1f °C", temp),
            temp / 100.0,
            tempColor,
            cpuSubLeft,
            cpuSubRight
        ),
        ui.separator({ color = DIVIDER }),
        ui.column({ gap = 4 }, facts),
    })
end

local function buildProfilesCard(st, groups)
    local current = (st and st.active_profile) or "none"
    local activeExpandedId = if userToggled then expandedGroupId else findActiveGroupId(groups, current)
    local groupBlocks = {}

    for _, group in ipairs(groups) do
        local gid = group.id
        local plist = group.profiles or {}
        local isExpanded = (activeExpandedId == gid)
        local hasActive = false
        for _, p in ipairs(plist) do
            if p.target == current then
                hasActive = true
                break
            end
        end

        local countText = if group.error then "err" else tostring(#plist)
        local headerRow = ui.row({
            align = "center",
            gap = 8,
            padding = 8,
            radius = 8,
            fill = if hasActive then "primary/0.12" else "surface_container/0.35",
            key = "hdr-" .. gid,
            onClick = function()
                userToggled = true
                expandedGroupId = if isExpanded then nil else gid
                render()
            end,
        }, {
            ui.glyph({
                name = if isExpanded then "folder-open" else "file-text",
                size = 15,
                color = if hasActive then "primary" else "on_surface_variant",
            }),
            ui.label({
                text = tostring(group.label or gid),
                fontSize = 12,
                fontWeight = if hasActive or isExpanded then "semibold" else "medium",
                color = if hasActive then "primary" else "on_surface",
                flexGrow = 1,
                maxLines = 1,
            }),
            caption(countText, if group.error then "error" else "on_surface_variant"),
            ui.glyph({
                name = if isExpanded then "chevron-down" else "chevron-right",
                size = 14,
                color = "on_surface_variant",
            }),
        })

        local groupChildren = { headerRow }
        if isExpanded then
            if group.error then
                table.insert(groupChildren, ui.row({
                    align = "center",
                    gap = 6,
                    padding = 8,
                    radius = 8,
                    fill = "error/0.10",
                }, {
                    ui.glyph({ name = "alert-circle", size = 14, color = "error" }),
                    caption(tostring(group.error), "error"),
                }))
            elseif #plist == 0 then
                table.insert(groupChildren, ui.row({ paddingLeft = 10 }, {
                    caption("No profiles in this file"),
                }))
            else
                local subRows = {}
                for _, p in ipairs(plist) do
                    local pname = p.name
                    local target = p.target or pname
                    local isCurrent = (target == current)
                    table.insert(subRows, ui.row({
                        align = "center",
                        gap = 8,
                        padding = 7,
                        radius = 8,
                        fill = if isCurrent then "primary/0.14" else "surface_container/0.25",
                        key = target,
                    }, {
                        ui.glyph({
                            name = profileIcon(pname),
                            size = 15,
                            color = if isCurrent then "primary" else "on_surface_variant",
                        }),
                        ui.column({ gap = 1, flexGrow = 1 }, {
                            ui.label({
                                text = pname,
                                fontSize = 12,
                                fontWeight = if isCurrent then "semibold" else "medium",
                                color = if isCurrent then "primary" else "on_surface",
                                maxLines = 1,
                            }),
                            caption(p.description or ""),
                        }),
                        ui.button({
                            text = if isCurrent then "Active" else "Apply",
                            variant = if isCurrent then "primary" else "outline",
                            controlSize = "sm",
                            enabled = not busy,
                            onClick = function()
                                runAction({ PWRCTL, "apply", target }, "apply " .. target)
                            end,
                        }),
                    }))
                end
                table.insert(groupChildren, ui.column({ gap = 4, paddingLeft = 10 }, subRows))
            end
        end

        table.insert(groupBlocks, ui.column({ gap = 5, key = "grp-" .. gid }, groupChildren))
    end

    local actionRow = {
        ui.button({
            text = "Auto",
            glyph = "sparkles",
            variant = "outline",
            controlSize = "sm",
            flexGrow = 1,
            enabled = not busy,
            onClick = function()
                runAction({ PWRCTL, "auto" }, "auto")
            end,
        }),
    }
    if not st or st.has_dgpu ~= false then
        table.insert(actionRow, ui.button({
            text = "Freeze dGPU",
            glyph = "snowflake",
            variant = "outline",
            controlSize = "sm",
            flexGrow = 1,
            enabled = not busy,
            onClick = function()
                local target = if current ~= "none" then current else "ultra-eco"
                runAction({ PWRCTL, "apply", target, "--force" }, "force freeze")
            end,
        }))
    end

    return ui.column({ gap = 8, padding = 14, radius = 12, fill = CARD_FILL }, {
        ui.label({ text = "Profile Files", fontSize = 12, fontWeight = "semibold", color = "on_surface_variant" }),
        ui.column({ gap = 6 }, groupBlocks),
        ui.row({ gap = 8 }, actionRow),
    })
end

render = function()
    local st = noctalia.state.get("status")
    local groups = noctalia.state.get("profile_groups")
    if not groups or #groups == 0 then
        groups = DEFAULT_GROUPS
    end
    local powerSrc = if st and st.ac_online then "AC" else "Battery"
    local profLabel = (st and st.active_profile) or "none"
    local srcLabel = (st and st.profile_source) or "-"
    local machine = (st and st.machine_name) or "Linux Laptop"
    local subtitle = if busy
        then "Applying changes..."
        else string.format("%s · %s · %s (%s)", machine, powerSrc, profLabel, srcLabel)

    local body = {
        ui.row({ align = "center", gap = 6 }, {
            ui.column({ gap = 2, flexGrow = 1 }, {
                ui.label({ text = "Power Control", fontSize = 16, fontWeight = "bold", color = "on_surface" }),
                caption(subtitle),
            }),
            ui.button({
                glyph = "refresh",
                variant = "ghost",
                controlSize = "sm",
                tooltip = "Refresh telemetry (r)",
                onClick = requestRefresh,
            }),
        }),
    }

    if lastError then
        table.insert(body, ui.row({ gap = 8, align = "center", padding = 10, radius = 10, fill = "error/0.12" }, {
            ui.glyph({ name = "alert-circle", size = 16, color = "error" }),
            caption(lastError, "error"),
        }))
    end

    table.insert(body, buildTelemetryCard(st))
    table.insert(body, buildProfilesCard(st, groups))

    panel.render(ui.column({ flexGrow = 1, gap = 12 }, body))
end

noctalia.state.watch("status", render)
noctalia.state.watch("profile_groups", render)

function onOpen()
    userToggled = false
    requestRefresh()
    render()
end

function onKey(chord, pressed)
    if pressed and chord == "r" then
        requestRefresh()
    end
end
