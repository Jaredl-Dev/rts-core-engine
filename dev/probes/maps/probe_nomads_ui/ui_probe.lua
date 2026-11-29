-- Interface half of probe_nomads_ui: the Nomads interface with a fully
-- upgraded commander selected. Logs the panels' rectangles, what
-- GetUnitCommandData lists (the commander's, and a tank's whose caps a script
-- changed), each orders button, the economy and build panel backgrounds, and
-- takes two screenshots. Needs the game started with the Nomads featured mod
-- mounted (its own init file).
-- Shared helpers (kept in each ui_probe.lua: ours takes the file as one --ui-lua string).
-- Values under these keys are logged by type only (player names, local paths).
local MASK = { name = true, nickname = true, Nickname = true, authorizedCommandSources = false }
local function fv(v, depth)
    local t = type(v)
    if t == 'number' then return string.format('%.2f', v) end
    if t == 'string' then return '"' .. v .. '"' end
    if t == 'boolean' or t == 'nil' then return tostring(v) end
    if t == 'table' then
        local okb, bp = pcall(function() return v.GetBlueprint and v:GetBlueprint().BlueprintId end)
        if okb and bp then
            local okn, nm = pcall(function() return v:GetCustomName(v) end)
            if bp == 'uel0001' then nm = 'p_acu' end
            return '<unit ' .. tostring(bp) .. ' ' .. tostring(okn and nm) .. '>'
        end
        if depth <= 0 then return '{..}' end
        local keys = {}
        for k in pairs(v) do table.insert(keys, k) end
        table.sort(keys, function(a, b)
            if type(a) == type(b) and (type(a) == 'number' or type(a) == 'string') then return a < b end
            return tostring(type(a)) .. tostring(a) < tostring(type(b)) .. tostring(b)
        end)
        local s = '{'
        local n = 0
        for _, k in ipairs(keys) do
            n = n + 1
            if n > 40 then s = s .. ' ...' break end
            s = s .. ' ' .. tostring(k) .. '=' .. (MASK[k] and ('<' .. type(v[k]) .. '>') or fv(v[k], depth - 1))
        end
        return s .. ' }'
    end
    return '<' .. t .. '>'
end
local function G(name) return rawget(_G, name) end
-- moho's Lua calls a C function's type 'cfunction'.
local function isfn(f) return type(f) == 'function' or type(f) == 'cfunction' end
local STAGE = 'init'
-- P(label, f, a, b, c, d): calls f(a, b, c, d) protected, logs up to 4 results.
local function P(label, f, a, b, c, d)
    if not isfn(f) then
        LOG('PROBE ' .. STAGE .. ' ' .. label .. ' MISSING ' .. type(f))
        return nil
    end
    -- moho's functions check how many arguments they get: no trailing nils.
    local r
    if d ~= nil then r = { pcall(f, a, b, c, d) }
    elseif c ~= nil then r = { pcall(f, a, b, c) }
    elseif b ~= nil then r = { pcall(f, a, b) }
    elseif a ~= nil then r = { pcall(f, a) }
    else r = { pcall(f) } end
    if not r[1] then
        LOG('PROBE ' .. STAGE .. ' ' .. label .. ' ERR ' .. string.sub(tostring(r[2]), 1, 120))
        return nil
    end
    local last = 1
    for i = 2, 6 do if r[i] ~= nil then last = i end end
    local s = ''
    for i = 2, last do s = s .. ' ' .. fv(r[i], 3) end
    if last == 1 then s = ' (nothing)' end
    LOG('PROBE ' .. STAGE .. ' ' .. label .. ' =' .. s)
    return r[2], r[3], r[4]
end
local function waitTick(t)
    while GameTick() < t do WaitSeconds(0.1) end
