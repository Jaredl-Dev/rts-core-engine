-- Interface half of probe_script_click: which caps GetUnitCommandData lists,
-- script order clicks FAF's verification passes, refuses, or passes for no
-- or fewer units, and clicks on controls under a hidden parent.
-- Shared helpers (kept in each ui_probe.lua: ours takes the file as one --ui-lua string).
-- Values under these keys are logged by type only (player names, local paths).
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
-- Clicks: the real game's runner moves the mouse and clicks on a
-- `PROBE click X Y` log line (screen pixels); ours takes `dev_click`.
ForkThread(function()
    look(60)
    waitTick(60)
    STAGE = 'click'
    local frame = GetFrame(0)
    local px = 2560 / frame.Width()
    P('screen', function() return frame.Width(), frame.Height(), px end)
    local ours = rawget(_G, '__engine_controls') ~= nil
    local function click(x, y)
        if ours then
            ConExecute('dev_mouse ' .. x .. ' ' .. y)
            WaitSeconds(0.3)
            ConExecute('dev_click ' .. x .. ' ' .. y)
        else
            LOG('PROBE click ' .. x .. ' ' .. y)
        end
        WaitSeconds(2)
    end
    local function units(id)
        UISelectionByCategory('ALLUNITS', false, false, false, false)
        WaitSeconds(0.3)
        local out = {}
        for _, u in GetSelectedUnits() or {} do if u:GetUnitId() == id then table.insert(out, u) end end
        table.sort(out, function(a, b) return tonumber(a:GetEntityId()) < tonumber(b:GetEntityId()) end)
        return out
    end

    -- Which caps GetUnitCommandData lists of a unit that has every one.
    local every = units('uel0202')
    P('all caps', function()
        local o, t = GetUnitCommandData(every)
        table.sort(o) table.sort(t)
        return table.concat(o, ','), table.concat(t, ',')
    end)

    -- Script order clicks, verified four ways.
    local CM = import('/lua/ui/game/commandmode.lua')
    local MODE = 'pass'
    local calls = 0
    -- (`UserVerifyScript` names a module whose VerifyScriptCommand decides:
    -- this one, put on the command mode's module.)
    CM.VerifyScriptCommand = function(data, result)
        calls = calls + 1
        local n = 0
        for _ in data.Units or {} do n = n + 1 end
        LOG('PROBE click verify mode ' .. MODE .. ' units ' .. n .. ' data ' .. fv({ CommandType = data.CommandType, Clear = data.Clear, Target = data.Target, LuaParams = data.LuaParams, Blueprint = data.Blueprint }, 3))
        if MODE == 'pass' then
            result.AuthorizedUnits = data.Units
            result.UserValidated = true
        elseif MODE == 'refuse' then
            result.AuthorizedUnits = data.Units
            result.UserValidated = false
        elseif MODE == 'no units' then
            result.UserValidated = true
        elseif MODE == 'one unit' then
            result.AuthorizedUnits = { data.Units[1] }
            result.UserValidated = true
        end
    end
    local tanks = units('uel0201')
    P('tanks', function() return table.getn(tanks) end)
    local function queues()
        local s = ''
        for i, u in tanks do
            local q = u:GetCommandQueue() or {}
            s = s .. ' tank' .. i .. '=' .. table.getn(q) .. (q[1] and (':' .. tostring(q[1].type)) or '')
        end
        return s
    end
    -- ('no units', validated with no AuthorizedUnits, ends the real game: left out.)
    for _, mode in { 'pass', 'refuse', 'one unit' } do
        MODE = mode
        SelectUnits(tanks)
        IssueUnitCommand(tanks, 'Stop')
        WaitSeconds(1.5)
        local before = calls
        CM.StartCommandMode('order', { name = 'RULEUCC_Script', AbilityName = 'AttackMove', TaskName = 'AttackMove', Cursor = 'ATTACK_MOVE', UserVerifyScript = '/lua/ui/game/commandmode.lua' })
        WaitSeconds(0.5)
        click(1500, 500)
        local m = CM.GetCommandMode()
        LOG('PROBE click result mode ' .. mode .. ' verify calls ' .. (calls - before) .. ' command mode after ' .. tostring(m[1]) .. ' ' .. tostring(m[2] and m[2].name) .. ' queues' .. queues())
        CM.EndCommandMode(true)
    end

    -- A control shown under a hidden parent: does it get the click?
    local Group = import('/lua/maui/group.lua').Group
    local Bitmap = import('/lua/maui/bitmap.lua').Bitmap
    local function square(parent, x, color)
        local b = Bitmap(parent)
        b:SetSolidColor(color)
        b.Left:Set(x) b.Top:Set(300) b.Width:Set(40) b.Height:Set(40)
        b.Depth:Set(500)
        b.HandleEvent = function(self, event)
            if event.Type == 'ButtonPress' then LOG('PROBE click square ' .. color .. ' pressed') end
            return true
        end
        return b
    end
    SelectUnits({})
    local shown = Group(frame)
    shown.Left:Set(0) shown.Top:Set(0) shown.Width:Set(10) shown.Height:Set(10)
    local hidden = Group(frame)
    hidden.Left:Set(0) hidden.Top:Set(0) hidden.Width:Set(10) hidden.Height:Set(10)
    hidden:Hide()
    local a = square(shown, 600, 'ffffffff')      -- under a shown parent
    local b = square(hidden, 700, 'ffff0000')     -- made under a hidden parent, shown itself
    b:Show()
    local c = square(hidden, 800, 'ff00ff00')     -- made under a hidden parent, left hidden
    P('squares hidden', function() return a:IsHidden(), b:IsHidden(), c:IsHidden() end)
    WaitSeconds(0.5)
    for _, x in { 620, 720, 820 } do
        LOG('PROBE click square at ' .. x)
        click(math.floor(x * px), math.floor(320 * px))
    end
    LOG('PROBE shot squares')
    WaitSeconds(2)
    -- (The silo half logs for about a minute.)
    waitTick(560)
    LOG('PROBE done')
end)
