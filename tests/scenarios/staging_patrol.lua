-- Scenario test (tests/scenarios.rs): patrolling planes low on fuel or hurt
-- go to an air staging pad by themselves, are served, and go back to their
-- patrol (moho's CUnitPatrolTask, dev/probes probe_air_fuel patrol_pad and
-- patrol_hurt); ones that are neither, or on a move, don't.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
ForkThread(function()
    WaitTicks(2)
    local b = ArmyBrains[1]
    b:__engine_SetStorage("ENERGY", 500000) b:GiveResource("ENERGY", 500000)
    b:__engine_SetStorage("MASS", 50000) b:GiveResource("MASS", 50000)
    -- The older pad is the one it picks, though the other is nearer.
    local far = CreateUnitHPR('ueb5202', 'ARMY_1', 720, GetTerrainHeight(720, 134), 134, 0, 0, 0)
    local near = CreateUnitHPR('ueb5202', 'ARMY_1', 650, GetTerrainHeight(650, 160), 160, 0, 0, 0)
    local planes = {}
    for k, name in { 'dry', 'hurt', 'fit', 'mover' } do
        local p = CreateUnitHPR('uea0102', 'ARMY_1', 622, GetTerrainHeight(622, 134), 113 + k * 6, 0, math.pi / 2, 0)
        p:SetFireState(1)
        planes[name] = p
    end
    WaitTicks(5)
    planes.dry:SetFuelRatio(0.15)
    planes.hurt:SetHealth(planes.hurt, planes.hurt:GetMaxHealth() * 0.7)
    planes.fit:SetFuelRatio(0.5) planes.fit:SetHealth(planes.fit, planes.fit:GetMaxHealth() * 0.8)
    planes.mover:SetFuelRatio(0.15)
    for name, p in planes do
        for i = 1, 8 do
            local x = 622 + 60 * math.mod(i, 2)
            if name == 'mover' then IssueMove({ p }, { x, 0, 134 }) elseif i < 3 then IssuePatrol({ p }, { x, 0, 134 }) end
        end
    end
    local docked, left = {}, {}
    for t = 1, 500 do
        WaitTicks(1)
        for name, p in planes do
            if p:IsUnitState('Attached') then
                docked[name] = docked[name] or t
                check(p:GetParent() == far, name .. ' is on the older pad')
            elseif docked[name] and not left[name] then
                left[name] = t
                check(p:GetFuelRatio() > 0.98 and p:GetHealthPercent() == 1, name .. ' leaves served')
            end
        end
    end
    for _, name in { 'dry', 'hurt' } do
        note(name .. ' docked ' .. tostring(docked[name]) .. ' left ' .. tostring(left[name]))
        check(docked[name] and left[name], name .. ' went to the pad and left it')
        local p = planes[name]
        check(p:IsUnitState('Patrolling') and table.getn(p:GetCommandQueue()) == 2, name .. ' is back on its patrol')
        local seen = {}
        for _ = 1, 120 do WaitTicks(1) seen[p:GetPosition()[1] > 652] = true end
        check(seen[true] and seen[false], name .. ' flies its patrol')
    end
    check(not docked.fit, 'one with fuel and health enough stays on patrol')
    check(not docked.mover, 'one on a move goes on')
    ScenarioResult.done = true
end)
