-- Scenario test (tests/scenarios.rs): an engineer on an attack-move or a
-- patrol passes by props of a resource its army has more than 3/4 of its
-- storage of, as in the real game (dev/probes probe_reclaimfull). It
-- finishes what it has begun, and a Reclaim order never looks at storage.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local ENV = '/env/evergreen/props/'
local ROCK, LOG01, TREE = ENV .. 'rocks/fieldstone01_prop.bp', ENV .. 'logs/log01_prop.bp', ENV .. 'trees/pine06_prop.bp'
local WRECK = '/props/defaultwreckage/defaultwreckage_prop.bp'
local brain = ArmyBrains[1]
local want = { MASS = 0.5, ENERGY = 0.5 }
local function hold()
    for kind, share in want do
        local d = share * 1000 - brain:GetEconomyStored(kind)
        if d > 0 then brain:GiveResource(kind, d) else brain:TakeResource(kind, -d) end
    end
end
local function wait(n) for _ = 1, n do hold() WaitTicks(2) end end
local function prop(bp, x, z, mass, energy)
    local p = CreateProp({ x, GetTerrainHeight(x, z), z }, bp)
    p:SetMaxReclaimValues(5, mass, energy)
    return p
end
-- One engineer among a rock, a log, a tree and a wreck; what's left after.
local function run(name, mass, energy, issue, expected)
    want.MASS, want.ENERGY = mass, energy
    wait(5)
    local eng = CreateUnitHPR('uel0105', 'ARMY_1', 400, GetTerrainHeight(400, 600), 600, 0, 0, 0)
    local props = { rock = prop(ROCK, 403, 602, 10, 0), log = prop(LOG01, 403, 598, 0, 10), tree = prop(TREE, 400, 603, 10, 10), wreck = prop(WRECK, 400, 597, 10, 10) }
    issue(eng, props)
    wait(110)
    for _, k in { 'rock', 'log', 'tree', 'wreck' } do
        check(props[k]:BeenDestroyed() == (expected[k] == true), name .. ': the ' .. k .. (expected[k] and ' should be reclaimed' or ' should be left'))
        if not props[k]:BeenDestroyed() then props[k]:Destroy() end
    end
    eng:Destroy()
end
local function goal(x) return { x, GetTerrainHeight(x, 600), 600 } end
local function attackMove(eng) IssueAggressiveMove({ eng }, goal(406)) end
local function patrol(eng) IssuePatrol({ eng }, goal(404)) IssuePatrol({ eng }, goal(400)) end
ForkThread(function()
    WaitTicks(2)
    brain:__engine_SetStorage('MASS', 1000) brain:__engine_SetStorage('ENERGY', 1000)
    WaitTicks(2)
    local all = { rock = true, log = true, tree = true, wreck = true }
    run('room for both', 0.7, 0.7, attackMove, all)
    run('both full', 1, 1, attackMove, {})
    run('both full, patrol', 1, 1, patrol, {})
    run('mass full', 0.8, 0.5, attackMove, { log = true, tree = true })
    run('energy full', 0.5, 0.8, attackMove, { rock = true, tree = true, wreck = true })
    run('both full, ordered', 1, 1, function(eng, p)
        IssueReclaim({ eng }, p.rock) IssueReclaim({ eng }, p.log) IssueReclaim({ eng }, p.tree) IssueReclaim({ eng }, p.wreck)
    end, all)
    -- Storage fills partway through a rock: it is finished, the next one left.
    want.MASS, want.ENERGY = 0.5, 0.5
    wait(5)
    local eng = CreateUnitHPR('uel0105', 'ARMY_1', 400, GetTerrainHeight(400, 600), 600, 0, 0, 0)
    local big, small = prop(ROCK, 402, 602, 60, 0), prop(ROCK, 405, 602, 10, 0)
    IssuePatrol({ eng }, goal(404)) IssuePatrol({ eng }, goal(400))
    for _ = 1, 40 do
        wait(1)
        if eng:IsUnitState('Reclaiming') then break end
    end
    want.MASS, want.ENERGY = 1, 1
    wait(100)
    check(big:BeenDestroyed(), 'the rock begun with room is finished')
    check(not small:BeenDestroyed(), 'the next one is left once full')
    -- And there is room again.
    want.MASS = 0.5
    wait(60)
    check(small:BeenDestroyed(), 'reclaim goes on once there is room')
    ScenarioResult.done = true
end)
