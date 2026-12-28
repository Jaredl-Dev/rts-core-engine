
-- Engine hook (every game's scripts): the cursor lock rows, and Screen Edge Pans Main View's third choice. Their values
-- are `render/pointer.rs`'s, read as console commands (`render/console.rs`).
do
    local lockStates = {
        { text = "<LOC _Off>", key = 0 },
        { text = "<LOC cursor_0003>In Game", key = 1 },
        { text = "<LOC cursor_0004>Always", key = 2 },
    }

    local function lockRow(title, key, command)
        return {
            title = title,
            key = key,
            type = 'toggle',
            default = 1,
            set = function(_, value)
                ConExecute(command .. ' ' .. tostring(value))
            end,
            custom = { states = lockStates },
        }
    end

    for _, section in options do
        local items = section.items or {}
        local lockAt = nil
        for i, item in items do
            if item.key == 'lock_fullscreen_cursor_to_window' then
                lockAt = i
            elseif item.key == 'screen_edge_pans_main_view' then
                -- The original's "On" keeps its number, so a profile that has it on pans in a window too.
                item.custom = {
                    states = {
                        { text = "<LOC _Off>", key = 0 },
                        { text = "<LOC cursor_0001>Fullscreen", key = 2 },
                        { text = "<LOC cursor_0002>Fullscreen + Windowed", key = 1 },
                    },
                }
            end
        end
        -- Where the old row was: on the tab each game has it on.
        if lockAt then
            items[lockAt] = lockRow(items[lockAt].title, 'eng_lock_fullscreen_cursor', 'eng_LockFullscreenCursor')
            table.insert(items, lockAt + 1, lockRow("<LOC cursor_0005>Lock Windowed Cursor To Window", 'eng_lock_windowed_cursor', 'eng_LockWindowedCursor'))
        end
    end
end
