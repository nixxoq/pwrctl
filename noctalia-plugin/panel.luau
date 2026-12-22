local PWRCTL = "/usr/local/bin/pwrctl"

local CARD_FILL = "surface_container/0.45"
local ROW_FILL = "surface_container/0.30"
local TAB_BAR_FILL = "surface_container/0.55"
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

local DEFAULT_CURVE = {
    { temp = 45, speed = 0 },
    { temp = 55, speed = 30 },
    { temp = 65, speed = 55 },
    { temp = 75, speed = 80 },
    { temp = 85, speed = 100 },
}

local activeTab = "power"
local busy = false
local lastError = nil
local expandedGroupId = nil
local userToggled = false
local customExpanded = nil
local draftSpeeds = {}
local render

local function modeName(mode)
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

local function requestRefresh()
    noctalia.state.set("refresh_req", os.time() + math.random())
end

local function applyFanJson(stdout)
    if not stdout or #stdout == 0 then
        return false
    end
    local ok, parsed = pcall(noctalia.json.decode, stdout)
    if ok and parsed then
        noctalia.state.set("fan_status", parsed)
        return true
    end
    return false
end

local function runAction(args, label, expectFanJson)
    if busy then
        return
    end
    busy = true
    lastError = nil
    render()
    noctalia.runAsync(args, function(res)
        busy = false
        if res.exitCode == 0 then
            local parsed = if expectFanJson then applyFanJson(res.stdout) else false
            if not parsed then
                requestRefresh()
            end
        else
            local errDetail = if res.stderr and #res.stderr > 0
                then ": " .. (res.stderr:match("^[^\r\n]+") or res.stderr)
                else ""
            lastError = noctalia.tr("panel.err_format", {
                label = label,
                code = tostring(res.exitCode or -1),
                detail = errDetail,
            })
        end
        render()
    end)
end

local function caption(text, color)
    return ui.label({ text = text, fontSize = 11, color = color or "on_surface_variant", maxLines = 2 })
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

local function buildTabBar()
    local function tabPill(id, label, glyph)
        local isActive = (activeTab == id)
        return ui.row({
            flexGrow = 1,
            align = "center",
            justify = "center",
            gap = 6,
            padding = 7,
            radius = 9,
            fill = if isActive then "primary" else "transparent",
            key = "tab-" .. id,
            onClick = function()
                if activeTab ~= id then
                    activeTab = id
                    lastError = nil
                    render()
                end
            end,
        }, {
            ui.glyph({
                name = glyph,
                size = 14,
                color = if isActive then "on_primary" else "on_surface_variant",
            }),
            ui.label({
                text = label,
                fontSize = 12,
                fontWeight = if isActive then "semibold" else "medium",
                color = if isActive then "on_primary" else "on_surface_variant",
                maxLines = 1,
            }),
        })
    end

    return ui.row({ gap = 4, padding = 4, radius = 12, fill = TAB_BAR_FILL }, {
        tabPill("power", noctalia.tr("tabs.power"), "bolt"),
        tabPill("fan", noctalia.tr("tabs.fan"), "wind"),
    })
end

