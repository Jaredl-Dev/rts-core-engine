-- Scenario test (tests/scenarios.rs): how a hovering aircraft comes to rest
-- when it has nothing left to do, against the real game (dev/probes
-- probe_hover_stop). Idle, moho steers it for where its speed would take it
-- in a second (pos + v x 1 s) under its usual controller, so it slides to a
-- stop over ~20 ticks; ours used to stop in 2-5 (no D: damping KMoveDamping).
--   S a UEF gunship (`uea0203`) at its 13.4 top speed, orders cleared: real
--     10.4 five ticks on, 5.1 after ten, 13.2 travelled, then it lands
--     (AutoLandTime) by T+46. Ours used to read 4.4 and 1.4 and never land
--     (it stopped too far short of where it went idle).
--   N a Novax (`xea0002`) put down at 5 over the ground, so climbing (D's
--     vertical part keeps its damping at KMove), at 9, orders cleared: real
--     6.3 ten ticks on, 1.5 after twenty, 11.8 past where it was cleared at
--     the most, then back at up to 1.6 a second.
--   K a Novax circling a generator that is killed: real idle the next tick
--     (the attack order ends on the target's death, not its destruction 13
--     ticks later), its climb no longer clamped to the circling D's (0.8 ->
--     1.7 a second within 2 ticks), still at 2/3 of its speed 6 ticks on.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
local fmt = string.format
ForkThread(function()
    local brain = GetArmyBrain('ARMY_1')
    brain:GiveStorage('ENERGY', 600000)
    WaitTicks(2)
    brain:GiveResource('ENERGY', 600000)
    local function make(bp, army, x, z, up)
        return CreateUnitHPR(bp, army, x, GetTerrainHeight(x, z) + (up or 0), z, 0, 0, 0)
    end
    local function low(u)
        local x, y, z = u:GetPositionXYZ()
        Warp(u, Vector(x, GetTerrainHeight(x, z) + 4.8, z))
    end
    local function speed(u)
        local vx, vy, vz = u:GetVelocity()
        return 10 * math.sqrt(vx * vx + vz * vz), 10 * vy
    end
    local s = make('uea0203', 'ARMY_1', 750, 150, 10)
    local n = make('xea0002', 'ARMY_1', 850, 375, 75)
    low(n)
    local kt = make('ueb1201', 'ARMY_2', 726, 250)
    kt:SetCanTakeDamage(false)
    local scout = make('uel0101', 'ARMY_1', 734, 258)
    scout:SetFireState(1)
    local k = make('xea0002', 'ARMY_1', 660, 250, 75)
    low(k)
    WaitTicks(30)
    IssueMove({ s }, Vector(750, GetTerrainHeight(750, 450), 450))
    IssueMove({ n }, Vector(850, GetTerrainHeight(850, 675), 675))
    IssueAttack({ k }, kt)
    local start = GetGameTick()
    local sClear, nClear, kKill = 60, 80, 250
    local sAt, nAt, kAt = {}, {}, {}
    local sZ, nZ = 0, 0
    local sMax, nMax, nBack = 0, 0, 0
    local kIdle, kSpeed, kClimb
    local sLanded
    while GetGameTick() - start < 330 do
        local t = GetGameTick() - start
        if t == sClear then IssueClearCommands({ s }) sZ = s:GetPosition()[3] end
        if t == nClear then IssueClearCommands({ n }) nZ = n:GetPosition()[3] end
        if t == kKill then
            kSpeed = speed(k)
            kt:SetCanTakeDamage(true)
            kt:Kill()
        end
        if t > sClear then
            sAt[t - sClear] = speed(s)
            sMax = math.max(sMax, s:GetPosition()[3] - sZ)
            local p = s:GetPosition()
            if not sLanded and p[2] - GetTerrainHeight(p[1], p[3]) < 1 then sLanded = t - sClear end
        end
        if t > nClear then
            local v = speed(n)
            nAt[t - nClear] = v
            nMax = math.max(nMax, n:GetPosition()[3] - nZ)
            if t - nClear > 25 and t - nClear <= 60 then nBack = math.max(nBack, v) end
        end
        if t > kKill then
            if not kIdle and k:IsIdleState() then kIdle = t - kKill end
            local v, vy = speed(k)
            kAt[t - kKill] = v
            if t - kKill <= 3 then kClimb = math.max(kClimb or 0, vy) end
        end
        WaitTicks(1)
    end
    note(fmt('S: %.1f / %.1f at +5 / +10, %.1f travelled, landed at +%s', sAt[5], sAt[10], sMax, tostring(sLanded)))
    check(sAt[5] > 8 and sAt[5] < 12.5, fmt('S at %.1f five ticks after its orders were cleared at 13.4 (real 10.4)', sAt[5]))
    check(sAt[10] > 3.5 and sAt[10] < 7, fmt('S at %.1f ten ticks on (real 5.1)', sAt[10]))
    check(sMax > 11 and sMax < 16, fmt('S slid %.1f (real 13.2: pos + v x 1 s)', sMax))
    check(sLanded ~= nil and sLanded < 60, fmt('S landed at +%s (real +46)', tostring(sLanded)))
    note(fmt('N: %.1f / %.1f at +10 / +20, %.1f past the clear at most, back at up to %.2f', nAt[10], nAt[20], nMax, nBack))
    check(nAt[10] > 4.5 and nAt[10] < 7.5, fmt('N at %.1f ten ticks after its orders were cleared at 9 (real 6.3)', nAt[10]))
    check(nAt[20] > 0.5 and nAt[20] < 3, fmt('N at %.1f twenty ticks on (real 1.5)', nAt[20]))
    check(nMax > 10 and nMax < 13.5, fmt('N slid %.1f (real 11.8)', nMax))
    check(nBack > 0.9 and nBack < 2.5, fmt('N came back at up to %.2f (real 1.6)', nBack))
    note(fmt('K: idle at +%s, climb %.2f by +3, %.1f at the kill, %.1f at +6', tostring(kIdle), kClimb or -1, kSpeed or -1, kAt[6] or -1))
    check(kIdle ~= nil and kIdle <= 2, fmt('K idle at +%s after its target was killed (real +1)', tostring(kIdle)))
    check(kClimb ~= nil and kClimb > 1.2, fmt('K climbed at %.2f within 3 ticks of the kill (real 1.7: no longer the circling D\'s)', kClimb or -1))
    check(kSpeed ~= nil and kAt[6] ~= nil and kAt[6] > kSpeed * 0.55, fmt('K at %.1f six ticks after the kill at %.1f (real 4.8 -> 4.0)', kAt[6] or -1, kSpeed or -1))
    ScenarioResult.done = true
end)
