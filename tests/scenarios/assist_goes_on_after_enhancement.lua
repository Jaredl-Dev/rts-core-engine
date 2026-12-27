-- Scenario test (tests/scenarios.rs): engineers told to assist (guard) a
-- commander part way through an upgrade go on assisting it once the upgrade
-- is done and it stands idle, as those told before it began do (real game,
-- dev/probes `probe_acuassist`), and then help it build. (Ours let go: FAF's
-- `EnhanceTask` sets the `Upgrading` state, and a guard begun on a unit
-- upgrading ends when that goes idle.)
rawset(_G, "ScenarioResult", { done = false, failures = {}, notes = {} })
local function check(ok, msg) if not ok then table.insert(ScenarioResult.failures, msg) end end
ForkThread(function()
    local ok, err = pcall(function()
        WaitTicks(2)
        local b = ArmyBrains[1]
        b:__engine_SetStorage('MASS', 50000) b:__engine_SetStorage('ENERGY', 500000)
        b:GiveResource('MASS', 50000) b:GiveResource('ENERGY', 500000)
        local function unit(bp, x, z) return CreateUnitHPR(bp, 'ARMY_1', x, GetTerrainHeight(x, z), z, 0, 0, 0) end
        local acu = unit('uel0001', 420, 600)
        local before, during = unit('uel0105', 425, 600), unit('uel0105', 425, 603)
        WaitTicks(5)
        IssueGuard({ before }, acu)
        WaitTicks(5)
        IssueScript({ acu }, { TaskName = 'EnhanceTask', Enhancement = 'AdvancedEngineering' })
        WaitTicks(5)
        IssueGuard({ during }, acu)
        for _ = 1, 2000 do
            if acu:HasEnhancement('AdvancedEngineering') then break end
            WaitTicks(1)
        end
        check(acu:HasEnhancement('AdvancedEngineering'), 'the upgrade is done')
        WaitTicks(20)
        local function guards(when)
            for name, e in { before = before, during = during } do
                check(table.getn(e:GetCommandQueue()) == 1 and e:GetGuardedUnit() == acu, 'the engineer told ' .. name .. ' the upgrade guards the commander ' .. when)
            end
        end
        guards('once it is idle')
        IssueBuildMobile({ acu }, { 420.5, GetTerrainHeight(420.5, 592.5), 592.5 }, 'ueb1101', {})
        WaitTicks(15)
        for name, e in { before = before, during = during } do
            check(e:IsUnitState('Building') or e:IsUnitState('Repairing'), 'the engineer told ' .. name .. ' helps it build')
        end
        guards('while it builds')
    end)
    if not ok then check(false, tostring(err)) end
    ScenarioResult.done = true
end)
