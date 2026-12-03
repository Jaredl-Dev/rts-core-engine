-- Scenario test (tests/scenarios.rs): a unit with the Repair command and no
-- build rate still helps the builder it guards. The base game's Cybran
-- build bot is one (`BuildRate = 0`; FAF's has 0.0001): its engineer sends
-- it out with IssueGuard on itself, and its beams come on from its
-- OnStartBuild. A tank (no Repair command) guards without helping.
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
local function note(msg) table.insert(ScenarioResult.notes, msg) end
local function spawn(bp, x, z) return CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0) end
ForkThread(function()
    WaitTicks(2)
    local b = ArmyBrains[1]
    b:__engine_SetStorage("MASS", 50000) b:__engine_SetStorage("ENERGY", 500000)
    b:GiveResource("MASS", 50000) b:GiveResource("ENERGY", 500000)
    local builder = spawn('uel0105', 400, 600)
    local helper = spawn('uel0105', 400, 620)
    local tank = spawn('uel0201', 404, 620)
    helper:SetBuildRate(0)
    local started = 0
    local onStart = helper.OnStartBuild
    helper.OnStartBuild = function(self, unit, order)
        started = started + 1
        return onStart(self, unit, order)
    end
    WaitTicks(2)
    IssueBuildMobile({ builder }, { 400.5, GetTerrainHeight(400.5, 594.5), 594.5 }, 'ueb0101', {})
    WaitTicks(5)
    IssueGuard({ helper, tank }, builder)
    local helping, moved
    for _ = 1, 200 do
        WaitTicks(1)
        moved = moved or helper:IsUnitState('Moving')
        if helper:IsUnitState('Building') then helping = true break end
    end
    local site = builder:GetFocusUnit()
    check(site ~= nil, 'the builder is building')
    check(moved, 'the helper walked to the site (state Moving)')
    check(helping, 'the helper with no build rate works on the site (state Building)')
    check(started == 1, 'its OnStartBuild ran once: ' .. started)
    check(site and helper:GetFocusUnit() == site, 'its focus is the structure')
    check(not tank:IsUnitState('Building') and tank:GetFocusUnit() == nil, 'the tank guards without helping')
    local hp, sp = helper:GetPosition(), site and site:GetPosition()
    if sp then note(string.format('helper %.1f from the site', VDist2(hp[1], hp[3], sp[1], sp[3]))) end
    ScenarioResult.done = true
end)
