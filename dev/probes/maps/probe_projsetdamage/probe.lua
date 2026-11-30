-- Differential probe: Projectile:SetDamage(amount, radius). Does the engine
-- deal that damage itself on impact? Three shells dropped on three tanks,
-- none given a weapon's damage table: A after SetDamage(25), B without,
-- C after SetDamage(25, 5). LOUD's split tactical missiles call SetDamage(25).
--   real game: powershell -ExecutionPolicy Bypass -File dev\probes\run_faf.ps1 probe_projsetdamage
--   ours:      cargo run --release -- --headless --ticks 120 --script dev/probes/maps/probe_projsetdamage/probe.lua
local armies = ListArmies()
local w, h = GetMapSize()
local cx, cz = w / 2, h / 2
local BP = '/projectiles/TDFGauss01/TDFGauss01_proj.bp'

ForkThread(function()
    WaitTicks(5)
    local cases = {
        { name = 'A', set = function(p) return p:SetDamage(25) end },
        { name = 'B' },
        { name = 'C', set = function(p) return p:SetDamage(25, 5) end },
    }
    for i, c in cases do
        local x, z = cx - 20 + i * 12, cz
        -- No fighting: an unarmed engineer launches, the target holds fire.
        c.target = CreateUnitHPR('uel0201', armies[2], x, GetTerrainHeight(x, z), z, 0, 0, 0)
        c.target:SetFireState(1)
        c.launcher = CreateUnitHPR('uel0105', armies[1], x + 6, GetTerrainHeight(x + 6, z), z, 0, 0, 0)
        c.hp0 = c.target:GetHealth()
        local p = c.launcher:CreateProjectile(BP, 0, 3, 0, 0, -1, 0)
        Warp(p, Vector(x, GetTerrainHeight(x, z) + 6, z))
        p:SetVelocity(0, -20, 0)
        if c.set then
            local ok, r = pcall(c.set, p)
            LOG('PROBE ', c.name, ' set ok=', tostring(ok), ' ret=', type(r))
        end
        LOG('PROBE ', c.name, ' damagedata=', type(p.DamageData), ' amount=', tostring(p.DamageData and p.DamageData.DamageAmount))
    end
    WaitTicks(30)
    for _, c in cases do
        local hp = c.target:BeenDestroyed() and -1 or c.target:GetHealth()
        local near = c.launcher:BeenDestroyed() and -1 or c.launcher:GetHealth()
        LOG('PROBE ', c.name, ' target lost=', string.format('%.1f', c.hp0 - hp), ' launcher hp=', string.format('%.1f', near))
    end
    LOG('PROBE done')
end)
