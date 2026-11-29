-- Interface half of probe_ui_blend: how the interface is blended over what's
-- under it. A flat grey backdrop covers the world (so both games have the
-- same pixels under the panels), translucent swatches sit over black, grey
-- and white rows, and each stock skin is shown in turn with the commander
-- selected: `PROBE shot <skin>` at ticks 140, 200, 260, 320 (ours: one run
-- per shot, `--screenshot-tick`, with `--ui-scale 1` at the real game's size).
local function waitTick(t)
    while GameTick() < t do WaitSeconds(0.1) end
end
ForkThread(function()
    GetCamera('WorldCamera'):SnapTo(Vector(405, 18.5, 610), { math.pi, 1.3, 0 }, 60)
    waitTick(60)
    local UIUtil = import('/lua/ui/uiutil.lua')
    local Bitmap = import('/lua/maui/bitmap.lua').Bitmap
    local frame = GetFrame(0)
    LOG(string.format('PROBE blend screen %d %d', frame.Width(), frame.Height()))
    local function solid(color, l, t, w, h, depth)
        local b = Bitmap(frame)
        b:SetSolidColor(color)
        b.Left:Set(l) b.Top:Set(t) b.Width:Set(w) b.Height:Set(h)
        b.Depth:Set(depth)
        b:DisableHitTest()
        return b
    end
    -- Over the world view (depth 1), under the panels (3 and up).
    solid('ff808080', 0, 0, frame.Width(), frame.Height(), 2)
    -- Swatches: three opaque rows, eight translucent columns across them.
    local X, Y = 800, 400
    for r, bg in { 'ff000000', 'ff808080', 'ffffffff' } do
        solid(bg, X, Y + (r - 1) * 60, 480, 60, 900)
    end
    for c, color in { '40000000', '80000000', 'c0000000', '40ffffff', '80ffffff', 'c0ffffff', '80ff0000', '8000ff00' } do
        solid(color, X + 10 + (c - 1) * 58, Y + 10, 40, 160, 901)
    end
    -- Controls at fractional positions: white squares on a black strip, 20
    -- wide, at x + 0, .25, .5, .75 (and the same down), and a textured one.
    solid('ff000000', X, Y + 300, 480, 100, 900)
    for i, f in { 0, 0.25, 0.5, 0.75 } do
        solid('ffffffff', X + 20 + (i - 1) * 60 + f, Y + 320 + f, 20, 20, 901)
    end
    local icon = Bitmap(frame)
    icon:SetTexture('/textures/ui/common/game/orders/move_btn_up.dds')
    icon.Left:Set(X + 300.5) icon.Top:Set(Y + 320.5)
    icon.Depth:Set(901)
    local icon2 = Bitmap(frame)
    icon2:SetTexture('/textures/ui/common/game/orders/move_btn_up.dds')
    icon2.Left:Set(X + 380) icon2.Top:Set(Y + 320)
    icon2.Depth:Set(901)
    LOG(string.format('PROBE blend icon %s %s', tostring(icon.Width()), tostring(icon.Height())))
    -- A textured control faded with SetAlpha, over the grey.
    local faded = Bitmap(frame)
    faded:SetTexture('/textures/ui/common/game/unit-build-over-panel/bg-over-back_bmp.dds')
    faded.Left:Set(X) faded.Top:Set(Y + 200)
    faded.Depth:Set(900)
    faded:SetAlpha(0.5)
    faded:DisableHitTest()
    LOG(string.format('PROBE blend faded %d %d', faded.Width(), faded.Height()))
    for i, skin in { 'uef', 'cybran', 'aeon', 'seraphim' } do
        UIUtil.SetCurrentSkin(skin)
        WaitSeconds(0.5)
        UISelectionByCategory('COMMAND', false, false, false, false)
        waitTick(140 + (i - 1) * 60)
        LOG('PROBE shot ' .. skin)
        waitTick(170 + (i - 1) * 60)
    end
    LOG('PROBE done')
end)