local function buildTelemetryCard(st)
    if not st then
        return ui.column({ gap = 8, padding = 14, radius = 12, fill = CARD_FILL }, {
            ui.label({ text = noctalia.tr("panel.waiting"), fontSize = 12, color = "on_surface_variant" }),
        })
    end

    local isAc = st.ac_online == true
    local powerVal = if isAc then (st.apu_power_w or 0) else (st.battery_power_w or st.apu_power_w or 0)
    local powerMax = if isAc then 65.0 else 35.0
    local powerColor = if powerVal >= (powerMax * 0.75)
        then "error"
        elseif powerVal >= (powerMax * 0.45) then "warning"
        else "primary"
    local pkgLabel = if st.cpu_vendor == "Intel"
        then noctalia.tr("panel.cpu_package")
        else noctalia.tr("panel.apu_package")
    local powerLabel = if isAc then pkgLabel else noctalia.tr("panel.battery_draw")
    local batLeft = if st.battery_capacity_pct
        then string.format("%s %d%% · %s", noctalia.tr("common.battery"), st.battery_capacity_pct, tostring(st.battery_status or "?"))
        else string.format("%s %s", noctalia.tr("common.battery"), noctalia.tr("common.na"))
    local batRight = if st.battery_remaining_hours
        then noctalia.tr("panel.bat_remaining", { hours = string.format("%.1f", st.battery_remaining_hours) })
        elseif st.apu_power_w and not isAc then string.format("Pkg %.1fW", st.apu_power_w)
        else tostring(st.platform_profile or "")

    local temp = st.cpu_temp_c or 0
    local tempColor = if temp >= 85 then "error" elseif temp >= 70 then "warning" else "primary"
    local boostStr = if st.cpu_boost then noctalia.tr("common.on") else noctalia.tr("common.off")
    local cpuSubLeft = string.format(
        "%s · boost %s · %s",
        tostring(st.cpu_epp or "?"),
        boostStr,
        if st.cpu_avg_cur_mhz then string.format("%.0f MHz", st.cpu_avg_cur_mhz) else "?"
    )
    local cpuSubRight = if st.fan1_rpm or st.fan2_rpm
        then string.format("%s/%s RPM", tostring(st.fan1_rpm or "?"), tostring(st.fan2_rpm or "?"))
        else ""

    local isHybrid = if st.is_hybrid ~= nil then st.is_hybrid == true else (st.has_dgpu ~= false)
    local dgpuState = tostring(st.dgpu_power_state or "?")
    local dgpuRt = tostring(st.dgpu_runtime_status or "?")
    local dgpuVal
    local dgpuColor
    if isHybrid then
        dgpuVal = if dgpuRt == "suspended"
            then noctalia.tr("panel.dgpu_sleeping")
            elseif st.dgpu_smi_power_w then string.format("%s · %.2f W (%s)", dgpuState, st.dgpu_smi_power_w, tostring(st.dgpu_smi_pstate or "?"))
            elseif dgpuRt == "active" then string.format("%s · %s", dgpuState, noctalia.tr("panel.dgpu_idling"))
            else string.format("%s (%s)", dgpuState, dgpuRt)
        dgpuColor = if dgpuRt == "suspended" then "primary" else "warning"
    else
        dgpuVal = if st.dgpu_smi_power_w
            then string.format("%.2f W (%s)", st.dgpu_smi_power_w, tostring(st.dgpu_smi_pstate or "?"))
            else noctalia.tr("panel.dgpu_primary_active")
        dgpuColor = "on_surface"
    end

    local facts = {}
    if st.has_dgpu ~= false then
        table.insert(facts, factRow("dgpu", tostring(st.dgpu_name or "dGPU"), dgpuVal, dgpuColor))
    end
    table.insert(
        facts,
        factRow(
            "plat",
            noctalia.tr("panel.platform_aspm"),
            string.format("%s · %s", tostring(st.platform_profile or "?"), tostring(st.pcie_aspm or "?")),
            "on_surface"
        )
    )
    if st.active_workload then
        table.insert(facts, factRow("wl", noctalia.tr("panel.active_workload"), tostring(st.active_workload), "tertiary"))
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
            noctalia.tr("panel.cpu_thermal"),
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
                    caption(noctalia.tr("panel.no_profiles")),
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
                            text = if isCurrent then noctalia.tr("common.active") else noctalia.tr("common.apply"),
                            variant = if isCurrent then "primary" else "outline",
                            controlSize = "sm",
                            enabled = not busy,
                            onClick = function()
                                runAction({ PWRCTL, "apply", target }, "apply " .. target, false)
                            end,
                        }),
                    }))
                end
                table.insert(groupChildren, ui.column({ gap = 4, paddingLeft = 10 }, subRows))
            end
        end

        table.insert(groupBlocks, ui.column({ gap = 5, key = "grp-" .. gid }, groupChildren))
    end

    local fxOff = st and st.visual_effects == false
    local actionRow = {
        ui.button({
            text = noctalia.tr("modes.auto"),
            glyph = "sparkles",
            variant = "outline",
            controlSize = "sm",
            flexGrow = 1,
            enabled = not busy,
            onClick = function()
                runAction({ PWRCTL, "auto" }, "auto", false)
            end,
        }),
        ui.button({
            text = if fxOff then noctalia.tr("panel.fx_off") else noctalia.tr("panel.fx_on"),
            glyph = "wand",
            variant = if fxOff then "outline" else "primary",
            controlSize = "sm",
            flexGrow = 1,
            enabled = not busy,
            onClick = function()
                local nextFx = if fxOff then "on" else "off"
                runAction({ PWRCTL, "effects", nextFx }, "effects " .. nextFx, false)
            end,
        }),
    }
    local showFreeze = if st and st.is_hybrid ~= nil
        then st.is_hybrid == true
        else (not st or st.has_dgpu ~= false)
    if showFreeze then
        table.insert(actionRow, ui.button({
            text = noctalia.tr("panel.freeze_dgpu"),
            glyph = "snowflake",
            variant = "outline",
            controlSize = "sm",
            flexGrow = 1,
            enabled = not busy,
            onClick = function()
                local target = if current ~= "none" then current else "ultra-eco"
                runAction({ PWRCTL, "apply", target, "--force" }, "force freeze", false)
            end,
        }))
    end

    return ui.column({ gap = 8, padding = 14, radius = 12, fill = CARD_FILL }, {
        ui.label({
            text = noctalia.tr("panel.profile_files"),
            fontSize = 12,
            fontWeight = "semibold",
            color = "on_surface_variant",
        }),
        ui.column({ gap = 6 }, groupBlocks),
        ui.row({ gap = 8 }, actionRow),
    })
