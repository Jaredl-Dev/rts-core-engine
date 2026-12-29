-- The front end (the main menu), started the way moho does when no game is
-- running: the player's key map (the executable loads keymapper.lua's
-- GetKeyMappings itself; FAF's StartFrontEndUI then takes the debug keys out
-- again), the user layer's SetupUI (skin, layout, cursor), then FAF's
-- StartFrontEndUI (menus/main.lua, unchanged). Esc reaches FAF's escape
-- handlers through the key map's `escape` action.
-- Argument: whether the startup movies come first (splash.lua, which goes on
-- to the menu itself; `UserVm::start_splash_screens`).
local splash = ...
IN_AddKeyMapTable(import('/lua/keymap/keymapper.lua').GetKeyMappings())
local uimain = import('/lua/ui/uimain.lua')
uimain.SetupUI()

-- Launched by the FAF client (`/gpgnet`): no main menu. The client's
-- commands (GPGNet, `net::gpgnet`) make the lobby and connect it, each
-- passed to FAF's lobby module as moho passes it: `CreateLobby [mode, port,
-- login, id]` (mode 1, the matchmaker's, is autolobby.lua), then
-- `GameState Lobby` back; `HostGame [map]`, `JoinGame [address, name, id]`,
-- `ConnectToPeer [address, name, id]`, `DisconnectFromPeer [id]`. Leaving
-- the lobby quits the game, as FAF's lobby expects under the client.
local function gpgnetLobby()
    local lobby, playerName
    local handlers = {
        CreateLobby = function(mode, port, login, id)
            playerName = login
            local file = mode == 1 and '/lua/ui/lobby/autolobby.lua' or '/lua/ui/lobby/lobby.lua'
            lobby = import(file)
            lobby.CreateLobby('UDP', port, login, id, nil, GetFrame(0), function() ExitApplication() end)
            GpgNetSend('GameState', 'Lobby')
        end,
        -- The server sends the map's folder; FAF's lobby takes its
        -- scenario file (and drops a `.vNNNN` from the name itself).
        HostGame = function(map)
            local file = map
            if type(map) == 'string' and not string.find(map, '/', 1, true) then
                file = '/maps/' .. map .. '/' .. map .. '_scenario.lua'
            end
            -- (moho's game name here is a guess: the player's name.)
            lobby.HostGame(playerName or 'FAF', file, false)
        end,
        JoinGame = function(address, name, id) lobby.JoinGame(address, false, name, id) end,
        ConnectToPeer = function(address, name, id) lobby.ConnectToPeer(address, name, id) end,
        DisconnectFromPeer = function(id) lobby.DisconnectFromPeer(id) end,
    }
    while true do
        for _, m in __gpgnet_poll() do
            local handler = handlers[m.command]
            if not handler then
                WARN('gpgnet: ' .. tostring(m.command) .. ' is not handled')
            elseif m.command ~= 'CreateLobby' and not lobby then
                WARN('gpgnet: ' .. m.command .. ' before CreateLobby')
            else
                LOG('gpgnet: ' .. m.command)
                local ok, err = pcall(handler, unpack(m.args))
                if not ok then WARN('gpgnet: ' .. m.command .. ' failed: ' .. tostring(err)) end
            end
        end
        WaitSeconds(0)
    end
end

if GpgNetActive() then
    ForkThread(gpgnetLobby)
elseif splash then
    uimain.StartSplashScreen()
else
    uimain.StartFrontEndUI()
end
