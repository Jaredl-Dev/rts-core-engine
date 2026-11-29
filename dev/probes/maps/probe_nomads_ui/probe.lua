-- Sim half of probe_nomads_ui: one fully upgraded Nomads commander for army 1
-- (given 3 orbital strike missiles while its silo builds one), and a tank
-- whose command and toggle caps a script changes. Needs the Nomads featured
-- mod mounted.
local armies = ListArmies()
for _, brain in ArmyBrains do
    for _, u in brain:GetListOfUnits(categories.ALLUNITS, false) or {} do
        if not u:BeenDestroyed() then u:Destroy() end
    end
end
ForkThread(function()
    WaitSeconds(1)
    local acu = CreateUnitHPR('xnl0001', armies[1], 405, GetTerrainHeight(405, 610), 610, 0, 0, 0)
    WaitSeconds(5)
    for _, e in { 'AdvancedEngineering', 'T3Engineering', 'IntelProbe', 'IntelProbeAdv', 'OrbitalBombardment', 'OrbitalBombardmentHeavy' } do
        local ok, err = pcall(acu.CreateEnhancement, acu, e)
        LOG('PROBE sim enhancement ' .. e .. ' ' .. tostring(ok) .. ' has ' .. tostring(acu:HasEnhancement(e)) .. ' ' .. tostring(not ok and err or ''))
        WaitSeconds(0.5)
    end
    LOG('PROBE sim acu script cap ' .. tostring(acu:TestCommandCaps('RULEUCC_Script')) .. ' tactical ' .. tostring(acu:TestCommandCaps('RULEUCC_Tactical')))
    -- A tank given caps its blueprint lacks, and one taken away.
    local tank = CreateUnitHPR('uel0201', armies[1], 415, GetTerrainHeight(415, 612), 612, 0, 0, 0)
    tank:AddCommandCap('RULEUCC_Script')
    tank:AddCommandCap('RULEUCC_Teleport')
    tank:AddToggleCap('RULEUTC_ShieldToggle')
    tank:RemoveCommandCap('RULEUCC_Patrol')
    LOG('PROBE sim tank script cap ' .. tostring(tank:TestCommandCaps('RULEUCC_Script')))
    acu:GiveTacticalSiloAmmo(3)
    LOG('PROBE sim ammo ' .. tostring(acu:GetTacticalSiloAmmoCount()))
end)
