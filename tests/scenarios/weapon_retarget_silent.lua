-- Scenario test (tests/scenarios.rs): a weapon that goes from one target
-- straight to another tells its script nothing. Moho's target task ends in
-- one UnitWeapon::SetTarget, which runs OnLostTarget only for a target
-- replaced by none and OnGotTarget only for a target taken with none held
-- (real game: dev/probes/maps/probe_retarget). A script that turns its weapon
-- off in OnLostTarget (LOUD's packing state) so never hears OnGotTarget for a
-- weapon that is off.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
ForkThread(function()
    WaitTicks(2)
    local function spawn(bp, army, x, z)
        return CreateUnitHPR(bp, army, x, GetTerrainHeight(x, z), z, 0, 0, 0)
    end
    local pd = spawn('ueb2101', 'ARMY_1', 400, 600)
    local a = spawn('ueb1101', 'ARMY_2', 410, 600)
    a:SetCanTakeDamage(false)
    local wep = pd:GetWeapon(1)
    local log, off = {}, false
    for _, name in { 'OnLostTarget', 'OnGotTarget' } do
        local cb = name
        wep[cb] = function(self)
            table.insert(log, (cb == 'OnLostTarget' and 'lost' or 'got') .. (off and '-off' or ''))
            if cb == 'OnLostTarget' then
                off = true
                self:SetEnabled(false)
            end
            return getmetatable(self)[cb](self)
        end
    end
    WaitTicks(12)
    check(wep:GetCurrentTarget() == a, 'holds the first target')
    check(table.concat(log, ' ') == 'got', 'OnGotTarget once for the first target: ' .. table.concat(log, ' '))
    local b = spawn('ueb1101', 'ARMY_2', 386, 600)
    b:SetCanTakeDamage(false)
    WaitTicks(10)
    check(wep:GetCurrentTarget() == a, 'keeps it with another in range')
    a:Destroy()
    WaitTicks(10)
    check(wep:GetCurrentTarget() == b, 'takes the other target')
    check(table.concat(log, ' ') == 'got', 'the switch runs no callback: ' .. table.concat(log, ' '))
    b:Destroy()
    WaitTicks(10)
    check(wep:GetCurrentTarget() == nil, 'no target left')
    check(table.concat(log, ' ') == 'got lost', 'OnLostTarget once when nothing is left: ' .. table.concat(log, ' '))
    ScenarioResult.done = true
end)
