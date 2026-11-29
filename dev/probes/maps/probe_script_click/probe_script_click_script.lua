-- Map script for the interface (controls) probe in the real game: sandbox victory
-- (set before the session picks its victory condition) so the probe can clear
-- the armies' start units, then the shared probe body (also run by our
-- engine via --script).
local ScenarioUtils = import('/lua/sim/ScenarioUtilities.lua')

function OnPopulate()
    ScenarioInfo.Options.Victory = 'sandbox'
    ScenarioUtils.InitializeArmies()
end

function OnStart(self)
    import('/maps/probe_script_click/probe.lua')
end