end

local function buildFanSwitchesCard(fan)
    local temp = (fan and fan.cpu_temp_c) or 0
    local tempColor = if temp >= 85 then "error" elseif temp >= 70 then "warning" else "primary"
    local rpmText = if fan and fan.fan_rpm then string.format("%d RPM", fan.fan_rpm) else "— RPM"
    local targetText = if fan and fan.target_speed_pct ~= nil
        then noctalia.tr("fan.target_pct", { pct = tostring(fan.target_speed_pct) })
        else ""
    local powerText = if fan and fan.ac_online == false
        then noctalia.tr("common.battery")
        else noctalia.tr("common.ac")
    local tierText = (fan and fan.applied_tier) or "-"

    local turboOn = fan and fan.turbo_enabled == true
    local fanOn = not fan or fan.fan_enabled ~= false
    local safety = fan and fan.safety_override == true
    local backend = (fan and fan.backend) or "hwmon-tier"

    local turboDesc = if turboOn then
        (if fan and fan.cpu_max_ghz
            then noctalia.tr("fan.turbo_on_ghz", { ghz = string.format("%.1f", fan.cpu_max_ghz) })
            else noctalia.tr("fan.turbo_on_desc"))
    else
        (if fan and fan.cpu_base_ghz
            then noctalia.tr("fan.turbo_off_ghz", { ghz = string.format("%.1f", fan.cpu_base_ghz) })
            else noctalia.tr("fan.turbo_off_desc"))

    local fanHint = if safety
        then noctalia.tr("fan.safety_hint")
        elseif not fanOn and (backend == "nbfc" or backend == "hwmon-pwm") then noctalia.tr("fan.off_pwm_hint", { backend = backend })
        elseif not fanOn then noctalia.tr("fan.off_bios_hint")
        elseif backend == "nbfc" or backend == "hwmon-pwm" then noctalia.tr("fan.on_pwm_hint", { backend = backend })
        else noctalia.tr("fan.on_tier_hint", { tier = tierText, backend = backend })

    return ui.column({ gap = 10, padding = 14, radius = 12, fill = CARD_FILL }, {
        meterBlock(
            "fan-temp",
            noctalia.tr("fan.cpu_temp"),
            if fan and fan.cpu_temp_c then string.format("%.1f °C", temp) else noctalia.tr("common.na"),
            temp / 100.0,
            tempColor,
            string.format("%s · %s", powerText, targetText),
            rpmText
        ),

        ui.separator({ color = DIVIDER }),

        ui.row({ align = "center", gap = 10, padding = 8, radius = 8, fill = ROW_FILL }, {
            ui.glyph({
                name = if turboOn then "bolt" else "bolt-off",
                size = 18,
                color = if turboOn then "primary" else "on_surface_variant",
            }),
            ui.column({ gap = 1, flexGrow = 1 }, {
                ui.label({
                    text = noctalia.tr("fan.turbo_title"),
                    fontSize = 13,
                    fontWeight = "semibold",
                    color = "on_surface",
                }),
                caption(turboDesc),
            }),
            ui.toggle({
                key = "turbo-toggle",
                checked = turboOn,
                enabled = not busy,
                onChange = function(val)
                    local nextOn = (val == true or val == "true")
                    runAction(
                        { PWRCTL, "turbo", if nextOn then "on" else "off", "--json" },
                        noctalia.tr("fan.turbo_title"),
                        false
                    )
                end,
            }),
        }),

        ui.row({ align = "center", gap = 10, padding = 8, radius = 8, fill = ROW_FILL }, {
            ui.glyph({
                name = if fanOn then "wind" else "wind-off",
                size = 18,
                color = if safety then "error" elseif fanOn then "primary" else "warning",
            }),
            ui.column({ gap = 1, flexGrow = 1 }, {
                ui.label({
                    text = if fanOn then noctalia.tr("fan.fan_on_title") else noctalia.tr("fan.fan_off_title"),
                    fontSize = 13,
                    fontWeight = "semibold",
                    color = if safety then "error" else "on_surface",
                }),
                caption(fanHint, if safety then "error" else "on_surface_variant"),
            }),
            ui.button({
                text = if fanOn then noctalia.tr("common.disable") else noctalia.tr("common.enable"),
                variant = if fanOn then "outline" else "primary",
                controlSize = "sm",
                enabled = not busy,
                onClick = function()
                    runAction(
                        { PWRCTL, "fan", "set", if fanOn then "off" else "on", "--json" },
                        noctalia.tr("fan.action_fan"),
                        true
                    )
                end,
            }),
        }),
    })
