-- Scenario test (tests/scenarios.rs): ground marks without an army. Moho
-- takes a nil army in CreateSplat and a nil or missing one in CreateDecal
-- (no army), as -1 (FAF probe_noarmy); LOUD's scorch marks
-- (defaultexplosions.lua CreateScorchMarkSplat / CreateScorchMarkDecal)
-- pass none. The alliance queries still refuse army -1, as moho does.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
ForkThread(function()
    WaitTicks(1)
    local pos = { 400, GetTerrainHeight(400, 600), 600 }
    local tex = '/env/Common/splats/scorch_001_albedo.dds'
    check(pcall(CreateSplat, pos, 0, tex, 2, 2, 100, 10, nil), 'CreateSplat takes a nil army')
    check(pcall(CreateSplat, pos, 0, tex, 2, 2, 100, 10, -1), 'and -1')
    local ok, decal = pcall(CreateDecal, pos, 0, tex, '', 'Albedo', 2, 2, 100, 10, nil)
    check(ok and decal ~= nil, 'CreateDecal takes a nil army and returns a handle')
    check(pcall(CreateDecal, pos, 0, tex, '', 'Albedo', 2, 2, 100, 10), 'and a missing one')
    check(not pcall(IsEnemy, 1, -1), 'IsEnemy refuses army -1')
    ScenarioResult.done = true
end)
