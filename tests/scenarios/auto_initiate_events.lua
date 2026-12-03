-- Scenario test (tests/scenarios.rs): ARMY_1 / ARMY_2 have no AI; checks go
-- into ScenarioResult, which the test reads once `done` is set.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
local function done() ScenarioResult.done = true end
-- An idle aircraft whose `AutoInitiateAttackCommand` weapon finds a target in
-- range starts an attack on it, and the attack resets the weapon in the same
-- tick: OnGotTarget, OnLostTarget (a `NeedPrep` weapon: OnGotTarget again),
-- then OnGotTarget on the next tick. Also under ground fire (fire state 2,
-- FAF's default for experimentals). Real game: dev/probes probe_tgt_autoinit,
-- probe_tgt_bandidle (Novax xea0002, gunship uea0203).
local function tough(u)
    u:SetMaxHealth(1000000) u:SetHealth(nil, 1000000)
    u:SetCanTakeDamage(false)
end
local function lane(name, bp, x, z, up, tbp, dx)
    local u = CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z) + up, z, 0, 0, 0)
    tough(u)
    local L = { name = name, u = u, w = u:GetWeapon(1), ev = {}, x = x + dx, z = z, tbp = tbp }
    for _, nm in { 'OnGotTarget', 'OnLostTarget' } do
        local event = nm
        local mine
        mine = function(self, a, b)
            table.insert(L.ev, { GetGameTick(), event })
            self[event] = nil
            local r = self[event](self, a, b)
            self[event] = mine
            return r
        end
        L.w[event] = mine
    end
    return L
end
ForkThread(function()
    WaitTicks(2)
    local lanes = {
        lane('novax', 'xea0002', 390, 565, 75, 'ueb1201', 12),
        lane('gunship', 'uea0203', 420, 665, 20, 'uel0201', 8),
    }
    check(lanes[1].u:GetFireState() == 2, 'the Novax (experimental) starts at ground fire')
    WaitTicks(10)
    for _, L in lanes do
        local t = CreateUnitHPR(L.tbp, 'ARMY_2', L.x, GetTerrainHeight(L.x, L.z), L.z, 0, 0, 0)
        t:SetFireState(1) tough(t)
    end
    WaitTicks(20)
    for _, L in lanes do
        local s = ''
        for _, e in L.ev do s = s .. ' ' .. e[1] .. ':' .. e[2] end
        note(L.name .. s)
        check(L.u:IsUnitState('Attacking'), L.name .. ' started an attack on what it found')
        local e = L.ev
        local want = { 'OnGotTarget', 'OnLostTarget' }
        if L.name == 'novax' then table.insert(want, 'OnGotTarget') end
        table.insert(want, 'OnGotTarget')
        local same = table.getn(e) == table.getn(want)
        for i, w in want do same = same and e[i] and e[i][2] == w end
        check(same, L.name .. ': got, lost' .. (L.name == 'novax' and ', prep' or '') .. ', got:' .. s)
        if same then
            local n = table.getn(e)
            for i = 2, n - 1 do check(e[i][1] == e[1][1], L.name .. ': the reset in the tick the target was found:' .. s) end
            check(e[n][1] == e[1][1] + 1, L.name .. ': the target taken back the next tick:' .. s)
        end
    end
    done()
end)
