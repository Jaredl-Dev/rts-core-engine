-- Scenario test (tests/scenarios.rs): every unit queued at a ferry beacon is
-- ferried, however they arrive. A T1 transport waits at its beacon while
-- mixed units (T1 tanks, a T2, Titans) walk in one by one; it takes them as
-- they come, but only as many as it holds: those it took earlier and are
-- still walking to it hold their room. (Ours took more than it held, and
-- each one left over lost its ferry order on the failed boarding and stood
-- idle at the beacon for good.) A unit whose boarding fails waits on.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
ForkThread(function()
    local ok, err = pcall(function()
        WaitTicks(2)
        local function at(x, z) return { x, GetTerrainHeight(x, z), z } end
        local t = CreateUnitHPR('uea0107', 'ARMY_1', 400, GetTerrainHeight(400, 600) + 8, 600, 0, 0, 0)
        IssueFerry({ t }, at(400, 600))
        IssueFerry({ t }, at(456, 540))
        WaitTicks(5)
        local beacon = t:GetTransportFerryBeacon()
        check(beacon ~= nil, 'a beacon')
        -- In a line: they reach the beacon one after another.
        local kinds = { 'uel0201', 'uel0201', 'uel0201', 'uel0201', 'uel0201', 'uel0201', 'uel0202', 'uel0303', 'uel0303' }
        local units = {}
        for i, bp in kinds do units[i] = CreateUnitHPR(bp, 'ARMY_1', 400, GetTerrainHeight(400, 600 - 4 * i), 600 - 4 * i, 0, 0, 0) end
        IssueTransportLoad(units, beacon)
        local stranded = {}
        local delivered = 0
        for _ = 1, 300 do
            WaitTicks(10)
            delivered = 0
            for i, u in units do
                local p = u:GetPosition()
                local there = VDist2(p[1], p[3], 456, 540) < 12 and not u:IsUnitState('Attached')
                if there then
                    delivered = delivered + 1
                elseif table.getn(u:GetCommandQueue()) == 0 and not u:IsUnitState('Attached') then
                    stranded[i] = true
                end
            end
            if delivered == table.getn(units) then break end
        end
        for i in stranded do check(false, 'unit ' .. i .. ' (' .. kinds[i] .. ') lost its ferry order short of the route end') end
        check(delivered == table.getn(units), 'all ferried: ' .. delivered .. ' of ' .. table.getn(units))
        note('delivered ' .. delivered .. ' by tick ' .. GetGameTick())
    end)
    if not ok then check(false, tostring(err)) end
    ScenarioResult.done = true
end)
