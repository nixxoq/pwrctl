local PWRCTL = "/usr/local/bin/pwrctl"
local tickCount = 0
local statusInFlight = false
local fanInFlight = false
local profilesInFlight = false

local function pollStatus()
    if statusInFlight then
        return
    end
    statusInFlight = true
    noctalia.runAsync({ PWRCTL, "status", "--json" }, function(res)
        statusInFlight = false
        if res.exitCode == 0 and res.stdout then
            local ok, parsed = pcall(noctalia.json.decode, res.stdout)
            if ok and parsed then
                noctalia.state.set("status", parsed)
            end
        end
    end)
end

local function pollFan()
    if fanInFlight then
        return
    end
    fanInFlight = true
    noctalia.runAsync({ PWRCTL, "fan", "tick", "--json" }, function(res)
        fanInFlight = false
        if res.exitCode == 0 and res.stdout then
            local ok, parsed = pcall(noctalia.json.decode, res.stdout)
            if ok and parsed then
                noctalia.state.set("fan_status", parsed)
            end
        end
    end)
end

local function pollProfiles()
    if profilesInFlight then
        return
    end
    profilesInFlight = true
    noctalia.runAsync({ PWRCTL, "list", "--json" }, function(res)
        profilesInFlight = false
        if res.exitCode == 0 and res.stdout then
            local ok, parsed = pcall(noctalia.json.decode, res.stdout)
            if ok and parsed and parsed.groups then
                noctalia.state.set("profile_groups", parsed.groups)
            end
        end
    end)
end

noctalia.state.watch("refresh_req", function()
    pollProfiles()
    pollStatus()
    pollFan()
end)

function update()
    tickCount = tickCount + 1
    if tickCount % 6 == 0 then
        pollProfiles()
    end
    pollStatus()
    pollFan()
end

noctalia.setUpdateInterval(5000)
pollProfiles()
pollStatus()
pollFan()
