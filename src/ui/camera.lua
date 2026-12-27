-- moho's CameraImpl for the interface (`GetCamera('WorldCamera')`,
-- `GetCamera('WorldCamera2')` in split view): reads the renderer's camera of
-- its name (`__engine_cameras`, set every frame by
-- `UserVm::set_camera_states`) and queues moves for it
-- (`__engine_camera_requests`, taken by `UserVm::take_camera_requests`). The
-- minimap's (`GetCamera('MiniMap')`) is the renderer's minimap camera while a
-- minimap shows. A camera the renderer has none of reads the main one's.
local methods = moho.CameraImpl_methods

local default = { focus = { 0, 0, 0 }, zoom = 100, min = 8, max = 1000, pitch = 0, heading = math.pi }
local function state(self)
    local all = rawget(_G, '__engine_cameras')
    if not all then return default end
    return all[rawget(self, '_c_name') or ''] or all.WorldCamera or default
end
local function request(self, r)
    local q = rawget(_G, '__engine_camera_requests')
    if not q then q = {} rawset(_G, '__engine_camera_requests', q) end
    r.camera = rawget(self, '_c_name')
    table.insert(q, r)
end

-- `WaitFor(camera)` (UserCamera.lua's `WaitForCamera`, which then tells the
-- sim's cinematic to go on): busy while a timed move asked of it hasn't
-- reached the renderer or is still under way. Without a renderer
-- (headless) moves are taken at once and nothing waits, as `SimCamera.lua`
-- says of headless runs.
function __engine_camera_busy(cam)
    local name = type(cam) == 'table' and rawget(cam, '_c_name')
    if not name then return false end
    for _, r in rawget(_G, '__engine_camera_requests') or {} do
        if (r.camera or 'WorldCamera') == name and (r.seconds or 0) > 0 then return true end
    end
    local all = rawget(_G, '__engine_cameras')
    local s = all and all[name]
    return s ~= nil and s.moving == true
end

methods.GetFocusPosition = function(self) local f = state(self).focus return Vector(f[1], f[2], f[3]) end
methods.GetZoom = function(self) return state(self).zoom end
-- The latest zoom asked for this camera and not yet applied, else the
-- current one.
methods.GetTargetZoom = function(self)
    local q = rawget(_G, '__engine_camera_requests')
    local name = rawget(self, '_c_name')
    for i = table.getn(q or {}), 1, -1 do
        if q[i].zoom and q[i].camera == name then return q[i].zoom end
    end
    return state(self).zoom
end
-- The renderer's farthest zoom (its `SetMaxZoomMult` already applied).
methods.GetMaxZoom = function(self) return state(self).max end
methods.GetMinZoom = function(self) return state(self).min end
methods.SetZoom = function(self, zoom, seconds) request(self, { zoom = zoom, seconds = seconds or 0 }) end
methods.SetTargetZoom = function(self, zoom) request(self, { zoom = zoom, seconds = 0 }) end
-- The farthest zoom over the whole-map view (FAF's minimap sets 1.0).
methods.SetMaxZoomMult = function(self, mult) request(self, { max_zoom_mult = mult }) end
-- Heading and pitch in radians, as moho's (0x7b44f0: the camera's +0x34c
-- and +0x344), which `RestoreSettings` and `MoveTo` take back.
methods.SaveSettings = function(self)
    local s = state(self)
    return { Zoom = s.zoom, Pitch = s.pitch, Heading = s.heading, Focus = Vector(s.focus[1], s.focus[2], s.focus[3]) }
end
-- Moho's (0x7b46e0) is `SnapTo(Focus, { Heading, Pitch }, Zoom)`.
methods.RestoreSettings = function(self, settings)
    if settings then request(self, { focus = settings.Focus, zoom = settings.Zoom, heading = settings.Heading, pitch = settings.Pitch, seconds = 0 }) end
end
-- `hpr`: heading (pi faces north), pitch (down from level), roll (unused),
-- radians. The camera turns to it (over `seconds`) and holds it until
-- `RevertRotation` (moho's vtable +0x38, 0x7b02d0).
local function move(self, position, hpr, zoom, seconds)
    local heading, pitch
    if type(hpr) == 'table' then heading, pitch = tonumber(hpr[1]), tonumber(hpr[2]) end
    request(self, { focus = position, zoom = zoom, heading = heading, pitch = pitch, seconds = seconds or 0 })
end
methods.MoveTo = function(self, position, hpr, zoom, seconds) move(self, position, hpr, zoom, seconds) end
methods.SnapTo = function(self, position, hpr, zoom) move(self, position, hpr, zoom, 0) end
methods.MoveToRegion = function(self, region, seconds)
    if not region then return end
    local cx, cz = (region.x0 + region.x1) / 2, (region.y0 + region.y1) / 2
    local size = math.max(region.x1 - region.x0, region.y1 - region.y0)
    -- The height stays the camera's: the renderer eases it to the ground.
    request(self, { focus = { cx, state(self).focus[2], cz }, zoom = size, seconds = seconds or 0 })
end
-- Follows the units (user units, or entity ids as the sim's camera requests
-- send) at their middle, from `zoom`, until the camera is moved by hand or
-- they're all gone; `seconds` to get there.
methods.TrackEntities = function(self, units, zoom, seconds)
    local ids = {}
    for _, u in units or {} do
        local id = tonumber(type(u) == 'table' and u.GetEntityId and u:GetEntityId() or u)
        if id then table.insert(ids, id) end
    end
    if table.getn(ids) > 0 then request(self, { track = ids, zoom = zoom, seconds = seconds or 0 }) end
end
methods.Reset = function(self) request(self, { reset = true }) end
-- A camera turned by Space and the mouse (or Insert / Delete) eases back to
-- the usual view; `HoldRotation` keeps its heading and pitch as it zooms.
methods.RevertRotation = function(self) request(self, { revert_rotation = true }) end
methods.HoldRotation = function(self) request(self, { hold_rotation = true }) end
-- How the camera's moves go (the sim's cinematics ask for these through
-- `SimCamera`): eased in and out (the default) or at an even pace, timed on
-- the system clock (the default) or the game's, which slows with the game
-- and stops while it's paused.
methods.EnableEaseInOut = function(self) request(self, { ease = true }) end
methods.DisableEaseInOut = function(self) request(self, { ease = false }) end
methods.UseGameClock = function(self) request(self, { game_clock = true }) end
methods.UseSystemClock = function(self) request(self, { game_clock = false }) end
methods.SetAccMode = function(self, mode) end
-- Turns `headingRate` turns a second about the vertical (and zooms
-- `zoomRate` a second) until the camera is moved, reset or reverted.
methods.Spin = function(self, headingRate, zoomRate) request(self, { spin_heading = headingRate or 0, spin_zoom = zoomRate or 0 }) end

-- `UIZoomTo(units, seconds)`: frames the units. moho's (0x86ce20) frames
-- their positions' box widened 20 each way, which sets the zoom to the box's
-- larger side (0x7af970): one unit zooms to 40, two 40 apart to 80
-- (`probe_select_zoom`). It looks at the box's middle, height included: the
-- camera rests on the ground along its line of sight, so a point under the
-- ground would put the units off the middle of the view.
function UIZoomTo(units, seconds)
    local x0, y0, z0, x1, y1, z1
    for _, u in units or {} do
        if u and not u:IsDead() then
            local p = u:GetPosition()
            x0, y0, z0 = math.min(x0 or p[1], p[1]), math.min(y0 or p[2], p[2]), math.min(z0 or p[3], p[3])
            x1, y1, z1 = math.max(x1 or p[1], p[1]), math.max(y1 or p[2], p[2]), math.max(z1 or p[3], p[3])
        end
    end
    if not x0 then return end
    local cx, cy, cz = (x0 + x1) / 2, (y0 + y1) / 2, (z0 + z1) / 2
    request({}, { focus = { cx, cy, cz }, zoom = math.max(x1 - x0, z1 - z0) + 40, seconds = seconds or 0 })
end

-- `UISelectAndZoomTo(userunit, seconds)`: selects the unit and frames it (the
-- commander and idle-engineer avatars). moho's (0x86cba0) selects it, then
-- has the world camera frame a box 20 out from the unit's position each way
-- (0x7afb10), the box UIZoomTo frames for one unit (0x86ce20). (The real
-- game's box is the unit's bounds: a T1 tank zooms to 40.84, not 40.)
function UISelectAndZoomTo(unit, seconds)
    if not unit or unit:IsDead() then return end
    SelectUnits({ unit })
    UIZoomTo({ unit }, seconds)
end
