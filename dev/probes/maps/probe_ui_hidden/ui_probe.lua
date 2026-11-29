-- Interface half of probe_ui_hidden: which controls the game draws under a
-- hidden parent (one shown itself, one made there, one moved there, and a
-- FAF grid's item after the grid's parent is shown again).
-- Screen sizes differ: positions are logged as fractions of the view.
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
-- Five squares in a row across the top of the view; `PROBE shot squares`
-- captures which of them the game draws.
ForkThread(function()
    look(160)
    waitTick(100)
    local frame = GetFrame(0)
    STAGE = 'hidden'
    local function square(parent, slot, color)
        local b = Bitmap(parent)
        b:SetSolidColor(color)
        b.Left:Set(frame.Left() + 100 + slot * 150) b.Top:Set(frame.Top() + 300) b.Width:Set(100) b.Height:Set(100)
        b.Depth:Set(5000)
        return b
    end
    local function group(parent)
        local g = Group(parent)
        g.Left:Set(frame.Left() + 100) g.Top:Set(frame.Top() + 300) g.Width:Set(800) g.Height:Set(100)
        return g
    end
    -- 0 white: not hidden, the reference.
    local ref = square(frame, 0, 'ffffffff')
    -- 1 red: hidden with its parent, then shown itself.
    local pa = group(frame)
    local a = square(pa, 1, 'ffff0000')
    pa:Hide()
    a:Show()
    P('1 red shown under a hidden parent', function() return pa:IsHidden(), a:IsHidden() end)
    -- 2 green: made under a parent that is already hidden.
    local pb = group(frame)
    pb:Hide()
    local b = square(pb, 2, 'ff00ff00')
    P('2 green made under a hidden parent', function() return pb:IsHidden(), b:IsHidden() end)
    -- 3 blue: made under the frame, then given a hidden parent.
    local pc = group(frame)
    pc:Hide()
    local c = square(frame, 3, 'ff0000ff')
    P('3 blue SetParent', c.SetParent, c, pc)
    P('3 blue moved under a hidden parent', function() return pc:IsHidden(), c:IsHidden(), c:GetParent() == pc end)
    -- 4 yellow: FAF's grid. The grid's OnHide shows its item and returns
    -- true when its parent is shown, so the grid itself stays hidden.
    local pd = group(frame)
    local grid = group(pd)
    local d = square(grid, 4, 'ffffff00')
    grid.OnHide = function(self, hidden)
        d:SetHidden(false)
        return not hidden
    end
    pd:Hide()
    P('4 yellow after the parent hides', function() return pd:IsHidden(), grid:IsHidden(), d:IsHidden() end)
    pd:Show()
    P('4 yellow after the parent shows', function() return pd:IsHidden(), grid:IsHidden(), d:IsHidden() end)
    P('reference', function() return ref:IsHidden() end)
    WaitSeconds(1)
    LOG('PROBE shot squares')
    WaitSeconds(3)
    LOG('PROBE done')
end)
