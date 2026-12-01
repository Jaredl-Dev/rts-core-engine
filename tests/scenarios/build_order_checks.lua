-- Scenario test (tests/scenarios.rs): build orders the real game turns down
-- before the builder walks, and when a walking builder starts.
-- - An extractor ordered off its deposit (3 cells): queued, then dropped
--   the next tick with OnFailedToBuild; the engineer never moves
--   (dev/probes probe_rf_place C).
-- - A T1 engineer told to build a T3 generator: nothing is queued
--   (probe_rf_place, its T3 generator orders).
-- - A builder walking to a site starts (OnStartBuild) once it has all but
--   stopped, not while still braking (probe_rf_combat D: at Stopped, once
--   at 0.46 a second).
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function spawn(bp, x, z) return CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0) end
local function qlen(u) return table.getn(u:GetCommandQueue()) end
ForkThread(function()
    WaitTicks(2)
    local b = ArmyBrains[1]
    b:__engine_SetStorage("MASS", 50000) b:__engine_SetStorage("ENERGY", 500000)
    b:GiveResource("MASS", 50000) b:GiveResource("ENERGY", 500000)

    local off = spawn('uel0105', 612, 128.5)
    local walker = spawn('uel0105', 640, 395)
    WaitTicks(3)
    local failed
    local t0 = GetGameTick()
    local orig = off.OnFailedToBuild
    off.OnFailedToBuild = function(self, a, b)
        failed = GetGameTick() - t0
        return orig(self, a, b)
    end
    local x0, _, z0 = off:GetPositionXYZ()
    IssueBuildMobile({ off }, { 606.5, GetSurfaceHeight(606.5, 128.5), 128.5 }, 'ueb1103', {})
    check(qlen(off) == 1, 'the extractor off its deposit is queued at first (' .. qlen(off) .. ')')

    IssueBuildMobile({ walker }, { 615, GetSurfaceHeight(615, 395), 395 }, 'ueb1301', {})
    check(qlen(walker) == 0, 'a T1 engineer takes no T3 generator order (queue ' .. qlen(walker) .. ')')

    local started
    local osb = walker.OnStartBuild
    walker.OnStartBuild = function(self, unit, order)
        local vx, _, vz = self:GetVelocity()
        started = 10 * math.sqrt(vx * vx + vz * vz)
        return osb(self, unit, order)
    end
    IssueBuildMobile({ walker }, { 615, GetSurfaceHeight(615, 395), 395 }, 'ueb1101', {})

    WaitTicks(5)
    local x1, _, z1 = off:GetPositionXYZ()
    check(failed and failed <= 2, 'the extractor off its deposit fails at once (OnFailedToBuild at ' .. tostring(failed) .. ')')
    check(qlen(off) == 0, 'and leaves the queue (' .. qlen(off) .. ')')
    check(math.abs(x1 - x0) + math.abs(z1 - z0) < 0.05, string.format('and the engineer stays put (moved %.2f)', math.abs(x1 - x0) + math.abs(z1 - z0)))

    for _ = 1, 200 do
        if started then break end
        WaitTicks(1)
    end
    check(started and started <= 0.5, 'the walking engineer starts its build stopped (speed ' .. tostring(started) .. ' a second)')
    ScenarioResult.done = true
end)
