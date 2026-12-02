-- Scenario test (tests/scenarios.rs): when a Novax satellite ordered onto a
-- target first fires depends on its army's energy, as in the real game
-- (FAF probe probe_rf_novax, 2026-12-02).
-- FAF's beam weapon (`DefaultBeamWeapon.RackSalvoFireReadyState`) drops back to
-- `IdleState` unless stored energy >= `EnergyRequired` (72000) or income >=
-- `EnergyDrainPerSecond` (5000/s). The engine's `OnFire` comes every reload
-- (200 ticks) whether or not the script fires, so a poor army waits for the
-- first `OnFire` after its store passes 72000 (into the ready state) and the
-- next one (the shot): real 49 s after the order at 2500 E/s from empty.
-- A rich army fires about 8 s after the order: real 8.3 s on a cruiser on
-- the water (the tester's "satellite not firing on the cruiser").
--   ARMY_1: 500000 stored, Novax on a cruiser (ues0202) at sea.
--   ARMY_2: one T3 power generator (2500 E/s), storage from empty, Novax on
--           a shield-less T2 power generator (ueb1201) on land.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
local function ground(x, z) return GetTerrainHeight(x, z) end
ForkThread(function()
    WaitTicks(2)
    local rich, poor = ArmyBrains[1], ArmyBrains[2]
    rich:__engine_SetStorage("ENERGY", 500000) rich:GiveResource("ENERGY", 500000)
    poor:__engine_SetStorage("ENERGY", 300000)
    CreateUnitHPR('ueb1301', 'ARMY_2', 420, ground(420, 680), 680, 0, 0, 0)
    local cruiser = CreateUnitHPR('ues0202', 'ARMY_2', 480, GetSurfaceHeight(480, 520), 520, 0, 0, 0)
    cruiser:SetFireState(1)
    local pgen = CreateUnitHPR('ueb1201', 'ARMY_1', 400, ground(400, 600), 600, 0, 0, 0)
    local function sat(army, x, z)
        local u = CreateUnitHPR('xea0002', army, x, ground(x, z) + 75, z, 0, 0, 0)
        u:Open()
        return u
    end
    local a = sat('ARMY_1', 480, 454)
    local b = sat('ARMY_2', 400, 666)
    WaitTicks(1)
    IssueClearCommands({ a }) IssueAttack({ a }, cruiser)
    IssueClearCommands({ b }) IssueAttack({ b }, pgen)
    local t0 = GetGameTick()
    local hitA, hitB, full
    local hpA, hpB = cruiser:GetHealth(), pgen:GetHealth()
    for _ = 1, 900 do
        WaitTicks(1)
        local t = GetGameTick() - t0
        if not full and poor:GetEconomyStored('ENERGY') >= 72000 then full = t end
        if not hitA and (cruiser.Dead or cruiser:GetHealth() < hpA) then hitA = t end
        if not hitB and (pgen.Dead or pgen:GetHealth() < hpB) then hitB = t end
        if hitA and hitB then break end
    end
    note(string.format('first damage: rich on the cruiser %s, poor %s (store full at %s)', tostring(hitA), tostring(hitB), tostring(full)))
    check(hitA and hitA <= 150, 'a Novax with energy fires on a cruiser within 15 s (real 8.3 s): ' .. tostring(hitA))
    check(full and hitB and hitB > full, 'a Novax without the energy for a shot holds fire: ' .. tostring(hitB) .. ' store full at ' .. tostring(full))
    -- Up to two reloads (the OnFire that finds the store short of 72000 by a
    -- little, then the one into the ready state), plus the aim settling
    -- (`FiringTolerance` 0) on a circling satellite: here 434 (real 209, its
    -- OnFire came after the store filled).
    check(full and hitB and hitB <= full + 470, 'and fires within two reloads once the store has it: ' .. tostring(hitB))
    ScenarioResult.done = true
end)
