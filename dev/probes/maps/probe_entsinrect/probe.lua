-- Differential probe: GetEntitiesInRect. Which kinds it returns (units,
-- props, projectiles), in what order, the empty and Rect() forms, a rect in
-- the neighbouring cell, and a unit killed (dying, then gone).
--   real game: powershell -ExecutionPolicy Bypass -File dev\probes\run_faf.ps1 probe_entsinrect
--   ours:      cargo run --release -- --headless --ticks 120 --script dev/probes/maps/probe_entsinrect/probe.lua
local armies = ListArmies()
local w, h = GetMapSize()
-- A cell corner (cells are 4 x 4, aligned to multiples of 4).
local cx, cz = math.floor(w / 2 / 4) * 4, math.floor(h / 2 / 4) * 4

local function kind(e)
    if IsUnit(e) then return 'unit' elseif IsProp(e) then return 'prop' elseif IsProjectile(e) then return 'proj' end
    return 'other'
end
local function bpid(e)
    local bp = e:GetBlueprint()
    return bp and (bp.BlueprintId or '?') or '-'
end
local function show(label, list)
    if list == nil then
        LOG('PROBE ', label, ' nil')
        return
    end
    local parts = {}
    for i, e in list do
        table.insert(parts, kind(e) .. ':' .. bpid(e))
    end
    LOG('PROBE ', label, ' n=', table.getn(list), ' ', table.concat(parts, ' '))
end

ForkThread(function()
    WaitTicks(5)
    local y = GetTerrainHeight(cx + 1, cz + 1)
    local u = CreateUnitHPR('uel0201', armies[1], cx + 0.5, y, cz + 0.5, 0, 0, 0)
    local rock = CreateProp({cx + 2.5, y, cz + 1.5}, '/env/evergreen/props/rocks/fieldstone01_prop.bp')
    local shot = u:CreateProjectile('/projectiles/TDFGauss01/TDFGauss01_proj.bp', 0, 2, 0, 0, 1, 0)
    local far = CreateUnitHPR('uel0201', armies[1], cx + 40.5, GetTerrainHeight(cx + 40, cz + 40), cz + 40.5, 0, 0, 0)
    local victim = CreateUnitHPR('uel0201', armies[2], cx + 2.5, y, cz + 3, 0, 0, 0)
    LOG('PROBE made ', kind(u), ' ', kind(rock), ' ', kind(shot), ' ', kind(far), ' ', kind(victim))

    show('cell', GetEntitiesInRect(cx, cz, cx + 3, cz + 3))
    show('cell_rect', GetEntitiesInRect(Rect(cx, cz, cx + 3, cz + 3)))
    show('point', GetEntitiesInRect(cx + 1, cz + 1, cx + 1, cz + 1))
    show('next_cell', GetEntitiesInRect(cx + 4.5, cz, cx + 5, cz + 3))
    show('prev_cell', GetEntitiesInRect(cx - 3, cz, cx - 0.5, cz + 3))
    show('empty', GetEntitiesInRect(cx + 200, cz + 200, cx + 201, cz + 201))
    show('units_cell', GetUnitsInRect(cx, cz, cx + 3, cz + 3))

    -- Order: three tanks and three rocks made in turn, one cell (z + 8).
    local oz = cz + 9
    local order = {}
    for i = 1, 3 do
        local t = CreateUnitHPR('uel0201', armies[1], cx + i, GetTerrainHeight(cx + i, oz), oz, 0, 0, 0)
        t.ProbeName = 'T' .. i
        table.insert(order, t)
        local r = CreateProp({cx + i, y, oz + 1}, '/env/evergreen/props/rocks/fieldstone01_prop.bp')
        r.ProbeName = 'R' .. i
        table.insert(order, r)
    end
    local names = {}
    for _, e in GetEntitiesInRect(cx + 0.5, oz - 0.5, cx + 3.5, oz + 1.5) or {} do
        table.insert(names, e.ProbeName or (kind(e) .. ':' .. bpid(e)))
    end
    LOG('PROBE order ', table.concat(names, ' '))

    -- Edges: a 3-wide rock (half 1.5) at x offsets so its right edge is
    -- just short of, on, or past the cell line at cx + 20 (rows 8 apart),
    -- then left edges at cx + 32 (x offsets past the line).
    local function edge(label, rx, rz, qx0, qx1)
        local r = CreateProp({rx, y, rz}, '/env/evergreen/props/rocks/fieldstone01_prop.bp')
        local l = GetEntitiesInRect(qx0, rz - 0.1, qx1, rz + 0.1)
        local found = false
        for _, e in l or {} do if e == r then found = true end end
        LOG('PROBE edge ', label, ' ', tostring(found))
    end
    edge('right_short', cx + 18.4, cz + 17, cx + 20.2, cx + 20.3)
    edge('right_on', cx + 18.5, cz + 25, cx + 20.2, cx + 20.3)
    edge('right_past', cx + 18.6, cz + 33, cx + 20.2, cx + 20.3)
    edge('left_short', cx + 33.6, cz + 17, cx + 31.7, cx + 31.8)
    edge('left_on', cx + 33.5, cz + 25, cx + 31.7, cx + 31.8)
    edge('left_past', cx + 33.4, cz + 33, cx + 31.7, cx + 31.8)
    -- A tank with an edge on a line: uel0201's box half x as the blueprint has it.
    local bp = __blueprints['uel0201']
    local hx = (bp.SizeX or 1) / 2
    local tank = CreateUnitHPR('uel0201', armies[1], cx + 44 - hx, GetTerrainHeight(cx + 43, cz + 17), cz + 17, 0, 0, 0)
    local l = GetEntitiesInRect(cx + 44.2, cz + 16.9, cx + 44.3, cz + 17.1)
    local found = false
    for _, e in l or {} do if e == tank then found = true end end
    LOG('PROBE edge unit_right_on ', tostring(found), ' hx=', string.format('%.3f', hx))

    -- The other kinds: a shield bubble and a script entity (each logged
    -- before it's made: round two's game ended here).
    LOG('PROBE step shield')
    local gen = CreateUnitHPR('ueb4202', armies[1], cx + 60.5, GetTerrainHeight(cx + 60, cz + 60), cz + 60.5, 0, 0, 0)
    WaitTicks(20)
    show('shield_centre', GetEntitiesInRect(cx + 60, cz + 60, cx + 61, cz + 61))
    show('shield_edge', GetEntitiesInRect(cx + 60 + 9, cz + 60, cx + 60 + 10, cz + 61))
    LOG('PROBE step entity')
    local ent = import('/lua/sim/Entity.lua').Entity({ Owner = u })
    Warp(ent, Vector(cx + 80.5, GetTerrainHeight(cx + 80, cz + 80), cz + 80.5))
    WaitTicks(2)
    show('script_entity', GetEntitiesInRect(cx + 80, cz + 80, cx + 81, cz + 81))

    victim:Kill()
    show('killed_t0', GetEntitiesInRect(cx, cz, cx + 3, cz + 3))
    for _, dt in {1, 10, 40, 100} do
        local start = GetGameTick()
        WaitTicks(dt)
        show('killed_t' .. dt, GetEntitiesInRect(cx, cz, cx + 3, cz + 3))
    end
    LOG('PROBE done')
end)