end
local function named()
    local out = {}
    UISelectionByCategory('ALLUNITS', false, false, false, false)
    WaitSeconds(0.3)
    local sel = GetSelectedUnits() or {}
    for _, u in pairs(sel) do
        local ok, n = pcall(function() return u:GetCustomName(u) end)
        if ok and n then out[n] = u end
        if u:GetUnitId() == 'uel0001' then out.p_acu = u end
    end
    return out, sel
end
local function look(zoom)
    GetCamera('WorldCamera'):SnapTo(Vector(405, 18.5, 610), { math.pi, 1.3, 0 }, zoom or 160)
end
local Group = import('/lua/maui/group.lua').Group
local Bitmap = import('/lua/maui/bitmap.lua').Bitmap
local Text = import('/lua/maui/text.lua').Text
local Edit = import('/lua/maui/edit.lua').Edit
local ItemList = import('/lua/maui/itemlist.lua').ItemList
local function M(label, obj, m, a, b, c)
    return P(label .. ':' .. m, obj[m], obj, a, b, c)
end
local function f2(n) return type(n) == 'number' and string.format('%.2f', n) or tostring(n) end
-- The Nomads interface with a fully upgraded commander selected: control
-- rectangles logged, and shots with the minimap as it is and hidden.
ForkThread(function()
    look(60)
    P('skin', function() import('/lua/ui/uiutil.lua').SetCurrentSkin('nomads') return 'set' end)
    waitTick(200)
    STAGE = 'nomads'
    local frame = GetFrame(0)
    P('screen', function() return frame.Width(), frame.Height() end)
    UISelectionByCategory('COMMAND', false, false, false, false)
    WaitSeconds(1)
    P('selected', function() local s = GetSelectedUnits() or {} return table.getn(s), s[1] and s[1]:GetBlueprint().BlueprintId end)
    local function rect(name, c)
        P(name, function() return c.Left(), c.Top(), c.Width(), c.Height(), c.Depth(), c:IsHidden() end)
    end
    local A = import('/lua/ui/ability_panel/abilities.lua')
    rect('ability bg', A.controls.bg)
    rect('ability panel', A.controls.bg.panel)
    rect('ability grid', A.controls.orderButtonGrid)
    rect('ability arrow', A.controls.collapseArrow)
    P('ability panel texture', function() return A.controls.bg.panel.BitmapWidth(), A.controls.bg.panel.BitmapHeight() end)
    local grid = A.controls.orderButtonGrid
    P('ability grid dims', function() return grid:GetDimensions() end)
    for c = 1, 5 do
        local item = grid:GetItem(c, 1)
        if item then rect('ability button ' .. c .. ' ' .. tostring(item._data and item._data.Name), item) end
    end
    rect('mfd', import('/lua/ui/game/multifunction.lua').controls.bg)
    rect('minimap', import('/lua/ui/game/minimap.lua').controls.displayGroup)
    rect('orders', import('/lua/ui/game/orders.lua').controls.bg)
    rect('construction', import('/lua/ui/game/construction.lua').controls.constructionGroup)
    rect('economy', import('/lua/ui/game/economy.lua').GUI.bg)
    rect('score', import('/lua/ui/game/score.lua').controls.bg)
    rect('avatars', import('/lua/ui/game/avatars.lua').controls.avatarGroup)

    -- Orders: what the engine reports, and each button of the grid.
    local sel = GetSelectedUnits() or {}
    P('command data', function()
        local o, t = GetUnitCommandData(sel)
        table.sort(o) table.sort(t)
        return table.concat(o, ','), table.concat(t, ',')
    end)
    P('missiles', function() return sel[1]:GetMissileInfo() end)
    P('auto mode', function() return GetIsAutoMode(sel), GetIsPaused(sel), GetFireState(sel) end)
    for bit = 0, 8 do P('script bit ' .. bit, function() return GetScriptBit(sel, bit) end) end
    local og = import('/lua/ui/game/orders.lua').controls.orderButtonGrid
    P('orders grid dims', function() return og:GetDimensions() end)
    for r = 1, 3 do
        for c = 1, 8 do
            local ok, item = pcall(og.GetItem, og, c, r)
            if ok and item then
                P('order ' .. r .. ',' .. c, function()
                    return tostring(item._order), tostring(item._data and item._data.helpText), tostring(item._curHelpText),
                        item:IsChecked(), item:IsDisabled(), item:IsHidden()
                end)
            end
        end
    end
    -- Economy warning backgrounds.
    local E = import('/lua/ui/game/economy.lua').GUI
    for _, k in { 'mass', 'energy' } do
        P('econ ' .. k, function() local w = E[k].warningBG return w.State, w:GetAlpha(), w.cycles, w.Left(), w.Top(), w.Width(), w.Height() end)
        P('econ text ' .. k, function() return E[k].curStorage:GetText(), E[k].maxStorage:GetText(), E[k].rate:GetText() end)
    end
    -- Build panel backgrounds.
    local C = import('/lua/ui/game/construction.lua').controls
    for _, k in { 'choices', 'secondaryChoices', 'choicesBGMin', 'choicesBGMid', 'choicesBGMax', 'secondaryChoicesBGMin', 'secondaryChoicesBGMid', 'secondaryChoicesBGMax', 'minBG', 'midBG1', 'midBG2', 'midBG3', 'maxBG', 'scrollMin', 'secondaryProgress' } do
        if C[k] then
            P('build ' .. k, function()
                local c = C[k]
                return c.Left(), c.Top(), c.Width(), c.Height(), c.Depth(), c:IsHidden(), c.GetAlpha and c:GetAlpha(), c.BitmapWidth and c.BitmapWidth(), c.BitmapHeight and c.BitmapHeight()
            end)
        else
            LOG('PROBE nomads build ' .. k .. ' absent')
        end
    end
    -- Score panel: the last lines' children.
    local Sc = import('/lua/ui/game/score.lua').controls
    P('score lines', function() return table.getn(Sc.armyLines) end)
    for i, line in Sc.armyLines do
        if i >= table.getn(Sc.armyLines) - 1 then
            local keys = {}
            for k, v in line do if type(v) == 'table' and v.Left and v.IsHidden then table.insert(keys, k) end end
            table.sort(keys)
            for _, k in keys do
                P('score line ' .. i .. ' ' .. k, function()
                    local c = line[k]
                    return c.Left(), c.Top(), c.Width(), c.Height(), c:IsHidden(), c.GetText and c:GetText(), c.BitmapWidth and c.BitmapWidth()
                end)
            end
        end
    end
    -- A character the game's fonts lack (the score panel's resource mode
    -- switch: a combining enclosing circle in Calibri, a Windows font).
    for _, f in { 'Calibri', 'Arial', 'Zeroes Three' } do
        for _, ch in { '\226\131\157', 'I', 'x\226\131\157', '\226\152\133' } do
            P('glyph ' .. f .. ' ' .. string.len(ch), function()
                local t = import('/lua/ui/uiutil.lua').CreateText(GetFrame(0), ch, 13, f)
                local w, h, a, d, adv = t.Width(), t.Height(), t.FontAscent(), t.FontDescent(), t.TextAdvance()
                t:Destroy()
                return w, h, a, d, adv
            end)
        end
    end
    LOG('PROBE shot selected')
    WaitSeconds(3)
    P('hide minimap', function() import('/lua/ui/game/minimap.lua').controls.displayGroup:Hide() end)
    WaitSeconds(1)
    LOG('PROBE shot nominimap')
    WaitSeconds(3)
    P('tank command data', function()
        UISelectionByCategory('ALLUNITS', false, false, false, false)
        local tank
        for _, x in GetSelectedUnits() or {} do if x:GetUnitId() == 'uel0201' then tank = x end end
        local o, t = GetUnitCommandData({ tank })
        table.sort(o) table.sort(t)
        return table.concat(o, ','), table.concat(t, ',')
    end)
    LOG('PROBE done')
end)