end

local function buildCurvePreview(fan)
    local mode = (fan and fan.mode) or "auto"
    local eff = (fan and fan.effective_preset) or "normal"
    local curve = nil
    if mode == "custom" then
        curve = fan and fan.custom_curve
    elseif fan and fan.presets and fan.presets[eff] then
        curve = fan.presets[eff]
    end
    curve = curve or DEFAULT_CURVE

    local chips = {}
    for i, pt in ipairs(curve) do
        table.insert(chips, ui.column({
            gap = 2,
            padding = 5,
            radius = 6,
            fill = ROW_FILL,
            flexGrow = 1,
            align = "center",
            key = "prev-" .. tostring(i),
        }, {
            ui.label({ text = string.format("%d°", pt.temp), fontSize = 10, color = "on_surface_variant" }),
            ui.label({ text = string.format("%d%%", pt.speed), fontSize = 11, fontWeight = "semibold", color = "primary" }),
        }))
    end
    return ui.row({ gap = 4 }, chips)
end

local function buildPresetsCard(fan)
    local mode = (fan and fan.mode) or "auto"
    local eff = (fan and fan.effective_preset) or "normal"
    local autoSubtitle = if mode == "auto"
        then noctalia.tr("fan.auto_active_desc", { preset = modeName(eff) })
        else noctalia.tr("fan.auto_idle_desc")

    local function presetBtn(id, title, glyph)
        local isSelected = (mode == id)
        local isAutoEff = (mode == "auto" and eff == id)
        return ui.button({
            text = title,
            glyph = glyph,
            variant = if isSelected then "primary" elseif isAutoEff then "secondary" else "outline",
            controlSize = "sm",
            flexGrow = 1,
            enabled = not busy,
            onClick = function()
                runAction(
                    { PWRCTL, "fan", "mode", id, "--json" },
                    noctalia.tr("fan.action_preset", { name = title }),
                    true
                )
            end,
        })
    end

    return ui.column({ gap = 8, padding = 14, radius = 12, fill = CARD_FILL }, {
        ui.row({ align = "center", gap = 8 }, {
            ui.label({
                text = noctalia.tr("fan.presets_title"),
                fontSize = 12,
                fontWeight = "semibold",
                color = "on_surface_variant",
                flexGrow = 1,
            }),
            caption(modeName(mode), "primary"),
        }),

        ui.row({ align = "center", gap = 8, padding = 8, radius = 8, fill = if mode == "auto" then "primary/0.14" else ROW_FILL }, {
            ui.glyph({ name = "sparkles", size = 16, color = if mode == "auto" then "primary" else "on_surface_variant" }),
            ui.column({ gap = 1, flexGrow = 1 }, {
                ui.label({
                    text = noctalia.tr("fan.auto_title"),
                    fontSize = 12,
                    fontWeight = "semibold",
                    color = if mode == "auto" then "primary" else "on_surface",
                }),
                caption(autoSubtitle),
            }),
            ui.button({
                text = if mode == "auto" then noctalia.tr("common.active") else noctalia.tr("modes.auto"),
                variant = if mode == "auto" then "primary" else "outline",
                controlSize = "sm",
                enabled = not busy,
                onClick = function()
                    runAction({ PWRCTL, "fan", "mode", "auto", "--json" }, noctalia.tr("fan.action_auto"), true)
                end,
            }),
        }),

        ui.row({ gap = 6 }, {
            presetBtn("silent", noctalia.tr("modes.silent"), "leaf"),
            presetBtn("normal", noctalia.tr("modes.normal"), "wind"),
            presetBtn("performance", noctalia.tr("modes.performance_short"), "flame"),
        }),

        ui.button({
            text = if mode == "custom" then noctalia.tr("fan.custom_active_btn") else noctalia.tr("fan.custom_use_btn"),
            glyph = "adjustments-horizontal",
            variant = if mode == "custom" then "primary" else "outline",
            controlSize = "sm",
            enabled = not busy,
            onClick = function()
                customExpanded = true
                runAction({ PWRCTL, "fan", "mode", "custom", "--json" }, noctalia.tr("fan.action_custom"), true)
            end,
        }),

        buildCurvePreview(fan),
    })
