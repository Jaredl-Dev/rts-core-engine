-- Scenario test (tests/scenarios.rs): a ferrying transport killed while
-- units are boarding it lets them go. Two T1 transports share one ferry
-- route; the first, at the beacon, has two tanks aboard, takes the rest as
-- they walk in, and is killed. Those aboard die with it; the others (walking
-- to it, or rising on its beam) keep their place in the queue and the second
-- transport ferries them. (Ours finished a rise onto the dying wreck, and
-- the unit fell out with no orders.)
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
ForkThread(function()
    local ok, err = pcall(function()
        WaitTicks(2)
        local function at(x, z) return { x, GetTerrainHeight(x, z), z } end
        local a = CreateUnitHPR('uea0107', 'ARMY_1', 400, GetTerrainHeight(400, 600) + 8, 600, 0, 0, 0)
        local b = CreateUnitHPR('uea0107', 'ARMY_1', 300, GetTerrainHeight(300, 500) + 8, 500, 0, 0, 0)
        IssueFerry({ a, b }, at(400, 600))
        IssueFerry({ a, b }, at(456, 540))
        WaitTicks(5)
        local beacon = a:GetTransportFerryBeacon()
        local units = {}
        for i = 1, 6 do units[i] = CreateUnitHPR('uel0201', 'ARMY_1', 400, GetTerrainHeight(400, 600 - 5 * i), 600 - 5 * i, 0, 0, 0) end
        IssueTransportLoad(units, beacon)
        local aboard = {}
        for _ = 1, 100 do
            WaitTicks(1)
            local n = 0
            for i, u in units do if u:IsUnitState('Attached') then n = n + 1 aboard[i] = true end end
            if n >= 2 then break end
        end
        local left = {}
        for i, u in units do if not aboard[i] then table.insert(left, u) end end
        check(table.getn(left) == 4, 'two aboard when it dies, four still to board: ' .. table.getn(left))
        a:Kill()
        WaitTicks(5)
        for i, u in left do
            check(not u:IsUnitState('Attached'), 'unit ' .. i .. ' never boarded the dying transport')
            check(u:IsUnitState('WaitForFerry'), 'unit ' .. i .. ' still waits at the beacon')
        end
        local delivered = 0
        for _ = 1, 60 do
            WaitTicks(10)
            delivered = 0
            for _, u in left do
                local p = u:GetPosition()
                if not u.Dead and VDist2(p[1], p[3], 456, 540) < 12 and not u:IsUnitState('Attached') then delivered = delivered + 1 end
            end
            if delivered == table.getn(left) then break end
        end
        check(delivered == table.getn(left), 'the other transport ferried them: ' .. delivered .. ' of ' .. table.getn(left))
        note('delivered ' .. delivered .. ' by tick ' .. GetGameTick())
    end)
    if not ok then check(false, tostring(err)) end
    ScenarioResult.done = true
end)
