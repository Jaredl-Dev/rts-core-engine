-- Scenario test (tests/scenarios.rs): planes line up with their slot on an
-- air staging pad on the way down, so docking hardly moves or turns them.
-- The real game's (base game Lua, dev/probes probe_padqueue): a UEF pad's
-- four slots face 45, 135, -45 and -135 degrees, a plane turns about 1 and
-- moves 0.3 to 0.8 as it docks. Ours came down over the middle of the pad,
-- turned 70 degrees or more in the tick it docked, and all faced the same way.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
local function yaw(u)
    local q = u:GetOrientation()
    return math.atan2(2 * (q[1] * q[3] + q[4] * q[2]), 1 - 2 * (q[1] * q[1] + q[2] * q[2])) * 180 / math.pi
end
local function turned(a, b)
    local d = math.mod(math.abs(a - b), 360)
    return math.min(d, 360 - d)
end
ForkThread(function()
    WaitTicks(2)
    local pad = CreateUnitHPR('ueb5202', 'ARMY_1', 662, GetTerrainHeight(662, 134), 134, 0, 0, 0)
    local planes, last, docked = {}, {}, {}
    for k = 1, 4 do
        local z = 119 + k * 6
        planes[k] = CreateUnitHPR('uea0102', 'ARMY_1', 622, GetTerrainHeight(622, z), z, 0, math.pi / 2, 0)
        planes[k]:SetFireState(1)
    end
    WaitTicks(10)
    for _, u in planes do u:SetFuelRatio(0.3) end
    IssueTransportLoad(planes, pad)
    local left = 4
    for t = 1, 400 do
        WaitTicks(1)
        for k, u in planes do
            local p, h = u:GetPosition(), yaw(u)
            if u:IsUnitState('Attached') and not docked[k] then
                docked[k] = h
                left = left - 1
                local was = last[k]
                local moved, turn = VDist2(p[1], p[3], was[1], was[2]), turned(h, was[3])
                note(string.format('plane %d docked at t=%d facing %.0f, moved %.2f, turned %.1f', k, t, h, moved, turn))
                check(moved < 1.1, 'plane ' .. k .. ' jumped ' .. moved .. ' as it docked')
                check(turn < 10, 'plane ' .. k .. ' turned ' .. turn .. ' as it docked')
            end
            last[k] = { p[1], p[3], h }
        end
        if left == 0 then break end
    end
    check(left == 0, left .. ' planes never docked')
    for a = 1, 4 do
        for b = a + 1, 4 do
            if docked[a] and docked[b] then
                check(turned(docked[a], docked[b]) > 80, 'planes ' .. a .. ' and ' .. b .. ' face the same way')
            end
        end
    end
    ScenarioResult.done = true
end)
