-- Differential probe: when a capture's progress moves against when its energy
-- is taken, and when it finishes. "PROBE ..." lines, compared with
-- probe_diff.py.
--   real game (Windows): dev/probes/run_faf.ps1 probe_capture_timing 240
--   ours: cargo run -- --headless --no-ai --ticks 2000 --script dev/probes/maps/probe_capture_timing/probe.lua
-- Each case runs alone in army 1, with no income, so the energy gone from
-- storage is what the case has paid.
--   one, wall, mex: one engineer (build rate 20), targets of different cost
--   slow: build rate 7, so another tick count
--   two: two engineers on one generator, both work bars logged
--   one5, two5: the same at build rate 5
--   paused: paused for six ticks part way; prepaused: paused throughout
--   stall: the storage empty, then fed less than a tick's cost, then the rest
--   free, tick1: GetCaptureCosts overridden to cost nothing / last one tick
--   event: a CreateEconomyEvent of the same cost, for comparison
local armies = ListArmies()
for _, brain in ArmyBrains do
    for _, u in brain:GetListOfUnits(categories.ALLUNITS, false) or {} do
        if not u:BeenDestroyed() then u:Destroy() end
    end
end
local fmt = string.format
local function indexOf(name)
    for i, a in armies do
        if a == name then return i end
    end
end
local A1, CIV = 1, indexOf('NEUTRAL_CIVILIAN')
SetAlliance(A1, CIV, 'Enemy') SetAlliance(CIV, A1, 'Enemy')
local brain = ArmyBrains[A1]
local X, Z = 760, 336

local function make(bp, army, x, z)
    return CreateUnitHPR(bp, army, x, GetTerrainHeight(x, z), z, 0, 0, 0)
end
local okp, props = pcall(GetReclaimablesInRect, Rect(X - 16, Z - 16, X + 220, Z + 16))
for _, r in okp and props or {} do
    if IsProp(r) and not r:BeenDestroyed() then r:Destroy() end
end
for i = 0, 3 do
    make('ueb1105', A1, 608 + 4 * i, 80)
    make('ueb1106', A1, 608 + 4 * i, 86)
end

local t0 = GetGameTick()
local mark = 0
local function now() return GetGameTick() - t0 end
local function stored() return brain:GetEconomyStored('ENERGY') end
local function begin()
    brain:GiveResource('MASS', 100000) brain:GiveResource('ENERGY', 1000000)
    WaitTicks(5)
    t0 = GetGameTick()
    mark = stored()
end
local function line(tag, u)
    LOG(fmt('PROBE t=%d %s work %.4f spent %.2f', now(), tag, u:GetWorkProgress(), mark - stored()))
end
local function hook(u, tag, names)
    for _, name in names do
        local n, orig = name, u[name]
        u[n] = function(self, a, b)
            LOG(fmt('PROBE %s %s at %d spent %.2f', tag, n, now(), mark - stored()))
            if orig then return orig(self, a, b) end
        end
    end
end
local function engineer(tag, x, z, rate)
    local e = make('uel0105', A1, x, z)
    e:SetBuildRate(rate)
    hook(e, tag, { 'OnStartCapture', 'OnStopCapture', 'OnFailedCapture' })
    return e
end
-- A captured generator would give income to the cases after it.
local function clear()
    for _, u in brain:GetListOfUnits(categories.ALLUNITS, false) or {} do
        if not u:BeenDestroyed() and u:GetPosition()[3] > 200 then u:Destroy() end
    end
    WaitTicks(3)
end
local function costs(tag, e, target)
    local time, energy, mass = e:GetCaptureCosts(target)
    LOG(fmt('PROBE %s costs time %.4f energy %.2f mass %.2f', tag, time, energy, mass))
end

