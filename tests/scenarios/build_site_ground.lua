-- Scenario test (tests/scenarios.rs): whether the ground takes a structure,
-- spot by spot as the real game answers CanBuildStructureAt on Seton's
-- Clutch (dev/probes probe_rf_place, probe_rf_place2). The rule, fitted with
-- no mismatch to ~8,500 real cells: footprint cell c = round_half_even(pos -
-- size / 2); skirt samples floor(c + SkirtOffset) .. floor(c + SkirtOffset +
-- SkirtSize), with FlattenSkirt the ring just outside; land needs every
-- sample above water and, r = ceil(lo), max(hi - r, r - lo) <=
-- MaxGroundVariation; water needs every sample MinWaterDepth under it.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
-- { blueprint, x, z, the real game's answer }
local spots = {
    -- Mass storage beside the deposit at 565.5, 16.5 (its skirt held off
    -- the deposit from the snapped position) and on rough ground.
    { 'ueb1106', 566.5, 14.5, true },
    { 'ueb1106', 567.0, 17.0, true },
    { 'ueb1106', 564.0, 15.0, true },
    { 'ueb1106', 564.0, 22.5, true },
    { 'ueb1106', 562.5, 16.0, false },
    { 'ueb1106', 866.0, 36.0, true },
    { 'ueb1106', 862.5, 34.0, true },
    { 'ueb1106', 853.5, 25.0, false },
    { 'ueb1106', 867.5, 29.5, false },
    -- T3 power generator (FlattenSkirt, MaxGroundVariation 1.1).
    { 'ueb1301', 707.5, 207.0, true },
    { 'ueb1301', 711.5, 207.5, true },
    { 'ueb1301', 869.5, 181.5, true },
    { 'ueb1301', 867.0, 190.5, true },
    { 'ueb1301', 872.5, 192.5, false },
    -- Naval factory along the shore: every skirt sample 1.5 under water.
    { 'ueb0103', 613.0, 195.0, true },
    { 'ueb0103', 622.0, 224.0, false },
    { 'ueb0103', 619.0, 198.0, false },
    { 'ueb0103', 633.0, 216.0, false },
    -- Land factory along the same shore: no ring sample under water.
    { 'ueb0101', 640.5, 225.5, true },
    { 'ueb0101', 640.5, 224.5, true },
    { 'ueb0101', 636.5, 218.5, true },
    { 'ueb0101', 632.5, 203.5, false },
    { 'ueb0101', 634.5, 218.5, false },
    { 'ueb0101', 610.5, 221.5, false },
}
ForkThread(function()
    WaitTicks(2)
    local brain = ArmyBrains[1]
    for _, s in spots do
        local ok = brain:CanBuildStructureAt(s[1], { s[2], GetSurfaceHeight(s[2], s[3]), s[3] })
        check(ok == s[4], string.format('%s at %.1f %.1f: %s, the real game says %s', s[1], s[2], s[3], tostring(ok), tostring(s[4])))
    end
    ScenarioResult.done = true
end)
