-- UserUnit: the user layer's view of a sim unit, rebuilt from snapshots
-- (moho's UserUnit, /engine/User/UserUnit.lua). The engine keeps one object
-- per unit id the interface has seen (__engine_unit_objects) and its latest
-- data (__engine_unit_data[id] = {bp, army, health, build, x, y, z} plus
-- the selected units' details: queue, econ, stats, ...).
local methods = moho.userunit_methods
local objects = {}
local data = {}
rawset(_G, '__engine_unit_objects', objects)
rawset(_G, '__engine_unit_data', data)

-- The beat the engine is on: a held unit's basics written in an earlier one
-- are written again from this beat's snapshot when first read (the engine
-- doesn't rewrite every held unit each beat).
local beat = 0
function __engine_units_beat(n) beat = n end

-- Unit `id`'s data, its basics this beat's.
local function fresh(id)
    local u = data[id]
    if u and u.stamp ~= beat then __engine_refresh_unit(id) end
    return u
end
local function d(self) return fresh(self._id) end

methods.GetEntityId = function(self) return tostring(self._id) end
methods.GetUnitId = function(self) local u = d(self) return u and u.bp end
methods.GetBlueprint = function(self) local u = d(self) return u and __blueprints[u.bp] end
methods.GetArmy = function(self) local u = d(self) return u and u.army or -1 end
-- The sim's current maximum (a buff or script may have changed it from
-- the blueprint's).
methods.GetMaxHealth = function(self)
    local u = d(self)
    if u and u.max_health then return u.max_health end
    local bp = self:GetBlueprint()
    return bp and bp.Defense and bp.Defense.MaxHealth or 1
end
methods.GetHealth = function(self) local u = d(self) return u and u.health * self:GetMaxHealth() or 0 end
methods.GetFractionComplete = function(self) local u = d(self) return u and u.build or 1 end
methods.GetPosition = function(self) local u = d(self) return u and Vector(u.x, u.y, u.z) or Vector(0, 0, 0) end
methods.GetInterpolatedPosition = methods.GetPosition
methods.IsDead = function(self) return d(self) == nil end
-- No orders, by the latest snapshot's (every unit's, as moho's UserUnit
-- replicates its queue whether selected or not; the details' `queue` is only
-- the selected units', and is kept after they are deselected).
methods.IsIdle = function(self)
    local u = d(self)
    if u == nil then return true end
    local busy = __engine_unit_busy(self._id)
    if busy then return false end
    -- The details' queue holds orders the sim hasn't shown yet (predicted at
    -- issue): current only while the unit is selected (or before any
    -- snapshot).
    if u.queue and u.queue[1] then
        if busy == nil then return false end
        for _, s in __engine_selection or {} do
            if s._id == self._id then return false end
        end
    end
    return true
end
methods.IsInCategory = function(self, category)
    local u = d(self)
    local cat = categories[category]
    return u ~= nil and cat ~= nil and EntityCategoryContains(cat, u.bp)
end
-- Blueprints in the FACTORY category, by id (looked up once each).
local factoryBlueprints = {}
local function isFactory(bp)
    local known = factoryBlueprints[bp]
    if known == nil then
        known = categories.FACTORY ~= nil and EntityCategoryContains(categories.FACTORY, bp) or false
        factoryBlueprints[bp] = known
    end
    return known
end
-- A FACTORY's is its factory command queue (its rally orders), not its
-- builds: moho's GetCommandQueue takes the unit's factory queue when it has
-- one (MohoEngine.dll 0x104865d0), as FAF's UserUnit.lua says and its
-- rallypoint.lua relies on.
methods.GetCommandQueue = function(self)
    local u = d(self)
    local out = {}
    local queue = u and (isFactory(u.bp) and u.factoryQueue or u.queue)
    for i, c in queue or {} do
        out[i] = { type = c.type, ID = c.ID, position = Vector(c.x, c.y, c.z), blueprintId = c.blueprintId }
    end
    return out
end
methods.GetWorkProgress = function(self) local u = d(self) return u and u.work or 0 end
-- The unit it works on: the one an engineer or factory builds, the
-- structure an upgrade becomes. Those are usually not units the interface
-- has data for yet (not selected, still being built), so it is looked up in
-- the latest frame like `GetUnitById`.
methods.GetFocus = function(self)
    local u = d(self)
    return u and u.focus and GetUnitById(u.focus) or nil
end
-- The unit its current Guard order guards (from its details).
methods.GetGuardedEntity = function(self) local g = (d(self) or {}).guarding return g and GetUnitById(g) end
-- The unit that made this one (from its details: selected units).
methods.GetCreator = function(self) local c = (d(self) or {}).creator return c and GetUnitById(c) end
methods.GetEconData = function(self)
    local u = d(self)
    return (u and u.econ) or { energyConsumed = 0, energyProduced = 0, energyRequested = 0, massConsumed = 0, massProduced = 0, massRequested = 0 }
end
methods.GetFuelRatio = function(self) local u = d(self) return u and u.fuel or -1 end
methods.GetShieldRatio = function(self) local u = d(self) return u and u.shield or 0 end
-- The sim's current rate (enhancements, buffs and veterancy change it).
methods.GetBuildRate = function(self)
    local u = d(self)
    if u and u.build_rate then return u.build_rate end
    local bp = self:GetBlueprint()
    return bp and bp.Economy and bp.Economy.BuildRate or 0
end
methods.GetStat = function(self, name, default)
    local u = d(self)
    local v = u and u.stats and u.stats[name]
    -- Moho's interface reads a missing stat as 0 whatever the default
    -- (`probe_ui_units` A: `GetStat('NOPE', 7)` is `{ Name = 'NOPE', Type =
    -- 'Integer', Value = 0 }`). Every measured stat was an `Integer`; a
    -- fractional one as `Float` is a guess.
    if v == nil then v = 0 end
    return { Name = name, Type = math.floor(v) == v and 'Integer' or 'Float', Value = v }
end
-- A name given here (FAF's rename dialog) wins over the sim's
-- (`SetCustomName`: AI and campaign commanders).
methods.GetCustomName = function(self)
    if self._customName then return self._customName end
    local names = rawget(_G, '__engine_custom_names')
    return names and names[self._id]
end
methods.SetCustomName = function(self, name) self._customName = name end
-- Selection sets (control groups) the unit belongs to: FAF's selection.lua
-- keeps the sets and tags units through these.
methods.GetSelectionSets = function(self)
    local out = {}
    for name in (self._sets or {}) do table.insert(out, name) end
    table.sort(out)
    return out
end
methods.HasSelectionSet = function(self, set) return self._sets ~= nil and self._sets[tostring(set)] == true end
-- Moho's (MohoEngine.dll, `UserUnit`); FAF's annotations leave it out.
methods.AddSelectionSet = function(self, set) self._sets = self._sets or {} self._sets[tostring(set)] = true end
methods.RemoveSelectionSet = function(self, set) if self._sets then self._sets[tostring(set)] = nil end end
-- Units of the given blueprints in a category expression (`UI_SelectByCategory`:
-- names intersected), as entity ids; `pairs` is { id, blueprintId, ... }.
function __engine_filter_category(list, expr)
    -- A full category expression (`ENGINEER - COMMAND`, FAF's
    -- `UISelectionByCategory`): parsed as moho does.
    if string.find(expr, '[%+%-%*%(%)]') then
        local cat = ParseEntityCategory(expr)
        local out = {}
        for i = 1, table.getn(list), 2 do
            if __blueprints[list[i + 1]] and EntityCategoryContains(cat, list[i + 1]) then table.insert(out, list[i]) end
        end
        return out
    end
    local names = {}
    for name in string.gfind(expr, '%S+') do table.insert(names, string.upper(name)) end
    local out = {}
    for i = 1, table.getn(list), 2 do
        local bp = __blueprints[list[i + 1]]
        local hash = bp and bp.CategoriesHash
        local ok = hash ~= nil
        for _, n in names do
            if ok and n ~= 'ALLUNITS' and not hash[n] then ok = false end
        end
        if ok then table.insert(out, list[i]) end
    end
    return out
end
methods.IsAutoMode = function(self) local u = d(self) return u and u.autoMode or false end
methods.IsAutoSurfaceMode = function(self) local u = d(self) return u and u.autoSurface or false end
methods.IsRepeatQueue = function(self) return self._repeat == true end
-- Unit settings sent to the sim like orders (`ui/orders.rs`); the
-- repeat flag is remembered here for `IsRepeatQueue`.
methods.ProcessInfo = function(self, command, value)
    local on = value == true or value == 'true'
    if command == 'SetRepeatQueue' then
        self._repeat = on
        __engine_unit_setting(self, 'repeat', on and 1 or 0)
    elseif command == 'SetPaused' then
        SetPaused({ self }, on)
    elseif command == 'SetFireState' then
        SetFireState({ self }, value)
    elseif command == 'PlayNoStagingPlatformsVO' or command == 'PlayBusyStagingPlatformsVO' then
        __engine_unit_setting(self, 'vo', command == 'PlayBusyStagingPlatformsVO' and 1 or 0)
    end
end
methods.IsStunned = function(self) local u = d(self) return u and u.stunned or false end
-- Silo missiles (`MissileInfo`): from the unit's details (selected units),
-- zeros otherwise.
methods.GetMissileInfo = function(self)
    local m = (d(self) or {}).missiles or {}
    return {
        nukeSiloBuildCount = m[1] or 0, nukeSiloMaxStorageCount = m[2] or 0, nukeSiloStorageCount = m[3] or 0,
        tacticalSiloBuildCount = m[4] or 0, tacticalSiloMaxStorageCount = m[5] or 0, tacticalSiloStorageCount = m[6] or 0,
    }
end
methods.IsOverchargePaused = function(self) local u = d(self) return u and u.overchargePaused or false end
methods.HasUnloadCommandQueuedUp = function(self)
    for _, c in (d(self) or {}).queue or {} do
        if c.type == 'TransportUnloadUnits' or c.type == 'TransportUnloadSpecificUnits' then return true end
    end
    return false
end
methods.GetFootPrintSize = function(self)
    local bp = self:GetBlueprint()
    local f = bp and bp.Footprint
    return f and math.max(f.SizeX or 1, f.SizeZ or 1) or 1
end

local meta = { __index = methods }

--- The UserUnit for entity id `id` (a string or number), if the interface
--- knows that unit.
function GetUnitById(id)
    local n = tonumber(id)
    -- Units the interface has no data for yet come from the latest frame.
    if n and (data[n] or __engine_find_unit(n)) then return __engine_unit(n) end
    return nil
end

--- The focus army's avatar units (its ACUs), or nil when it has none (FAF
--- reads `avatars and avatars[1]`).
function GetArmyAvatars()
    local ids = __engine_avatars()
    if table.getn(ids) == 0 then return nil end
    local units = {}
    for _, id in ids do
        local unit = GetUnitById(id)
        if unit then table.insert(units, unit) end
    end
    if table.getn(units) == 0 then return nil end
    return units
end

--- The units of `units` still alive.
function ValidateUnitsList(units)
    local out = {}
    for _, u in units or {} do
        if not u:IsDead() then table.insert(out, u) end
    end
    return out
end

--- The UserUnit for entity `id` (made on first use).
function __engine_unit(id)
    local o = objects[id]
    if not o then
        o = setmetatable({ _id = id }, meta)
        objects[id] = o
    end
    return o
end

--- The build queue the construction panel shows: a factory's builds and
--- upgrades, an engineer's structures, stacked by blueprint ({id, count},
--- front first; the sim groups them the same way, `command::build_groups`).
-- The factory whose queue the construction panel shows, and that queue's
-- last shape: when the engine's data changes it, FAF hears OnQueueChanged.
local queueFactory, queueShape
local function factoryQueue(id)
    local out = {}
    local u = id and data[id]
    for _, c in (u and u.queue) or {} do
        if (c.type == 'BuildFactory' or c.type == 'BuildMobile' or c.type == 'Upgrade') and c.blueprintId then
            local last = out[table.getn(out)]
            local n = math.max(c.count or 1, 1)
            if last and last.id == c.blueprintId then
                last.count = last.count + n
            else
                table.insert(out, { id = c.blueprintId, count = n })
            end
        end
    end
    return out
end
local function shapeOf(q)
    local parts = {}
    for _, e in q do table.insert(parts, e.id .. 'x' .. e.count) end
    return table.concat(parts, ',')
end
-- The engine reads `__engine_queue_factory` to send the shown factory's
-- queue when it isn't selected (a mobile factory's external factory:
-- FAF's construction.lua shows `selection[1]:GetCreator()`'s queue). An
-- empty queue (an idle factory, a unit that isn't one) is nil, as moho's
-- (`probe_ui_units` Q): FAF's `ResetOrderQueue` tests `if queue`.
function SetCurrentFactoryForQueueDisplay(unit)
    queueFactory = unit and unit._id
    rawset(_G, '__engine_queue_factory', queueFactory)
    local q = factoryQueue(queueFactory)
    queueShape = shapeOf(q)
    if q[1] == nil then return nil end
    return q
end
function ClearCurrentFactoryForQueueDisplay()
    queueFactory, queueShape = nil, nil
    rawset(_G, '__engine_queue_factory', nil)
end
-- The construction panel's queue edits: the shown factory's entry `index`
-- gets `count` more (its last build) or fewer (from its back; reaching the
-- build in progress cancels it). The panel shows the change once it is sent
-- (`UserVm::build_count_changed`).
local function changeBuildCount(index, delta)
    local unit = queueFactory and GetUnitById(tostring(queueFactory))
    if not unit or not index or delta == 0 then return end
    __engine_unit_setting(unit, 'count', delta, index)
end
function IncreaseBuildCountInQueue(index, count) changeBuildCount(index, math.floor(count or 1)) end
function DecreaseBuildCountInQueue(index, count) changeBuildCount(index, -math.floor(count or 1)) end
-- Called by the engine after new unit data and after the player's orders
-- (`UserVm::check_queue`).
function __engine_check_queue()
    if not queueFactory then return end
    local q = factoryQueue(queueFactory)
    local shape = shapeOf(q)
    if shape ~= queueShape then
        queueShape = shape
        import('/lua/ui/game/gamemain.lua').OnQueueChanged(q)
    end
end

-- Unit `id`'s data, for the engine to put the player's orders in ahead of
-- the sim (`UserVm::command_issued`).
__engine_unit_fresh = fresh

-- Toggles as the selected units have them (the first unit's state).
local function first(units) local u = units and units[1] return u and fresh(u._id) end
-- The units' shared fire state; -1 if any unit has no retaliate toggle or
-- they differ (`probe_ui_units` A: engineer, radar, transport and
-- `{tank, factory}` give -1; the sim still has a state for the radar).
function GetFireState(units)
    local state
    for _, unit in units or {} do
        local u = data[unit._id]
        local bp = u and __blueprints[u.bp]
        -- (Registration leaves `CommandCaps` as text; FAF keeps the table.)
        local caps = bp and bp.General and bp.General.CommandCapsHash
        if not (caps and caps.RULEUCC_RetaliateToggle) then return -1 end
        local s = u.fireState or 0
        if state and s ~= state then return -1 end
        state = s
    end
    return state or -1
end
function GetScriptBit(units, bit)
    local u = first(units)
    if not (u and u.scriptBits) then return false end
    return math.mod(math.floor(u.scriptBits / (2 ^ bit)), 2) == 1
end
function GetIsPaused(units) local u = first(units) return u and u.paused or false end
function GetIsPausedOfUnit(unit) local u = unit and fresh(unit._id) return u and u.paused or false end

-- The selected structures as a template, offsets from the first one
-- (inferred: FAF re-centres on the first entry's footprint itself).
function GenerateBuildTemplateFromSelection()
    local units = EntityCategoryFilterDown(categories.STRUCTURE, GetSelectedUnits() or {})
    if not units[1] then
        ClearBuildTemplates()
        return
    end
    local origin = units[1]:GetPosition()
    local t = { 0, 0 }
    local minX, maxX, minZ, maxZ = 0, 0, 0, 0
    for i, u in units do
        local p = u:GetPosition()
        local x, z = p[1] - origin[1], p[3] - origin[3]
        minX, maxX = math.min(minX, x), math.max(maxX, x)
        minZ, maxZ = math.min(minZ, z), math.max(maxZ, z)
        table.insert(t, { u:GetUnitId(), i, x, z })
    end
    t[1], t[2] = math.ceil(maxX - minX), math.ceil(maxZ - minZ)
    SetActiveBuildTemplate(t)
end

-- A unit's rollover table, as moho builds it (FA's exe 0x847d40):
-- the economy as whole numbers per second (the per-tick rate times
-- 10, truncated), the rest as the unit's getters give them. Not
-- copied: moho's 'unknown' blueprint and hidden health for units
-- the player can't identify (the interface only has units it sees).
local rolloverEcon = { 'energyConsumed', 'massConsumed', 'energyRequested', 'massRequested', 'energyProduced', 'massProduced' }
local function rolloverInfo(unit)
    local info = { blueprintId = unit:GetUnitId(), health = unit:GetHealth(), maxHealth = unit:GetMaxHealth() }
    info.kills = unit:GetStat('KILLS', 0).Value
    local econ = unit:GetEconData()
    for _, k in rolloverEcon do
        info[k] = math.floor(econ[k] or 0)
    end
    for k, v in unit:GetMissileInfo() do
        info[k] = v
    end
    info.fuelRatio = unit:GetFuelRatio()
    info.shieldRatio = unit:GetShieldRatio()
    info.workProgress = unit:GetWorkProgress()
    info.userUnit = unit
    info.entityId = unit:GetEntityId()
    local army = unit:GetArmy()
    info.armyIndex = army - 1
    local a = (rawget(_G, '__engine_armies') or {})[army]
    info.teamColor = a and a.color
    local name = unit:GetCustomName()
    if name and name ~= '' then info.customName = name end
    return info
end
-- The unit under the mouse (the engine sets `__engine_rollover` each
-- frame, nil over the interface or empty ground), as moho's binding
-- builds it (FA's exe 0x848470): the unit it works on as `focus`
-- (`focusUpgrade` while upgrading), else the unit it guards as
-- `guarded`, one level deep. Not copied: moho's brief `focus` for a
-- unit it targets (blueprint and health) and `focusProp` for a prop
-- it works on; the interface has neither.
function GetRolloverInfo()
    local id = rawget(_G, '__engine_rollover')
    local unit = id and GetUnitById(id)
    if not unit or unit:IsDead() then return nil end
    local info = rolloverInfo(unit)
    local focus = unit:GetFocus()
    if focus then
        local queue = unit:GetCommandQueue()
        local upgrading = queue[1] and queue[1].type == 'Upgrade'
        info[upgrading and 'focusUpgrade' or 'focus'] = rolloverInfo(focus)
    else
        local guarded = unit:GetGuardedEntity()
        if guarded then info.guarded = rolloverInfo(guarded) end
    end
    return info
end
