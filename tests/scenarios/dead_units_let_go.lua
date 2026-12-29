-- Scenario test (tests/scenarios.rs, `dead_units_let_go`): a destroyed unit
-- and a living one, for the test to look up in the engine's table of weapons.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) LOG('SCN FAIL ', msg) end end
ForkThread(function()
    WaitTicks(2)
    local function spawn(x) return CreateUnitHPR('uel0201', 'ARMY_1', x, GetTerrainHeight(x, 600.5), 600.5, 0, 0, 0) end
    local dead, alive = spawn(400.5), spawn(420.5)
    check(dead:GetWeaponCount() > 0, 'the unit has weapons')
    ScenarioResult.dead, ScenarioResult.alive = tonumber(dead.EntityId), tonumber(alive.EntityId)
    dead:Destroy()
    check(dead:GetWeaponCount() > 0, 'a unit destroyed this beat still has its weapons')
    WaitTicks(2)
    check(alive:GetWeaponCount() > 0, 'a living unit keeps its weapons')
    ScenarioResult.done = true
end)
