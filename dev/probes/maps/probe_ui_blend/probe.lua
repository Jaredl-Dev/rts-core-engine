-- Sim half of probe_ui_blend: one UEF commander for army 1, so the orders and
-- build panels show.
local armies = ListArmies()
for _, brain in ArmyBrains do
    for _, u in brain:GetListOfUnits(categories.ALLUNITS, false) or {} do
        if not u:BeenDestroyed() then u:Destroy() end
    end
end
ForkThread(function()
    WaitSeconds(1)
    local acu = CreateUnitHPR('uel0001', armies[1], 405, GetTerrainHeight(405, 610), 610, 0, 0, 0)
    acu:SetFireState(1)
end)
