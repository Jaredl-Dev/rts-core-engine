-- Differential probe: a platoon squad that had units and was emptied. Is it
-- nil (as a squad never used is: probe_ai_platoon) or an empty table?
-- LOUD's air AI moves planes 'Unassigned' -> 'Attack' -> back, and counts
-- GetSquadUnits('Unassigned') with table.getn.
--   real game: powershell -ExecutionPolicy Bypass -File dev\probes\run_faf.ps1 probe_squadempty
--   ours:      cargo run --release -- --headless --ticks 120 --script dev/probes/maps/probe_squadempty/probe.lua
local armies = ListArmies()
local w, h = GetMapSize()
local cx, cz = w / 2, h / 2

local function R(label, v)
    if v == nil then
        LOG('PROBE ', label, ' nil')
    elseif type(v) == 'table' and v[1] == nil and table.getn(v) == 0 then
        local n = 0
        for _ in v do n = n + 1 end
        LOG('PROBE ', label, ' table n=0 keys=', n)
    elseif type(v) == 'table' then
        LOG('PROBE ', label, ' table n=', table.getn(v))
    else
        LOG('PROBE ', label, ' ', type(v))
    end
end
local function P(label, v)
    if type(v) == 'table' and v[3] then
        LOG('PROBE ', label, ' ', string.format('%.2f %.2f %.2f', v[1], v[2], v[3]))
    else
        R(label, v)
    end
end

ForkThread(function()
    WaitTicks(5)
    local brain = ArmyBrains[1]
    local t = {}
    for i = 1, 3 do
        t[i] = CreateUnitHPR('uel0201', armies[1], cx + i * 3, GetTerrainHeight(cx + i * 3, cz), cz, 0, 0, 0)
    end
    local p = brain:MakePlatoon('', '')
    brain:AssignUnitsToPlatoon(p, t, 'Unassigned', 'None')
    R('start unassigned', p:GetSquadUnits('Unassigned'))
    R('never attack', p:GetSquadUnits('Attack'))
    R('never attackpos', p:GetSquadPosition('Attack'))

    brain:AssignUnitsToPlatoon(p, t, 'Attack', 'None')
    R('moved unassigned', p:GetSquadUnits('Unassigned'))
    P('moved unassignedpos', p:GetSquadPosition('Unassigned'))
    P('moved attackpos', p:GetSquadPosition('Attack'))
    R('moved attack', p:GetSquadUnits('Attack'))
    R('moved platoon', p:GetPlatoonUnits())

    brain:AssignUnitsToPlatoon(p, { t[1] }, 'Unassigned', 'None')
    R('one back unassigned', p:GetSquadUnits('Unassigned'))
    R('one back attack', p:GetSquadUnits('Attack'))

    -- Emptied by death: the only 'Unassigned' unit killed, then gone.
    t[1]:Kill()
    R('killed t0 unassigned', p:GetSquadUnits('Unassigned'))
    WaitTicks(80)
    LOG('PROBE gone ', tostring(t[1]:BeenDestroyed()))
    R('killed gone unassigned', p:GetSquadUnits('Unassigned'))
    P('killed gone unassignedpos', p:GetSquadPosition('Unassigned'))
    R('killed gone attack', p:GetSquadUnits('Attack'))

    -- Every unit out to another platoon: the squads of an emptied platoon.
    local q = brain:MakePlatoon('', '')
    brain:AssignUnitsToPlatoon(q, { t[2], t[3] }, 'Attack', 'None')
    R('empty platoon attack', p:GetSquadUnits('Attack'))
    R('empty platoon units', p:GetPlatoonUnits())
    LOG('PROBE exists ', tostring(brain:PlatoonExists(p)))
    P('empty platoon pos', p:GetPlatoonPosition())
    P('empty platoon attackpos', p:GetSquadPosition('Attack'))
    for _, dt in {1, 10, 50} do
        WaitTicks(dt)
        LOG('PROBE exists after ', dt, ' ', tostring(brain:PlatoonExists(p)))
    end
    -- A named platoon emptied the same way.
    local n = brain:MakePlatoon('ProbeNamed', '')
    n:UniquelyNamePlatoon('ProbeNamed')
    brain:AssignUnitsToPlatoon(n, { t[2] }, 'Unassigned', 'None')
    brain:AssignUnitsToPlatoon(q, { t[2] }, 'Attack', 'None')
    LOG('PROBE named exists ', tostring(brain:PlatoonExists(n)))
    WaitTicks(10)
    LOG('PROBE named exists after 10 ', tostring(brain:PlatoonExists(n)))
    LOG('PROBE done')
end)
