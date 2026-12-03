-- Scenario test (tests/scenarios.rs): how a hovering aircraft circles an
-- attack order's target, against the real game (dev/probes probe_rf_novax,
-- probe_rf_novax2):
--   N a Novax (`xea0002`, MaxAirspeed 9, KLift 1 / KLiftDamping 10) put down
--     at 5 over the ground and ordered onto a 2500 hp generator 66 away, with
--     ample energy. It flies straight in (the real one at 8.8 a second), then
--     circles while it climbs: moho's circling target velocity is 3D and capped
--     at MaxAirspeed as a whole, so well under its 75 it rises at most 0.9 a
--     second and drifts round at 1-4 (ours used to circle at 7-8 whatever its
--     height). Its first beam burst kills the generator (real: 27 ticks from
--     the first damage; ours used to slide off and leave it on 160).
--   G a UEF gunship (`uea0203`) circling a sturdy target: it drifts round at
--     1.7-2.3 a second on average and its height wanders with the circle's
--     height offsets (CirclingElevationChangeRatio x AttackElevation, which
--     moho derives from Elevation): real 6-17, ours used to hold 10.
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
    local nt = make('ueb1201', 'ARMY_2', 405, 575)
    nt:SetFireState(1)
    local n = make('xea0002', 'ARMY_1', 339, 575, 75)
    Warp(n, Vector(339, GetTerrainHeight(339, 575) + 5, 575))
    local gt = make('ueb1201', 'ARMY_2', 420, 665)
    gt:SetMaxHealth(1000000) gt:SetHealth(nil, 1000000)
    gt:SetFireState(1)
    local g = make('uea0203', 'ARMY_1', 420, 605, 10)
    WaitTicks(1)
    IssueAttack({ n }, nt)
    IssueAttack({ g }, gt)
    local start = GetGameTick()
    local nDist = function()
        local p = n:GetPosition()
        return math.sqrt((p[1] - 405) * (p[1] - 405) + (p[3] - 575) * (p[3] - 575))
    end
    local approach, circleMax, climbMax, circled = 0, 0, 0, 0
    local firstDamage, dead
    local gSpeed, gSamples, gLow, gHigh = 0, 0, 1000, -1000
    while GetGameTick() - start < 400 do
        local t = GetGameTick() - start
        if not dead then
            local vx, vy, vz = n:GetVelocity()
            local v = 10 * math.sqrt(vx * vx + vz * vz)
            local h = n:GetPosition()[2] - GetTerrainHeight(n:GetPosition()[1], n:GetPosition()[3])
            if t < 40 then approach = math.max(approach, v) end
            -- Circling, still well under its 75 (it rises from ~35 to ~60).
            if t >= 80 and h < 60 then
                circled = circled + 1
                circleMax = math.max(circleMax, v)
                climbMax = math.max(climbMax, 10 * vy)
            end
            if not firstDamage and nt:GetHealth() < nt:GetMaxHealth() then firstDamage = t end
            if nt.Dead or nt:BeenDestroyed() then dead = t end
        end
        if t >= 100 then
            local vx, vy, vz = g:GetVelocity()
            gSpeed = gSpeed + 10 * math.sqrt(vx * vx + vz * vz)
            gSamples = gSamples + 1
            local p = g:GetPosition()
            local h = p[2] - GetTerrainHeight(p[1], p[3])
            gLow, gHigh = math.min(gLow, h), math.max(gHigh, h)
        end
        WaitTicks(1)
    end
    note(fmt('N: approach top %.1f, circling top %.1f and climb top %.2f over %d ticks, %.1f out; first damage T+%s, dead T+%s',
        approach, circleMax, climbMax, circled, nDist(), tostring(firstDamage), tostring(dead)))
    check(approach > 8, fmt('N flew in at %.1f, not near its MaxAirspeed 9', approach))
    check(circled > 30, fmt('N circled under 60 for only %d ticks', circled))
    check(circleMax < 5.5, fmt('N circled at up to %.1f well under its height (real 1-4)', circleMax))
    check(climbMax < 1, fmt('N climbed at up to %.2f while circling (real 0.9: 9 x KLift / KLiftDamping)', climbMax))
    check(firstDamage ~= nil and dead ~= nil and dead - firstDamage <= 32,
        fmt('N\'s first burst killed the 2500 hp generator: first damage T+%s, dead T+%s (real 27 ticks)', tostring(firstDamage), tostring(dead)))
    local mean = gSpeed / math.max(gSamples, 1)
    note(fmt('G: mean speed %.2f, height %.1f-%.1f', mean, gLow, gHigh))
    check(mean > 1.4 and mean < 3.5, fmt('G drifted round at %.2f on average (real 1.7-2.3)', mean))
    check(gHigh - gLow > 3, fmt('G held its height at %.1f-%.1f (real 6-17)', gLow, gHigh))
    ScenarioResult.done = true
end)