end

local function buildCustomCurveCard(fan)
    local mode = (fan and fan.mode) or "auto"
    local isOpen = if customExpanded ~= nil then customExpanded else (mode == "custom")
    local curve = (fan and fan.custom_curve) or DEFAULT_CURVE

    local header = ui.row({
        align = "center",
        gap = 8,
        padding = 6,
        radius = 8,
        fill = if isOpen then "primary/0.10" else "transparent",
        onClick = function()
            customExpanded = not isOpen
            render()
        end,
    }, {
        ui.glyph({
            name = "chart-line",
            size = 15,
            color = if mode == "custom" then "primary" else "on_surface_variant",
        }),
        ui.label({
            text = noctalia.tr("fan.custom_section_title"),
            fontSize = 12,
            fontWeight = "semibold",
            color = if mode == "custom" then "primary" else "on_surface",
            flexGrow = 1,
        }),
        ui.glyph({
            name = if isOpen then "chevron-down" else "chevron-right",
            size = 14,
            color = "on_surface_variant",
        }),
    })

    local children = { header }
    if isOpen then
        for i, pt in ipairs(curve) do
            local idx0 = i - 1
            local curTemp = pt.temp
            local curSpeed = if draftSpeeds[i] ~= nil then draftSpeeds[i] else pt.speed

            table.insert(children, ui.row({
                align = "center",
                gap = 6,
                padding = 6,
                radius = 8,
                fill = ROW_FILL,
                key = "pt-" .. tostring(i),
            }, {
                ui.button({
                    text = "-",
                    variant = "ghost",
                    controlSize = "sm",
                    enabled = not busy,
                    onClick = function()
                        local nextTemp = math.max(25, curTemp - 5)
                        runAction(
                            { PWRCTL, "fan", "curve-point", tostring(idx0), tostring(nextTemp), tostring(curSpeed), "--json" },
                            noctalia.tr("fan.action_point", { index = tostring(i) }),
                            true
                        )
                    end,
                }),
                ui.label({
                    text = string.format("%d°C", curTemp),
                    fontSize = 12,
                    fontWeight = "semibold",
                    color = "on_surface",
                    width = 38,
                }),
                ui.button({
                    text = "+",
                    variant = "ghost",
                    controlSize = "sm",
                    enabled = not busy,
                    onClick = function()
                        local nextTemp = math.min(95, curTemp + 5)
                        runAction(
                            { PWRCTL, "fan", "curve-point", tostring(idx0), tostring(nextTemp), tostring(curSpeed), "--json" },
                            noctalia.tr("fan.action_point", { index = tostring(i) }),
                            true
                        )
                    end,
                }),
                ui.slider({
                    key = "sld-" .. tostring(i),
                    min = 0,
                    max = 100,
                    step = 5,
                    value = curSpeed,
                    controlSize = "sm",
                    flexGrow = 1,
                    enabled = not busy,
                    onChange = function(val)
                        draftSpeeds[i] = math.floor((tonumber(val) or curSpeed) + 0.5)
                        render()
                    end,
                    onDragEnd = function()
                        local finalSpeed = if draftSpeeds[i] ~= nil then draftSpeeds[i] else curSpeed
                        draftSpeeds[i] = nil
                        runAction(
                            { PWRCTL, "fan", "curve-point", tostring(idx0), tostring(curTemp), tostring(finalSpeed), "--json" },
                            noctalia.tr("fan.action_point", { index = tostring(i) }),
                            true
                        )
                    end,
                }),
                ui.label({
                    text = string.format("%d%%", curSpeed),
                    fontSize = 11,
                    fontWeight = "semibold",
                    color = "primary",
                    width = 36,
                    align = "end",
                }),
            }))
        end

        table.insert(children, ui.row({ gap = 8, justify = "end" }, {
            ui.button({
                text = noctalia.tr("fan.reset_curve_btn"),
                glyph = "rotate-2",
                variant = "ghost",
                controlSize = "sm",
                enabled = not busy,
                onClick = function()
                    draftSpeeds = {}
                    runAction({ PWRCTL, "fan", "curve-reset", "--json" }, noctalia.tr("fan.action_reset"), true)
                end,
            }),
        }))
    end

    return ui.column({ gap = 6, padding = 12, radius = 12, fill = CARD_FILL }, children)
