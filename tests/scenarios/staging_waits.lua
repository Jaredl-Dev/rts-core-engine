-- Scenario test (tests/scenarios.rs): planes a full air staging pad has no
-- room for wait in the air by it, with their order; a docked one leaves by
-- itself once refuelled, and the next comes down (moho's CUnitRefuel). Ours
-- dropped the order and landed them in a heap under the pad (issue #343).
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
ForkThread(function()
    WaitTicks(2)
    local pad = CreateUnitHPR('ueb5202', 'ARMY_1', 662, GetTerrainHeight(662, 134), 134, 0, 0, 0)
    -- A pad holds four interceptors.
    local planes, docked = {}, {}
    for k = 1, 6 do
        planes[k] = CreateUnitHPR('uea0102', 'ARMY_1', 622, GetTerrainHeight(622, 134), 113 + k * 6, 0, math.pi / 2, 0)
        planes[k]:SetFireState(1)
    end
    WaitTicks(10)
    for _, p in planes do p:SetFuelRatio(0.5) end
    IssueTransportLoad(planes, pad)
    -- One goes on somewhere after: only once it's refuelled.
    IssueMove({ planes[1] }, { 622, 0, 90 })
    local waited = false
    for t = 1, 900 do
        WaitTicks(1)
        local n = 0
        for k, p in planes do
            if p:IsUnitState('Attached') then
                n = n + 1
                docked[k] = true
            elseif docked[k] and docked[k] ~= 'left' then
                docked[k] = 'left'
                check(p:GetFuelRatio() > 0.98, k .. ' left refuelled, not at ' .. p:GetFuelRatio())
            end
        end
        check(n <= 4, 'four at once at most')
        if n > 0 then
            for k, p in planes do
                if not docked[k] then
                    waited = true
                    if p:GetCurrentLayer() ~= 'Air' or table.getn(p:GetCommandQueue()) == 0 then
                        check(false, k .. ' waits in the air with its order')
                    end
                end
            end
        end
    end
    check(waited, 'the others waited')
    for k = 1, 6 do check(docked[k] == 'left', k .. ' docked and left: ' .. tostring(docked[k])) end
    WaitTicks(400)
    -- Nobody ends up under the pad.
    for k, p in planes do
        local at = p:GetPosition()
        check(p:GetCurrentLayer() == 'Air' or VDist2(at[1], at[3], 662, 134) > 2.5, k .. ' did not land under the pad')
    end
    check(planes[6]:GetCurrentLayer() == 'Land', 'idle after, they land')
    ScenarioResult.done = true
end)
