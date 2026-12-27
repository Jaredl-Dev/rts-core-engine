-- Scenario test (tests/scenarios.rs): a winged aircraft whose orders are
-- cleared settles about a second's flight ahead (dev/probes probe_airstop),
-- whatever the order was. Ours flew on to the order's point.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
ForkThread(function()
    WaitTicks(2)
    local list = {}
    for i, bp in { 'uea0102', 'uea0303', 'uea0103' } do
        for j, order in { 'move', 'patrol', 'attack' } do
            local x, z = 200, 60 + i * 60 + j * 18
            local u = CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z) + 18, z, 0, math.pi / 2, 0)
            u:SetFireState(1)
            local far = { x + 500, GetTerrainHeight(x + 500, z), z }
            if order == 'move' then IssueMove({ u }, far)
            elseif order == 'patrol' then IssuePatrol({ u }, far) IssuePatrol({ u }, { x, GetTerrainHeight(x, z), z })
            else IssueAttack({ u }, far) end
            table.insert(list, { u = u, name = bp .. ' ' .. order })
        end
    end
    WaitTicks(50)
    for _, r in list do
        local p = r.u:GetPosition()
        local vx, _, vz = r.u:GetVelocity()
        r.x, r.z, r.speed = p[1], p[3], 10 * math.sqrt(vx * vx + vz * vz)
        check(r.speed > 5, r.name .. ' should be under way')
        IssueClearCommands({ r.u })
    end
    WaitTicks(200)
    for _, r in list do
        local p = r.u:GetPosition()
        local on = VDist2(p[1], p[3], r.x, r.z)
        note(string.format('%s: at %.1f a second, settled %.1f on', r.name, r.speed, on))
        check(math.abs(on - r.speed) < 4, string.format('%s: settled %.1f on, expected about %.1f', r.name, on, r.speed))
    end
    ScenarioResult.done = true
end)
