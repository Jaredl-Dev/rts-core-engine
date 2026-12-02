//! What the interface calls in the user VM's Lua, in one place: callbacks on
//! controls' script objects, FAF's global `OnSync`, and functions of FAF's
//! interface modules (`gamemain.OnBeat`). The name, arguments and result of
//! each are written only here; call sites fetch by the generated constant
//! and call through the generated function, so a wrong argument is a compile
//! error and the API browser shows what is really passed.
//!
//! The call sites keep their own handling of a missing function and of an
//! error (most log `UI <name> failed` and carry on), so they use the
//! `call_*` form on the function they fetched.

use mlua::prelude::*;

use crate::engine::api::moho;
use crate::lua_api::shapes::List;
use crate::lua_api::{Obj, callbacks};

callbacks! {
    /// Callbacks on any control's script object.
    moho::Control {
        /// As soon as the engine has created the control.
        OnInit();
        /// The control is being destroyed (each control under it first),
        /// before it is removed.
        OnDestroy();
        /// Every interface frame, on a control that asked for frames
        /// (`SetNeedsFrameUpdate`): the seconds since the last one.
        OnFrame(delta: f32);
        /// The control is hidden or shown (and its children as the change
        /// passes down). Returning true stops the change going on to its
        /// children.
        OnHide(hidden: bool) -> bool;
        /// An input event for the control (`Type`: `ButtonPress`,
        /// `MouseMotion`, `KeyDown`, ...), then for its parents until one
        /// returns true. A world view's goes to the view only.
        HandleEvent(event: LuaTable) -> bool;
        /// Another control took the keyboard focus this one held.
        OnKeyboardFocusChange();
        /// On the focused edit, when a mouse press lands on another control.
        OnLoseKeyboardFocus();
    }

    /// Callbacks on a bitmap's script object.
    moho::Bitmap {
        /// A playing animation moved to frame `frame`.
        OnAnimationFrame(frame: usize);
        /// A playing animation reached its end.
        OnAnimationFinished();
        /// `Stop()` on an animation that was playing.
        OnAnimationStopped();
    }

    /// Callbacks on an edit box's script object.
    moho::Edit {
        /// The text changed (not called again while it runs).
        OnTextChanged(new: String, old: String);
        /// Enter in the focused edit; the edit is emptied afterwards.
        OnEnterPressed(text: String);
        /// Esc in the focused edit. Unless it returns true, the engine
        /// clears the text.
        OnEscPressed(text: String) -> bool;
        /// A key in the focused edit that neither edits the text nor types a
        /// character: its virtual key code and the key event.
        OnNonTextKeyPressed(key_code: i64, event: LuaTable);
        /// A character typed in the focused edit (its code point).
        /// Returning true takes it: the engine doesn't insert it.
        OnCharPressed(char_code: u32) -> bool;
    }

    /// Callbacks on an item list's script object.
    moho::ItemList {
        /// The row under the mouse changed: its 0-based index, -1 for none.
        OnMouseoverItem(row: i64);
        /// A button press on row `row` (0-based), with the mouse event.
        OnClick(row: i64, event: LuaTable);
        /// A double click on row `row` (0-based), with the mouse event.
        OnDoubleClick(row: i64, event: LuaTable);
    }

    /// Callbacks on a posted dragger (`PostDragger`).
    moho::Dragger {
        /// The mouse moved while the dragger is posted.
        OnMove(x: f32, y: f32);
        /// The button was released; the dragger is no longer posted.
        OnRelease(x: f32, y: f32);
    }

    /// Callbacks on a movie control's script object.
    moho::Movie {
        /// The movie reached its end.
        OnFinished();
    }

    /// Callbacks on a world view's script object.
    moho::UIWorldView {
        /// Each frame on the unlocked world view under the mouse, to let it
        /// pick the cursor.
        OnUpdateCursor();
        /// As the view is drawn, with the seconds since the last frame: the
        /// debug lines and circles drawn meanwhile show in this view (FAF's
        /// binary patch).
        OnRenderWorld(delta: f32);
    }

    /// Globals of FAF's interface scripts.
    global(user) UserGlobals {
        /// Each beat, after `Sync` is replaced by the sim's copy and
        /// `PreviousSync` by the old one.
        OnSync();
    }

    module(user, "/lua/ui/game/gamemain.lua") Gamemain {
        /// On each sim beat the interface receives, after the beat's economy
        /// data is set.
        OnBeat();
        /// On a beat, for each unit of the focus army damaged since the last
        /// one (units that still exist).
        OnFocusArmyUnitDamaged(unit: Obj<moho::UserUnit>);
        /// The selection changed.
        OnSelectionChanged(old: List<Obj<moho::UserUnit>>, new: List<Obj<moho::UserUnit>>, added: List<Obj<moho::UserUnit>>, removed: List<Obj<moho::UserUnit>>);
        /// The game paused: who paused it (0 from the engine's own pause)
        /// and their timeouts left.
        OnPause(paused_by: i64, timeouts_remaining: i64);
        /// The game resumed.
        OnResume();
        /// After `OnPause` / `OnResume`, whenever the paused state changes.
        OnUserPause(paused: bool);
    }

    module(user, "/lua/ui/uimain.lua") Uimain {
        /// Once, when the sim ends the game.
        NoteGameOver();
        /// The game speed step changed (or the game starts away from normal
        /// speed): the 1-based session client that changed it, and the step.
        NoteGameSpeedChanged(client: u32, step: i32);
        /// The window changed size (`head` is always 1).
        OnApplicationResize(head: i64, width: f32, height: f32);
        /// Every mouse button press, wherever it lands, before it is
        /// delivered to a control: `{ Type = "ButtonPress", x, y }`.
        OnMouseButtonPress(event: LuaTable);
    }

    module(user, "/lua/ui/game/commandgraph.lua") Commandgraph {
        /// Shift went down (true) or up (false).
        OnCommandGraphShow(show: bool);
        /// A waypoint drag began in the world view.
        OnCommandDragBegin();
        /// A waypoint drag ended with the button released:
        /// `{ Type = "ButtonRelease", MouseX, MouseY }` and the dragged
        /// command's id.
        OnCommandDragEnd(event: LuaTable, command: u32);
    }

    module(user, "/lua/ui/game/commandmode.lua") Commandmode {
        /// The current command mode: `{ mode, data }` (the engine reads
        /// `data.name`).
        GetCommandMode() -> LuaTable;
        /// Ends the command mode (true when the player cancelled it).
        EndCommandMode(is_cancel: bool);
        /// The console command `StartCommandMode <mode> <name>`.
        #[lua(required)]
        StartCommandMode(mode: &str, data: LuaTable);
        /// An order the player gave through the world view:
        /// `{ CommandType, Clear, Blueprint, LuaParams, Target = { Type,
        /// Position, EntityId }, Units }`.
        OnCommandIssued(command: LuaTable);
    }

    module(user, "/lua/user/UserScriptCommand.lua") UserScriptCommand {
        /// Asked about a world click in the script command mode, with the
        /// order as `OnCommandIssued` gets it. The order is given only when
        /// the returned table has `UserValidated = true`, to its
        /// `AuthorizedUnits`, with the rest of the table as the order's data.
        VerifyScriptCommand(command: LuaTable) -> LuaValue;
    }

    module(user, "/lua/options/optionslogic.lua") Optionslogic {
        /// At interface start-up, before the engine applies the profile's
        /// options.
        #[lua(required)]
        GetCurrent();
    }

    module(user, "/lua/ui/dialogs/createunit.lua") CreateUnitDialog {
        /// The console command `PopupCreateUnitMenu`, with the mouse's
        /// screen position (the base game's and LOUD's dialog opens there;
        /// FAF's ignores it).
        #[lua(required)]
        CreateDialog(x: f32, y: f32);
    }

    module(user, "/lua/ui/game/selection.lua") SelectionSets {
        /// The console command `UI_MakeSelectionSet <name>`.
        #[lua(required)]
        AddCurrentSelectionSet(name: &str);
        /// The console command `UI_ApplySelectionSet <name>`.
        #[lua(required)]
        ApplySelectionSet(name: &str);
    }

    module(user, "/lua/ui/game/screenshot.lua") Screenshot {
        /// A `Dump_Frame` (Ctrl-F) was written, as the file `name`.
        #[lua(required)]
        Saved(name: &str);
        /// A `Dump_Frame` wasn't written, for `reason`.
        #[lua(required)]
        Failed(reason: &str);
    }
}
