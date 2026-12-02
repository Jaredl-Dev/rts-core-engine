-- Screenshots (engine): Ctrl-F (`Dump_Frame`) saves the frame in the
-- background, and once the file is written the engine calls `Saved` (or
-- `Failed`). Each puts a local line in FAF's chat feed, as TheSuperHackers'
-- Generals shows a saved screenshot in its message area: the file's name,
-- fading with the chat's other lines and kept in its history. Nothing is
-- sent to the other players. Without FAF's chat (the base game, LOUD, an
-- older FAF) the line goes to the log only.

--- FAF's chat controller and model, if this interface has them.
local function Chat()
    local okController, controller = pcall(import, "/lua/ui/game/chat/ChatController.lua")
    local okModel, model = pcall(import, "/lua/ui/game/chat/ChatModel.lua")
    if okController and okModel and controller.AppendEntry and model.RecipientAll then
        return controller, model
    end
end

--- A screenshot was written as the file `name`: a white system line.
function Saved(name)
    local text = LOCF("<LOC engine_screenshot_saved>Screenshot saved: %s", name)
    local controller, model = Chat()
    if not controller then
        LOG(text)
        return
    end
    controller.AppendEntry {
        Name = "System:",
        Text = text,
        Color = "ffffffff",
        BodyColor = "ffffffff",
        ArmyID = 0,
        Recipient = model.RecipientAll,
    }
end

--- A screenshot wasn't written, for `reason`: FAF's red system line.
function Failed(reason)
    local text = LOCF("<LOC engine_screenshot_failed>Screenshot failed: %s", reason)
    local controller = Chat()
    if controller and controller.AppendLocalSystemMessage then
        controller.AppendLocalSystemMessage(text)
    else
        WARN(text)
    end
end
