local PWRCTL = "/usr/local/bin/pwrctl"
local tickCount = 0

local function pollStatus()
    noctalia.runAsync({ PWRCTL, "status", "--json" }, function(res)
        if res.exitCode == 0 and res.stdout then
            local ok, parsed = pcall(noctalia.json.decode, res.stdout)
            if ok and parsed then
                noctalia.state.set("status", parsed)
            end
        end
    end)
end

local function pollProfiles()
    noctalia.runAsync({ PWRCTL, "list", "--json" }, function(res)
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
end)

function update()
    tickCount = tickCount + 1
    if tickCount % 6 == 0 then
        pollProfiles()
    end
    pollStatus()
end

noctalia.setUpdateInterval(5000)
pollProfiles()
pollStatus()