end

render = function()
    local st = noctalia.state.get("status")
    local fan = noctalia.state.get("fan_status")
    local groups = noctalia.state.get("profile_groups")
    if not groups or #groups == 0 then
        groups = DEFAULT_GROUPS
    end

    local subtitle
    if busy then
        subtitle = noctalia.tr("panel.applying")
    elseif activeTab == "fan" and fan then
        subtitle = string.format(
            "CPU %.1f °C · %s · %s",
            fan.cpu_temp_c or 0,
            if fan.fan_rpm then string.format("%d RPM", fan.fan_rpm) else "— RPM",
            tostring(fan.backend or "hwmon")
        )
    else
        local powerSrc = if st and st.ac_online then noctalia.tr("common.ac") else noctalia.tr("common.battery")
        local profLabel = (st and st.active_profile) or "none"
        local srcLabel = (st and st.profile_source) or "-"
        local machine = (st and st.machine_name) or "Linux Laptop"
        subtitle = string.format("%s · %s · %s (%s)", machine, powerSrc, profLabel, srcLabel)
    end

    local showBarLabel = noctalia.state.get("bar_show_label")
    if showBarLabel == nil then
        showBarLabel = true
    end

    local header = ui.row({ align = "center", gap = 6 }, {
        ui.column({ gap = 2, flexGrow = 1 }, {
            ui.label({ text = noctalia.tr("panel.title"), fontSize = 16, fontWeight = "bold", color = "on_surface" }),
            caption(subtitle),
        }),
        ui.button({
            text = if showBarLabel then noctalia.tr("panel.bar_full") else noctalia.tr("panel.bar_icon"),
            variant = "outline",
            controlSize = "sm",
            tooltip = noctalia.tr("panel.bar_toggle_tooltip"),
            onClick = function()
                local nextShow = not showBarLabel
                noctalia.state.set("bar_show_label", nextShow)
                noctalia.runAsync(
                    { "noctalia", "msg", "config-set", "widget.pwrctl.show_label", if nextShow then "true" else "false" },
                    function() end
                )
                render()
            end,
        }),
        ui.button({
            glyph = "refresh",
            variant = "ghost",
            controlSize = "sm",
            tooltip = noctalia.tr("panel.refresh_tooltip"),
            onClick = requestRefresh,
        }),
    })

    local scrollBody = {}

    if lastError then
        table.insert(scrollBody, ui.row({ gap = 8, align = "center", padding = 10, radius = 10, fill = "error/0.12" }, {
            ui.glyph({ name = "alert-circle", size = 16, color = "error" }),
            caption(lastError, "error"),
        }))
    elseif activeTab == "fan" and fan and fan.needs_sudo_setup then
        table.insert(scrollBody, ui.row({ gap = 8, align = "center", padding = 8, radius = 10, fill = "warning/0.12" }, {
            ui.glyph({ name = "shield-lock", size = 15, color = "warning" }),
            caption(noctalia.tr("fan.sudo_hint"), "warning"),
        }))
    end

    if activeTab == "fan" then
        table.insert(scrollBody, buildFanSwitchesCard(fan))
        table.insert(scrollBody, buildPresetsCard(fan))
        table.insert(scrollBody, buildCustomCurveCard(fan))
    else
        table.insert(scrollBody, buildTelemetryCard(st))
        table.insert(scrollBody, buildProfilesCard(st, groups))
    end

    panel.render(ui.column({ flexGrow = 1, gap = 10, align = "stretch" }, {
        header,
        buildTabBar(),
        ui.scroll({ flexGrow = 1, gap = 10 }, scrollBody),
    }))
end

noctalia.state.watch("status", render)
noctalia.state.watch("fan_status", render)
noctalia.state.watch("profile_groups", render)
noctalia.state.watch("bar_show_label", render)

function onOpen()
    userToggled = false
    draftSpeeds = {}
    requestRefresh()
    render()
end

function onKey(chord, pressed)
    if not pressed then
        return
    end
    if chord == "r" then
        requestRefresh()
    elseif chord == "1" then
        activeTab = "power"
        render()
    elseif chord == "2" then
        activeTab = "fan"
        render()
    end
end
