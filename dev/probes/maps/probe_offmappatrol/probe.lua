-- Differential probe: an air scout patrolling between a point on the map and
-- one beyond its north edge (LOUD's perimeter patrols give such points), and
-- a move order off the map, and formation patrols past the edge (D: centre
-- off the map; E: centre on the map, slots past it). Reach the edge and carry
-- on, or stay?
--   real game: powershell -ExecutionPolicy Bypass -File dev\probes\run_faf.ps1 probe_offmappatrol
--   ours:      cargo run --release -- --headless --ticks 700 --script dev/probes/maps/probe_offmappatrol/probe.lua
local armies = ListArmies()
local w, h = GetMapSize()
local x = math.floor(w / 2)

ForkThread(function()
    WaitTicks(5)
    local function make(dx, z)
        return CreateUnitHPR('uea0101', armies[1], x + dx, GetTerrainHeight(x + dx, z) + 20, z, 0, 0, 0)
    end
    -- A: patrol between (x, 150) and (x, -100): 100 beyond the north edge.
    local a = make(0, 150)
    IssuePatrol({ a }, Vector(x, 0, -100))
    -- B: patrol between (x+60, 150) and (x+60, -100) with a third point back on the map.
    local b = make(60, 150)
    IssuePatrol({ b }, Vector(x + 60, 0, -100))
    IssuePatrol({ b }, Vector(x + 60, 0, 250))
    -- C: a plain move 100 beyond the edge, then a move back.
    local c = make(120, 150)
    IssueMove({ c }, Vector(x + 120, 0, -100))
    IssueMove({ c }, Vector(x + 120, 0, 250))
    -- D: three scouts, a formation patrol whose centre is 100 beyond the edge
    -- (LOUD's perimeter patrols are formation patrols), then back on the map.
    local d = { make(180, 150), make(183, 150), make(186, 150) }
    IssueFormPatrol(d, Vector(x + 183, 0, -100), 'GrowthFormation', 0)
    IssueFormPatrol(d, Vector(x + 183, 0, 250), 'GrowthFormation', 0)
    -- E: nine scouts, a formation patrol centred 2 inside the edge, so the
    -- formation's slots reach past it.
    local e = {}
    for i = 1, 9 do table.insert(e, make(260 + i * 3, 150)) end
    IssueFormPatrol(e, Vector(x + 272, 0, 2), 'GrowthFormation', 0)
    IssueFormPatrol(e, Vector(x + 272, 0, 250), 'GrowthFormation', 0)
    local start = GetGameTick()
    for i = 0, 60 do
        local parts = {}
        for _, u in { a, b, c, d[1], e[1], e[9] } do
            local p = u:GetPosition()
            table.insert(parts, string.format('%.0f,%.0f q%d', p[1] - x, p[3], table.getn(u:GetCommandQueue() or {})))
        end
        LOG('PROBE t=', GetGameTick() - start, ' A ', parts[1], ' B ', parts[2], ' C ', parts[3], ' D ', parts[4], ' E1 ', parts[5], ' E9 ', parts[6])
        WaitTicks(10)
    end
    LOG('PROBE done')
end)
