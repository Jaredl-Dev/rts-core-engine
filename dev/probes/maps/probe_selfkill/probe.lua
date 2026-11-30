-- Differential probe: what a thread killing itself does. Does the code after
-- KillThread(CurrentThread()) / thread:Destroy() / a ChangeState out of a
-- state's Main still run (up to the next yield), or does the thread stop at
-- the call? Weapon state machines change state from inside Main and carry on
-- in the code below it.
--   real game: powershell -ExecutionPolicy Bypass -File dev\probes\run_faf.ps1 probe_selfkill
--   ours:      cargo run --release -- --headless --no-ai --ticks 60 --script dev/probes/maps/probe_selfkill/probe.lua
local t0

local function at()
    return GetGameTick() - t0
end

ForkThread(function()
    WaitTicks(5)
    t0 = GetGameTick()

    -- 1. KillThread on the running thread.
    ForkThread(function()
        LOG('PROBE kill before')
        KillThread(CurrentThread())
        LOG('PROBE kill after call at ', at())
        WaitTicks(1)
        LOG('PROBE kill after yield at ', at())
    end)
    WaitTicks(3)

    -- 2. thread:Destroy() on the running thread.
    ForkThread(function()
        LOG('PROBE destroy before')
        CurrentThread():Destroy()
        LOG('PROBE destroy after call at ', at())
        WaitTicks(1)
        LOG('PROBE destroy after yield at ', at())
    end)
    WaitTicks(3)

    -- 3. Killed from a function the thread calls (the ChangeState shape).
    local function nested()
        KillThread(CurrentThread())
        LOG('PROBE nested after call, in callee')
    end
    ForkThread(function()
        LOG('PROBE nested before')
        nested()
        LOG('PROBE nested after call, in caller at ', at())
        WaitTicks(1)
        LOG('PROBE nested after yield at ', at())
    end)
    WaitTicks(3)

    -- 4. ChangeState out of a state's Main, with code below it.
    local Machine = Class {
        A = State {
            Main = function(self)
                LOG('PROBE state A main at ', at())
                ChangeState(self, self.B)
                LOG('PROBE state A after ChangeState at ', at())
                self.afterA = true
                ChangeState(self, self.C)
                LOG('PROBE state A after second ChangeState at ', at())
            end,
        },
        B = State {
            Main = function(self)
                LOG('PROBE state B main at ', at(), ' afterA ', tostring(self.afterA))
            end,
        },
        C = State {
            Main = function(self)
                LOG('PROBE state C main at ', at())
            end,
        },
    }
    local m = Machine()
    ChangeState(m, m.A)
    WaitTicks(3)

    -- 5. Killed inside a pcall.
    ForkThread(function()
        LOG('PROBE pcall before')
        local ok, err = pcall(function()
            KillThread(CurrentThread())
            LOG('PROBE pcall after call, inside')
        end)
        LOG('PROBE pcall returned ', tostring(ok), ' ', tostring(err), ' at ', at())
        WaitTicks(1)
        LOG('PROBE pcall after yield at ', at())
    end)
    WaitTicks(3)

    -- 6. A thread killed before its first run, and one killed while waiting.
    local fresh = ForkThread(function() LOG('PROBE fresh ran') end)
    KillThread(fresh)
    local waiting = ForkThread(function()
        LOG('PROBE waiting started')
        WaitTicks(2)
        LOG('PROBE waiting resumed')
    end)
    WaitTicks(1)
    KillThread(waiting)
    WaitTicks(3)

    -- 7. The killer forks a thread before killing itself; a thread forked
    -- after the kill.
    ForkThread(function()
        ForkThread(function() LOG('PROBE forked before kill ran at ', at()) end)
        KillThread(CurrentThread())
        ForkThread(function() LOG('PROBE forked after kill ran at ', at()) end)
        LOG('PROBE fork after kill returned')
    end)
    WaitTicks(3)
    LOG('PROBE done')
end)
