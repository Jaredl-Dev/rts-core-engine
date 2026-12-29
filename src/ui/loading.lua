-- The loading screen, shown while a match loads: the user layer's SetupUI
-- (skin, layout, cursor), then the loading dialog of the world UI provider
-- from FAF's gamemain.lua (its LoadDialog: the faction's loading movie).
import('/lua/ui/uimain.lua').SetupUI()
import('/lua/ui/game/gamemain.lua').CreateWldUIProvider()
__engine_wld_provider():StartLoadingDialog()
