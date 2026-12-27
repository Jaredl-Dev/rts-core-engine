-- Scenario test (tests/scenarios.rs): which pads a patrolling plane low on
-- fuel goes to by itself, and when it gives up (moho's search for a pad,
-- MohoEngine.dll 0x10218c80; dev/probes probe_airrefuel).
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
local function unit(id, army, x, z) return CreateUnitHPR(id, army, x, GetTerrainHeight(x, z), z, 0, 0, 0) end
local function low(army, x, z)
    local p = unit('uea0102', army, x, z)
    p:SetFireState(1)
    p:SetFuelRatio(0.15)
    return p
end
local function patrol(p, x, z) IssuePatrol({ p }, { x + 60, 0, z }) IssuePatrol({ p }, { x, 0, z }) end
-- Whether one of `planes` docks within `ticks`; how many did.
local function docked(planes, ticks)
    local seen, n = {}, 0
    for _ = 1, ticks do
        WaitTicks(1)
        for k, p in planes do
            if not seen[k] and p:IsUnitState('Attached') then seen[k] = true n = n + 1 end
        end
    end
    return n
end
local function clear(list) for _, u in list do if not u:BeenDestroyed() then u:Destroy() end end WaitTicks(2) end
ForkThread(function()
    WaitTicks(2)
    local b = ArmyBrains[1]
    b:__engine_SetStorage("ENERGY", 500000) b:GiveResource("ENERGY", 500000)
    b:__engine_SetStorage("MASS", 50000) b:GiveResource("MASS", 50000)

    -- An ally's pad isn't its own.
    SetAlliance('ARMY_1', 'ARMY_2', 'Ally')
    local pad, p = unit('ueb5202', 'ARMY_2', 662, 134), low('ARMY_1', 632, 134)
    patrol(p, 632, 134)
    check(docked({ p }, 200) == 0 and not p:IsUnitState('Refueling'), 'a plane keeps off an ally\'s pad')
    clear({ pad, p })

    -- On guard and on an aggressive move it goes; in formation it doesn't.
    pad = unit('ueb5202', 'ARMY_1', 662, 134)
    local guard, attack, form = low('ARMY_1', 632, 124), low('ARMY_1', 632, 134), low('ARMY_1', 632, 144)
    IssueGuard({ guard }, pad)
    IssueAggressiveMove({ attack }, { 750, 0, 134 })
    IssueFormPatrol({ form }, { 692, 0, 144 }, 'AttackFormation', 0)
    IssueFormPatrol({ form }, { 632, 0, 144 }, 'AttackFormation', 0)
    local n = docked({ guard, attack }, 250)
    check(n == 2, 'guard and attack move go to the pad: ' .. n)
    check(guard:IsUnitState('Guarding') and guard:GetFuelRatio() > 0.9, 'the guard is back on guard, fuelled')
    check(form:GetFuelRatio() < 0.15, 'one patrolling in formation carries on')
    clear({ guard, attack, form })

    -- Four slots: the other two of six stay on patrol till one is free.
    local six = {}
    for k = 1, 6 do six[k] = low('ARMY_1', 632, 110 + 6 * k) patrol(six[k], 632, 110 + 6 * k) end
    WaitTicks(12)
    local off = 0
    for _, u in six do if u:IsUnitState('Refueling') then off = off + 1 end end
    check(off == 4, 'four of six set off: ' .. off)
    n = docked(six, 500)
    check(n == 6, 'all six docked in the end: ' .. n)
    clear(six)

    -- The pad dies while it's on its way: back to the patrol at once.
    p = low('ARMY_1', 632, 134)
    patrol(p, 632, 134)
    WaitTicks(12)
    check(p:IsUnitState('Refueling') and p:IsUnitState('Patrolling') and table.getn(p:GetCommandQueue()) == 2, 'on its way with its patrol kept')
    pad:Kill()
    WaitTicks(5)
    check(not p:IsUnitState('Refueling') and p:IsUnitState('Patrolling') and table.getn(p:GetCommandQueue()) == 2, 'back on patrol without the pad')
    clear({ p })

    -- A carrier takes it in and lets it out by itself.
    local ship = CreateUnitHPR('uas0303', 'ARMY_1', 512, GetSurfaceHeight(512, 512), 512, 0, 0, 0)
    note('carrier layer ' .. tostring(ship:GetCurrentLayer()))
    p = low('ARMY_1', 490, 512)
    patrol(p, 490, 512)
    check(docked({ p }, 300) == 1, 'it goes into the carrier')
    check(not p:IsUnitState('Attached') and p:IsUnitState('Patrolling') and p:GetFuelRatio() > 0.9, 'and comes out onto its patrol')
    ScenarioResult.done = true
end)
