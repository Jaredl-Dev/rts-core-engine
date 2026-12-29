-- Interface half of the field write probe: the game's own scripts that write on
-- a boolean or a function. Run from the gamemain hook (dev/probes/ui_hooks).
--   ours, on the base game's Lua (FAF's doesn't write on a boolean here):
--     cargo run -- --game-type base --session --player 1 --ticks 100 --ui-lua="$(cat dev/probes/maps/probe_field_writes/ui_probe.lua)"

local function try(name, f)
    local ok, message = pcall(f)
    LOG('PROBE ui ' .. name .. (ok and ' ok' or (' error ' .. tostring(message))))
end

ForkThread(function()
    WaitSeconds(3)
    try('boolean write', function() local b = false b.probe_field = 7 end)
    try('function write', function() local f = function() end f.probe_field = 7 end)
    -- Base game and LOUD: `parent.Items = {}` with `parent` false.
    try('diplomacy import', function() import('/lua/ui/game/diplomacy.lua') end)
    -- An order with no command mode active: base game and LOUD write
    -- `modeData.isCancel` with `modeData` false.
    try('order with no command mode', function()
        import('/lua/ui/game/commandmode.lua').OnCommandIssued({
            Clear = true, CommandType = 'Move', Blueprint = '', Units = {},
            Target = { Type = 'Position', Position = { 100, 20, 100 } },
        })
    end)
    -- The military overlay's filter list: `bg.MouseClickFunc.OnDestroy`.
    try('overlay filter list', function()
        import('/lua/ui/game/multifunction.lua').OnDropoutChecked({}, true)
    end)
end)
