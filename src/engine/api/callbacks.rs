//! Every script callback the sim calls on its objects, in one place: the
//! name (written only here), the arguments and their types. Call sites use
//! the generated functions (`UnitCallbacks::on_stop_being_built(lua, &obj,
//! what, builder, layer)`), so a misspelt callback or a wrong argument is a
//! compile error instead of a silently skipped `run_script`. The blocks are
//! collected for `--dump-api` (`type UnitCallbacks = { ... }` in Luau,
//! `---@class UnitCallbacks` in EmmyLua).
//!
//! `what` names the object in the log when the callback raises (moho's
//! "Error running <name> script in <what>").

use mlua::prelude::*;

use crate::engine::api::moho;
use crate::engine::sim::layer::Layer;
use crate::lua_api::shapes::{DamageType, Instigator, List, Loose, Quaternion, TerrainType, Vector};
use crate::lua_api::{Obj, callbacks};

callbacks! {
    /// Callbacks on any entity's script object (units, props, projectiles,
    /// shields, ...).
    moho::Entity {
        /// After the script object of a blueprint-less entity is created.
        OnCreate();
        /// The entity is being destroyed (end of the beat it was destroyed in,
        /// still attached).
        OnDestroy();
        /// An entity attached to this one (cargo, a shield, ...) was killed
        /// (`Entity::Kill`, any kind of entity).
        OnAttachedKilled(attached: Obj<moho::Entity>);
        /// The entity this one is attached to was killed.
        OnParentKilled(parent: Obj<moho::Entity>);
        /// An entity attached to this one ran its `OnDestroy`; it is detached next.
        OnAttachedDestroyed(attached: Obj<moho::Entity>);
        /// The entity this one is attached to ran its `OnDestroy`.
        OnParentDestroyed(parent: Obj<moho::Entity>);
        /// Killed: `instigator` (or nil), the damage type, the overkill ratio.
        OnKilled(instigator: Instigator, kind: DamageType, overkill: f64);
        /// Damaged by `amount` after armour, only when that is more than 0
        /// (MohoEngine.dll `DealDamage` 0x10308181; `direction` is the
        /// target's position minus the damage's location, not normalised).
        OnDamage(instigator: Instigator, amount: f64, direction: Vector, kind: DamageType);
        /// Fully reclaimed by `reclaimer`.
        OnReclaimed(reclaimer: Obj<moho::Unit>);
        /// The engine destroying the object through its script (`self:Destroy()`).
        Destroy();
        /// On a target that was fully reclaimed, after `OnReclaimed` and
        /// before it is destroyed (always with 0): a prop it returns is the
        /// wreck left behind.
        CreateWreckageProp(overkill_ratio: f64) -> Loose<Option<Obj<moho::Prop>>>;
        /// Asked of an entity a projectile enters or would hit (and of a
        /// projectile hitting another projectile, each way; `firing_weapon`
        /// is always nil): false or nil refuses the collision. Missing or
        /// failing accepts it.
        OnCollisionCheck(other: Obj<moho::Entity>, firing_weapon: Option<Obj<moho::Weapon>>) -> bool;
        /// Asked of each entity along a beam, nearest first: false or nil
        /// lets the beam pass, and the first that accepts stops it. Missing
        /// or failing accepts.
        OnCollisionCheckWeapon(weapon: Obj<moho::Weapon>) -> bool;
    }

    /// Callbacks on a blip's script object.
    moho::Blip {
        /// Its unit was destroyed, or the blip was dropped.
        OnDestroy();
    }

    /// Callbacks on a shield entity's script object.
    moho::Shield {
        /// Asked of each shield an area damage touches from outside: a
        /// number above 0 is the damage it absorbs (anything else: none).
        OnGetDamageAbsorption(instigator: Instigator, amount: f64, kind: DamageType) -> Loose<Option<f64>>;
    }

    /// Callbacks on unit script objects.
    moho::Unit {
        OnPreCreate();
        OnCreate();
        /// Being killed: before the units attached to it or carrying it hear
        /// of it, and before `OnKilled`. The scripts' sets `self.Dead`.
        SetDead();
        /// The unit changed layer (`old` is `"None"` at creation).
        OnLayerChange(new: &str, old: &str);
        /// The terrain type under the unit changed (terrain type tables).
        OnTerrainTypeChange(new: Loose<Option<TerrainType>>, old: Loose<Option<TerrainType>>);
        OnStartBeingBuilt(builder: Obj<moho::Unit>, layer: Layer);
        /// Construction finished (`builder` nil when spawned complete).
        OnStopBeingBuilt(builder: Option<Obj<moho::Unit>>, layer: Layer);
        /// A crashing aircraft hit `with` (`"Terrain"` / `"Water"`).
        OnImpact(with: &str);
        OnMotionHorzEventChange(new: &str, old: &str);
        OnMotionVertEventChange(new: &str, old: &str);
        OnRunOutOfFuel();
        OnGotFuel();
        OnFailedTeleport();
        /// Teleport starts: the beacon (or nil), destination and orientation.
        OnTeleportUnit(teleporter: Loose<Option<Obj<moho::Unit>>>, location: Vector, orientation: Quaternion);
        /// `adjacent` touches this structure; `trigger` is the one just finished.
        OnAdjacentTo(adjacent: Obj<moho::Unit>, trigger: Obj<moho::Unit>);
        OnNotAdjacentTo(adjacent: Obj<moho::Unit>);
        OnFerryPointSet();
        OnStartSacrifice(target: Obj<moho::Unit>);
        OnStopSacrifice(target: Obj<moho::Unit>);
        OnSpecialAction(location: Vector);
        OnStartReclaim(target: Obj<moho::Entity>);
        /// Reclaim ended (`target` nil when used up).
        OnStopReclaim(target: Option<Obj<moho::Entity>>);
        OnAddToStorage(carrier: Obj<moho::Unit>);
        OnRemoveFromStorage(carrier: Obj<moho::Unit>);
        OnTransportAttach(bone: String, unit: Obj<moho::Unit>);
        OnTransportDetach(bone: String, unit: Obj<moho::Unit>);
        OnStartRefueling();
        OnTransportOrdered();
        OnStartTransportLoading();
        OnTransportAborted();
        OnStopTransportLoading();
        OnStartTransportBeamUp(transport: Obj<moho::Unit>, bone: String);
        OnStopTransportBeamUp();
        OnPrepareArmToBuild();
        OnStartBuilderTracking();
        OnStopBuilderTracking();
        OnFailedToBuild();
        /// `order`: `"MobileBuild"`, `"FactoryBuild"`, `"Upgrade"`, `"Repair"`, ...
        OnStartBuild(target: Obj<moho::Unit>, order: &str);
        /// Asked of the builder before a build that isn't an upgrade, with
        /// the unit blueprint: false or nil refuses it. Missing or failing
        /// allows it.
        CheckBuildRestriction(blueprint: LuaTable) -> bool;
        /// Asked of the builder when a mobile build starts on a wreck of the
        /// same unit: the share of the build the wreck gives (nil: none).
        GetRebuildBonus(blueprint: LuaTable) -> Option<f64>;
        /// What reclaiming `target` costs this unit: time in seconds,
        /// energy, mass (nil counts as 0). Missing or failing: all 0.
        GetReclaimCosts(target: Obj<moho::Entity>) -> (Option<f64>, Option<f64>, Option<f64>);
        /// What capturing `target` costs this unit: time in seconds, energy,
        /// mass (nil counts as 0; time 0 means it can't). Missing or
        /// failing: all 0.
        GetCaptureCosts(target: Obj<moho::Unit>) -> (Option<f64>, Option<f64>, Option<f64>);
        OnStopBuild(target: Obj<moho::Unit>, order: &str);
        OnFailedToBeBuilt();
        OnBuildProgress(target: Obj<moho::Unit>, old: f64, new: f64);
        OnBeingBuiltProgress(builder: Obj<moho::Unit>, old: f64, new: f64);
        OnDecayed();
        /// A repair task ended.
        ClearWork();
        /// An assister joins `target`'s enhancement.
        InheritWork(target: Obj<moho::Unit>);
        OnSiloBuildStart(weapon: Obj<moho::Weapon>);
        OnSiloBuildEnd(weapon: Obj<moho::Weapon>);
        OnNukeLaunched();
        OnNukeArmed();
        OnProductionActive();
        OnProductionInActive();
        OnConsumptionActive();
        OnConsumptionInActive();
        OnPaused();
        OnUnpaused();
        OnScriptBitSet(bit: u16);
        OnScriptBitClear(bit: u16);
        OnAutoModeOn();
        OnAutoModeOff();
        OnStartRepeatQueue();
        OnStopRepeatQueue();
        OnAssignedFocusEntity();
        /// Health changed by a quarter step (fractions of max health).
        OnHealthChanged(new: f64, old: f64);
        /// First seen by `army`.
        OnDetectedBy(army: u32);
        /// Damaged (more than 0, after armour) by an instigator of army
        /// `army` (1-based; MohoEngine.dll `DealDamage` 0x10307708). FAF's is
        /// empty.
        OnDamageBy(army: u32);
        /// Armour multiplied a hit of `kind` by 2 or more (`DealDamage`
        /// 0x10307761; FAF defines none).
        OnExtraDamageDealt(kind: DamageType);
        OnStartCapture(target: Obj<moho::Unit>);
        OnStopCapture(target: Obj<moho::Unit>);
        OnFailedCapture(target: Obj<moho::Unit>);
        OnStartBeingCaptured(captor: Obj<moho::Unit>);
        OnStopBeingCaptured(captor: Obj<moho::Unit>);
        OnFailedBeingCaptured(captor: Obj<moho::Unit>);
        OnCaptured(captor: Obj<moho::Unit>);
        /// A foot-plant bone touched the ground (local offset).
        OnAnimCollision(bone: String, x: f64, y: f64, z: f64);
        OnAnimTerrainCollision(bone: String, x: f64, y: f64, z: f64);
    }

    /// Callbacks on prop script objects.
    moho::Prop {
        /// A unit walked into a single tree: the push direction and depth.
        OnCollision(other: Obj<moho::Unit>, nx: f64, ny: f64, nz: f64, depth: f64);
    }

    /// Callbacks on projectile script objects.
    moho::Projectile {
        OnCreate(in_water: bool);
        OnEnterWater();
        OnExitWater();
        /// `kind`: `"Terrain"`, `"Water"`, `"Unit"`, `"Shield"`, `"Prop"`, ...
        OnImpact(kind: &str, target: Loose<Option<Obj<moho::Entity>>>);
        /// A tracking projectile's target entity is gone.
        OnLostTarget();
        OnDestroy();
    }

    /// Callbacks on collision beam script objects.
    moho::CollisionBeamEntity {
        OnCreate();
        OnEnable();
        OnDisable();
        OnImpact(kind: &str, target: Loose<Option<Obj<moho::Entity>>>);
    }

    /// Callbacks on weapon script objects.
    moho::Weapon {
        OnCreate();
        OnDestroy();
        OnFire();
        OnGotTarget();
        OnLostTarget();
        OnHaltFire();
        /// An overcharge order took this weapon (`api::overcharge`).
        OnEnableWeapon();
        /// An overcharge order ended without firing this weapon.
        OnDisableWeapon();
        /// The aim bone's label (`FireControl` or the first aim bone).
        OnStartTracking(label: String);
        OnStopTracking(label: String);
    }

    /// Callbacks on platoon script objects.
    moho::Platoon {
        OnCreate(plan: &str);
        OnUnitsAddedToPlatoon();
        OnDestroy();
    }

    /// Callbacks on AI brain script objects.
    moho::AIBrain {
        /// On a non-human army's brain, once: from `InitializeArmyAI`, or
        /// after `OnCreateArmyBrain` when the script never called that.
        OnCreateAI(plans: Option<String>);
        /// On a human army's brain, right after `OnCreateArmyBrain`.
        OnCreateHuman(plans: Option<String>);
        /// The army's intel on a unit changed: its blip, the kind of intel
        /// (`LOSNow`, `Radar`, ...) and whether it now has it.
        OnIntelChange(blip: Obj<moho::Blip>, recon_type: &str, on: bool);
        OnStatsTrigger(name: String);
        OnTransportFull();
        OnUnitCapLimitReached();
        OnSpawnPreBuiltUnits();
        OnFailedUnitTransfer();
        OnPlayBusyStagingPlatformsVO();
        OnPlayNoStagingPlatformsVO();
    }

    /// Callbacks on script task objects (`CUnitScriptTask`).
    moho::ScriptTask {
        OnCreate(order: Option<LuaTable>);
        OnDestroy();
        /// Run when the task is due: the status it returns ends the task
        /// (done, or abort), runs it again at once, or waits that many
        /// ticks. nil or a missing method is done; an error aborts.
        TaskTick() -> Option<i64>;
    }

    /// Globals of FAF's sim scripts that the engine calls.
    global(sim) SimGlobals {
        /// Once at session start, after the launch's scenario and armies are
        /// set up and before the map's props and the army brains are made.
        #[lua(required)]
        SetupSession();
        /// For each army as its brain is created (an instance of
        /// `/lua/aibrain.lua`'s `AIBrain`), before the brain's
        /// `OnCreateHuman` / `OnCreateAI`.
        #[lua(required)]
        OnCreateArmyBrain(index: u32, brain: Obj<moho::AIBrain>, name: String, nickname: String);
        /// Once after the army brains are created, before prebuilt units and
        /// any `--script` file.
        #[lua(required)]
        BeginSession();
        /// With the `PrebuiltUnits` option on, after `BeginSession`, once
        /// for each army that isn't civilian, in army order.
        #[lua(required)]
        InitializePrebuiltUnits(army_name: String);
        /// The focus army changed (1-based, -1 for an observer). An error is
        /// logged, not raised to the caller.
        NoteFocusArmyChanged(new: i32, old: i32);
        /// At the end of every beat, after the `Sync` table has been copied
        /// for the user layer.
        ResetSyncTable();
        /// The disk watch, for each changed `.bp` file. An error is logged.
        ReloadBlueprint(path: &str);
        /// Once after a save game is loaded, before its first tick (after
        /// `SimSync.lua`'s `SyncPlayableRect`): the game code re-sends what
        /// the fresh interface needs. An error is logged.
        OnPostLoad();
    }

    module(sim, "/lua/SimCallbacks.lua") SimCallbacks {
        /// For each sim callback a player's interface sent (`SimCallback`):
        /// its name, its arguments and the units of the selection sent with
        /// it, or nil. An error is logged.
        #[lua(required)]
        DoCallback(name: &str, args: LuaValue, units: Loose<Option<List<Obj<moho::Unit>>>>);
    }
}
