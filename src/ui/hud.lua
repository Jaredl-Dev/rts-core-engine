-- The in-game interface, set up the way moho does at game start: the user
-- layer's SetupUI (skin, layout, cursor), then the world UI provider from
-- FAF's gamemain.lua creates the game interface (gamemain.CreateUI: FAF's
-- panels, unchanged) and the loading dialog ends (its initial animations
-- show the interface).
-- Argument: whether the sim has set `Sync.CampaignMode` (`UserVm::start_hud_with`).
local campaignMode = ...
import('/lua/ui/uimain.lua').SetupUI()
-- The player's key bindings, as FAF's and LOUD's lobbies bind them when they
-- launch a game: with the debug keys (Alt-F2's spawn menu, ...) when cheats are
-- on. Moho keeps bindings across the switch to the game's Lua state
-- (`CUIKeyHandler::BindKey`); the front end's VM is dropped here, so the game
-- binds them again.
local options = SessionGetScenarioInfo().Options or {}
local cheats = options.CheatsEnabled == 'true' or options.CheatsEnabled == true
IN_AddKeyMapTable(import('/lua/keymap/keymapper.lua').GetKeyMappings(cheats))
if campaignMode then
    -- As FAF's OnSync does with the flag (`/lua/UserSync.lua`).
    import('/lua/ui/campaign/campaignmanager.lua').campaignMode = true
end
local gamemain = import('/lua/ui/game/gamemain.lua')
gamemain.CreateWldUIProvider()
local provider = __engine_wld_provider()
provider:CreateGameInterface(false)
provider:StopLoadingDialog()
