-- Sim half of probe_script_click: two tanks to give script orders to, a tank
-- given every command and toggle cap, and two tactical launchers: one given a
-- full store of missiles while it builds one, one filled first and then put
-- in auto mode and given a build order; and a fast one left to fill itself
-- and then given build orders.
local armies = ListArmies()
for _, brain in ArmyBrains do
    for _, u in brain:GetListOfUnits(categories.ALLUNITS, false) or {} do
        if not u:BeenDestroyed() then u:Destroy() end
    end
end
ForkThread(function()
    WaitSeconds(1)
    local brain = GetArmyBrain(armies[1])
    brain:GiveStorage('MASS', 50000) brain:GiveStorage('ENERGY', 500000)
    brain:GiveResource('MASS', 50000) brain:GiveResource('ENERGY', 500000)
    local function make(id, x, z)
        return CreateUnitHPR(id, armies[1], x, GetTerrainHeight(x, z), z, 0, 0, 0)
    end
    -- (The armies' commanders are gone, and their storage with them: a
    -- Paragon pays for the missiles.)
    make('xab1401', 360, 570)
    make('uel0201', 396, 616)
    make('uel0201', 400, 616)
    local caps = make('uel0202', 412, 618)
    for _, c in { 'Move', 'Stop', 'Attack', 'Guard', 'Patrol', 'RetaliateToggle', 'Repair', 'Capture', 'Transport', 'CallTransport', 'Nuke', 'Tactical', 'Teleport', 'Ferry', 'SiloBuildTactical', 'SiloBuildNuke', 'Sacrifice', 'Pause', 'Overcharge', 'Dive', 'Reclaim', 'SpecialAction', 'Dock', 'Script', 'Invalid' } do
        local ok, err = pcall(caps.AddCommandCap, caps, 'RULEUCC_' .. c)
        if not ok then LOG('PROBE sim cap ' .. c .. ' ERR ' .. string.sub(tostring(err), 1, 80)) end
    end
    for _, c in { 'Shield', 'Weapon', 'Jamming', 'Intel', 'Production', 'Stealth', 'Generic', 'Special', 'Cloak' } do
        local ok, err = pcall(caps.AddToggleCap, caps, 'RULEUTC_' .. c .. 'Toggle')
        if not ok then LOG('PROBE sim toggle ' .. c .. ' ERR ' .. string.sub(tostring(err), 1, 80)) end
    end
    local s1 = make('ueb2108', 385, 600)
    local s2 = make('ueb2108', 385, 590)
    WaitSeconds(1)
    local room = 0
    for _, w in s1:GetBlueprint().Weapon do room = math.max(room, w.MaxProjectileStorage or 0) end
    LOG('PROBE sim silo room ' .. room)
    local function state(name, u)
        LOG(string.format('PROBE sim silo %s t=%d building=%s ammo=%d progress=%.3f mass=%d energy=%d', name, GetGameTick(), tostring(u:IsUnitState('SiloBuildingAmmo')), u:GetTacticalSiloAmmoCount(), u:GetWorkProgress(), brain:GetEconomyStored('MASS'), brain:GetEconomyStored('ENERGY')))
    end
    -- S3: a fast launcher left in auto mode until it stops by itself, then
    -- given two build orders, then one more a while later.
    local s3 = make('ueb2108', 385, 580)
    s3:SetBuildRate(4800)
    ForkThread(function()
        WaitSeconds(10)
        state('S3 auto', s3)
        IssueSiloBuildTactical({ s3 })
        IssueSiloBuildTactical({ s3 })
        WaitSeconds(6)
        state('S3 two orders', s3)
        IssueSiloBuildTactical({ s3 })
        WaitSeconds(6)
        state('S3 third order', s3)
        s3:SetAutoMode(false)
        s3:SetAutoMode(true)
        WaitSeconds(6)
        state('S3 auto again', s3)
    end)
    -- S4: a fast launcher out of auto mode given nine build orders while
    -- empty (room for six).
    local s4 = make('ueb2108', 385, 570)
    s4:SetAutoMode(false)
    s4:SetBuildRate(4800)
    ForkThread(function()
        WaitSeconds(1)
        state('S4 start', s4)
        for i = 1, 9 do IssueSiloBuildTactical({ s4 }) end
        for i = 1, 4 do
            WaitSeconds(4)
            state('S4 nine orders', s4)
        end
    end)
    -- S1: building one, then filled.
    IssueSiloBuildTactical({ s1 })
    -- S2: filled, then auto mode and a build order.
    s2:GiveTacticalSiloAmmo(room)
    WaitSeconds(3)
    state('S1 before', s1)
    s1:GiveTacticalSiloAmmo(room)
    s2:SetAutoMode(true)
    IssueSiloBuildTactical({ s2 })
    for i = 1, 16 do
        WaitSeconds(3)
        state('S1', s1)
        state('S2', s2)
    end
    LOG('PROBE sim silo done')
end)