ForkThread(function()
    WaitTicks(5)

    local function single(tag, k, bp, rate, each)
        begin()
        local x = X + 20 * k
        local prey = make(bp, CIV, x, Z)
        local e = engineer(tag, x, Z + 4, rate)
        WaitTicks(3)
        costs(tag, e, prey)
        t0 = GetGameTick()
        mark = stored()
        if each then each(0, e) end
        IssueCapture({ e }, prey)
        line(tag, e)
        for i = 1, 300 do
            WaitTicks(1)
            line(tag, e)
            if each then each(i, e) end
            if prey:BeenDestroyed() then break end
        end
        WaitTicks(3)
        LOG(fmt('PROBE %s end at %d spent %.2f', tag, now(), mark - stored()))
        clear()
    end

    local function pair(tag, k, rate)
        begin()
        local x = X + 20 * k
        local prey = make('ueb1101', CIV, x, Z)
        local a = engineer(tag .. '.a', x - 2, Z + 4, rate)
        local b = engineer(tag .. '.b', x + 2, Z + 4, rate)
        WaitTicks(3)
        t0 = GetGameTick()
        mark = stored()
        IssueCapture({ a, b }, prey)
        for i = 1, 300 do
            WaitTicks(1)
            line(tag .. '.a', a)
            line(tag .. '.b', b)
            if prey:BeenDestroyed() then break end
        end
        WaitTicks(3)
        LOG(fmt('PROBE %s end at %d spent %.2f', tag, now(), mark - stored()))
        clear()
    end

    single('one', 0, 'ueb1101', 20)
    single('wall', 1, 'ueb5101', 20)
    single('mex', 2, 'ueb1103', 20)
    single('slow', 3, 'ueb1101', 7)
    pair('two', 4, 20)
    -- The UEF engineer's own build rate, as tests/scenarios/capture_shared.lua.
    single('one5', 0, 'ueb1101', 5)
    pair('two5', 4, 5)

    single('paused', 5, 'ueb1101', 20, function(i, e)
        if i == 10 then e:SetPaused(true) end
        if i == 16 then e:SetPaused(false) end
        if i == 9 or i == 11 or i == 17 then LOG(fmt('PROBE paused is %s at %d', tostring(e:IsPaused()), now())) end
    end)
    -- Paused before the order, to the end.
    single('prepaused', 8, 'ueb1101', 20, function(i, e)
        if i == 0 then e:SetPaused(true) end
        if i == 1 then LOG(fmt('PROBE prepaused is %s at %d', tostring(e:IsPaused()), now())) end
    end)

    -- A tick of this capture costs about 24.2: 10 is short of it, the next 20
    -- completes one step, then plenty.
    single('stall', 6, 'ueb1101', 20, function(i, e)
        if i == 0 then
            brain:TakeResource('ENERGY', stored())
            mark = stored()
        end
        if i == 8 then brain:GiveResource('ENERGY', 10) mark = mark + 10 LOG(fmt('PROBE stall gave 10 at %d', now())) end
        if i == 14 then brain:GiveResource('ENERGY', 20) mark = mark + 20 LOG(fmt('PROBE stall gave 20 at %d', now())) end
        if i == 20 then brain:GiveResource('ENERGY', 2000) mark = mark + 2000 LOG(fmt('PROBE stall gave 2000 at %d', now())) end
    end)

    -- Edges a fix can get wrong: a capture that costs nothing, and one a
    -- single tick long.
    local function override(tag, time, energy)
        return function(i, e)
            if i == 0 then
                e.GetCaptureCosts = function() return time, energy, 0 end
                LOG(fmt('PROBE %s costs overridden time %.4f energy %.2f', tag, time, energy))
            end
        end
    end
    single('free', 9, 'ueb1101', 20, override('free', 1.5, 0))
    single('tick1', 10, 'ueb1101', 20, override('tick1', 0.05, 100))

    -- event
    begin()
    local e = engineer('event', X + 140, Z + 4, 20)
    WaitTicks(3)
    t0 = GetGameTick()
    mark = stored()
    local progress, finished = 0, false
    local event = CreateEconomyEvent(e, 750, 0, 3.1, function(_, p) progress = p end)
    ForkThread(function()
        WaitFor(event)
        finished = true
        LOG(fmt('PROBE event done at %d spent %.2f', now(), mark - stored()))
    end)
    for i = 0, 60 do
        LOG(fmt('PROBE t=%d event progress %.4f spent %.2f', now(), progress, mark - stored()))
        if finished then break end
        WaitTicks(1)
    end
    RemoveEconomyEvent(e, event)

    LOG('PROBE done')
end)
