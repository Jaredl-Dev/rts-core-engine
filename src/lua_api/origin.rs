//! Where our API departs from the base game (Forged Alliance as FAF runs
//! it, binary patches included): functions the base game doesn't have
//! where we have them, and functions that behave differently because we
//! chose so. The API browser marks them and lists them on its overview;
//! the FAF comparison reads them as known origins.
//!
//! Only choices go here. A gap (a stub, a partial implementation, something
//! not yet measured) is a `Status`; a difference kept because a probe or the
//! binary settled it is what the function's doc says.

use super::emit;
use super::registry::Scope;

/// How a function differs from the base game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The base game has no such function there (that VM, that class): a
    /// script calling it doesn't run in the base game.
    New,
    /// The base game has it, and ours behaves differently on purpose.
    Changed,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::New => "new",
            Origin::Changed => "changed",
        }
    }
}

/// One marked function.
#[derive(Debug)]
pub struct Mark {
    /// `"sim"`, `"user"`, or `""` for both VMs.
    pub vm: &'static str,
    /// As the browser labels it: `Name`, `table.Name`, `Class:Name`.
    pub name: &'static str,
    pub origin: Origin,
    /// What differs, in a sentence.
    pub note: &'static str,
}

const fn new(vm: &'static str, name: &'static str, note: &'static str) -> Mark {
    Mark { vm, name, origin: Origin::New, note }
}

const fn changed(vm: &'static str, name: &'static str, note: &'static str) -> Mark {
    Mark { vm, name, origin: Origin::Changed, note }
}

const TIMELINE: &str = "The replay timeline: recordings carry their major moments and can be sought.";

/// Every marked function. `marks_name_registered_functions`
/// (`tests/api_types.rs`) fails for an entry that names nothing.
pub const MARKS: &[Mark] = &[
    new("sim", "Replay.AddEvent", TIMELINE),
    new("user", "Replay.GetBuffered", TIMELINE),
    new("user", "Replay.GetEvents", TIMELINE),
    new("user", "Replay.GetKeyframes", TIMELINE),
    new("user", "Replay.GetLength", TIMELINE),
    new("user", "Replay.GetPrecompute", TIMELINE),
    new("user", "Replay.GetSeekTarget", TIMELINE),
    new("user", "Replay.IsSeeking", TIMELINE),
    new("user", "Replay.Seek", TIMELINE),
    new("user", "Text:SetVertical", "An engine extension (the ping grid's column labels)."),
    new("sim", "IEffect:BeenDestroyed", "The base game has `BeenDestroyed` on entities, weapons and slide manipulators, not on effects."),
    new("sim", "Unit:GetCreator", "The base game has it on the interface's `UserUnit` only."),
    new("sim", "Unit:IsAutoSurfaceMode", "The base game has it on the interface's `UserUnit` only."),
    new("sim", "Unit:SetAutoSurfaceMode", "The base game has it as an interface global only."),
    new("sim", "EntityCategoryFilterOut", "The base game has it in the interface's VM only."),
    new("user", "EntityCategoryCount", "The base game has it in the sim's VM only."),
    new("user", "GetUnitBlueprintByName", "The base game has it in the sim's VM only."),
    changed("sim", "Entity:HideBone", "Works on any entity; the base game has it on units only."),
    changed("sim", "Entity:ShowBone", "Works on any entity; the base game has it on units only."),
    changed("sim", "Entity:RevertCollisionShape", "Works on any entity; the base game has it on units only."),
    changed("sim", "Manipulator:BeenDestroyed", "Works on every manipulator; the base game has it on the slide manipulator only."),
    changed("sim", "GetSystemTimeSecondsOnlyForProfileUse", "Gives sim seconds, not the wall clock: a wall-clock value in the sim makes runs differ."),
    changed("sim", "GetTimeForProfile", "Gives sim seconds, not the wall clock: a wall-clock value in the sim makes runs differ."),
    changed("sim", "Projectile:GetMaxZigZag", "Gives the value in force; the base game gives -1 while nothing overrides the blueprint's."),
    changed("sim", "AIBrain:GetThreatAtPosition", "An invalid army index gives 0 and a trailing nil is accepted; the base game raises on both."),
    changed("sim", "AIBrain:CanBuildStructureAt", "An unknown blueprint raises an error a script can catch; the base game crashes."),
    changed("sim", "Platoon:UseFerryBeacon", "The units board once they reach the beacon; the base game's wait about 90 ticks longer."),
    changed("", "require", "Always raises: scripts load through `import`, not from disk."),
];

/// A function's label, as [`Mark::name`] spells it.
pub fn label(scope: &Scope, name: &str) -> String {
    match scope {
        Scope::Global => name.to_string(),
        Scope::Table(t) => format!("{t}.{name}"),
        Scope::Class(c) => format!("{}:{name}", emit::luau_class(c)),
    }
}

/// The mark on `name` in `scope` of VM `vm` (`"sim"` / `"user"`), if any.
pub fn find(vm: &str, scope: &Scope, name: &str) -> Option<&'static Mark> {
    let label = label(scope, name);
    MARKS.iter().find(|m| (m.vm.is_empty() || m.vm == vm) && m.name == label)
}
