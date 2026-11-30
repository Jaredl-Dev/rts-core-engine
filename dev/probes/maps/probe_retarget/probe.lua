-- Differential probe: which callbacks a weapon's script hears when its target
-- is replaced. A point defence holds target A with B also in range; A is then
-- killed, destroyed or warped out of range. One rig after another, at the
-- same spot. Logged per rig: every
-- OnLostTarget / OnGotTarget with its tick, and the weapon's target whenever
-- it changes. The "disable" rigs turn the weapon off inside OnLostTarget (as
-- a packing weapon state does) and on again 15 ticks later: does OnGotTarget
-- still come while it is off?
--   real game: powershell -ExecutionPolicy Bypass -File dev\probes\run_faf.ps1 probe_retarget
--   ours:      cargo run --release -- --headless --no-ai --ticks 700 --script dev/probes/maps/probe_retarget/probe.lua
local armies = ListArmies()
local w, h = GetMapSize()
local cx, cz = w / 2, h / 2
local function spawn(bp, army, x, z)
    return CreateUnitHPR(bp, army, x, GetTerrainHeight(x, z), z, 0, 0, 0)
end

-- name, how A goes, whether OnLostTarget turns the weapon off, whether B exists
local RIGS = {
    { 'kill',            'kill',    false, true },
    { 'kill-disable',    'kill',    true,  true },
    { 'destroy',         'destroy', false, true },
    { 'destroy-disable', 'destroy', true,  true },
    { 'warp',            'warp',    false, true },
    { 'warp-disable',    'warp',    true,  true },
    { 'kill-alone',      'kill',    false, false },
}

local function run(def)
    local name, how, disable, both = def[1], def[2], def[3], def[4]
    local start = GetGameTick()
    local function at()
        return GetGameTick() - start
    end
    local pd = spawn('ueb2101', armies[1], cx, cz)
    local a = spawn('ueb1101', armies[2], cx + 10, cz)
    a:SetCanTakeDamage(false)
    local b
    local wep = pd:GetWeapon(1)
    local gone, off, last = false, nil, 'none'
    local function label(t)
        if not t then return 'none' end
        if t == a then return 'A' end
        if t == b then return 'B' end
        return 'other'
    end
    for _, cb in { 'OnLostTarget', 'OnGotTarget' } do
        local cbname = cb
        wep[cbname] = function(self)
            LOG('PROBE ', name, ' t=', at(), ' ', cbname, ' weapon ', off and 'off' or 'on', ' target ', label(self:GetCurrentTarget()))
            if cbname == 'OnLostTarget' and disable and gone and not off then
                off = at()
                self:SetEnabled(false)
                LOG('PROBE ', name, ' t=', at(), ' disabled in OnLostTarget')
            end
            local f = getmetatable(self)[cbname]
            if f then return f(self) end
        end
    end
    for t = 1, 80 do
        WaitTicks(1)
        if t == 15 and both then
            b = spawn('ueb1101', armies[2], cx - 14, cz)
            b:SetCanTakeDamage(false)
        end
        if t == 35 then
            gone = true
            if how == 'kill' then
                a:SetCanTakeDamage(true)
                a:Kill()
            elseif how == 'destroy' then
                a:Destroy()
            else
                Warp(a, { cx + 4, GetTerrainHeight(cx + 4, cz + 45), cz + 45 })
            end
            LOG('PROBE ', name, ' t=', at(), ' A ', how)
        end
        if off and at() - off == 15 then
            off = nil
            wep:SetEnabled(true)
            LOG('PROBE ', name, ' t=', at(), ' enabled again')
        end
        local now = label(wep:GetCurrentTarget())
        if now ~= last then
            LOG('PROBE ', name, ' t=', at(), ' target ', last, ' -> ', now)
            last = now
        end
    end
    for _, u in { pd, a, b } do
        if u and not u:BeenDestroyed() then u:Destroy() end
    end
    WaitTicks(8)
end

ForkThread(function()
    WaitTicks(5)
    for _, def in RIGS do
        run(def)
    end
    LOG('PROBE done')
end)
