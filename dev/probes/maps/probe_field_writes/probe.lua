-- Differential probe: what writing a field does on a value of each type. The
-- original keeps a field written on a boolean or a function in one table per
-- type; its `config.lua` makes writes to nil, numbers and strings raise, and
-- FAF's blocks booleans too. A "PROBE" line per type: the write, the field read
-- back from the same value and from another of the type, and a field never
-- written. Then what `getmetatable` gives for the types that keep fields.
--   real game (Windows): dev/probes/run_faf.ps1 probe_field_writes 60
--   ours: cargo run -- --headless --no-ai --ticks 200 --script dev/probes/maps/probe_field_writes/probe.lua

local function attempt(f)
    local ok, result = pcall(f)
    if ok then return tostring(result) end
    return 'error'
end

local function probe(name, value, other)
    local write = attempt(function() value.probe_field = 7 return 'ok' end)
    LOG('PROBE ' .. name .. ' write=' .. write ..
        ' same=' .. attempt(function() return value.probe_field end) ..
        ' other=' .. attempt(function() return other.probe_field end) ..
        ' unset=' .. attempt(function() return value.probe_unset end))
end

probe('nil', nil, nil)
probe('boolean', false, true)
probe('number', 5, 6)
probe('string', 'probe', 'other')
probe('function', function() end, function() return 1 end)
LOG('PROBE cfunction sees a function field=' .. attempt(function() return LOG.probe_field end))
probe('cfunction', LOG, WARN)
probe('thread', coroutine.create(function() end), coroutine.create(function() end))
probe('category', categories.ENGINEER, categories.COMMAND)

local function metatable(name, value)
    local mt = getmetatable(value)
    LOG('PROBE ' .. name .. ' metatable kept=' .. tostring(rawget(mt, 'probe_field')) ..
        ' newindex=' .. type(rawget(mt, '__newindex')))
end

metatable('boolean', false)
metatable('function', probe)
metatable('cfunction', LOG)

-- After the interface half.
ForkThread(function()
    WaitSeconds(15)
    LOG('PROBE done')
end)
