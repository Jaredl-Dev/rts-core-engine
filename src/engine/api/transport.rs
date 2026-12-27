//! Transports and air staging: `IssueTransportLoad` /
//! `__engine_IssueTransportReverseLoad` (tests) / `IssueTransportUnload` /
//! `IssueTransportUnloadSpecific`, the `DetachFromTransport` order, and ferry
//! routes (`IssueFerry`).
//!
//! A transport's slots are its attach bones: names containing `Attachpoint`
//! (any case), sized by the name: `Lrg` large, `Med` medium, anything else
//! small (`Attachpoint_sml_01`, `Attachpoint_Small_01`, `Left_Attachpoint03`,
//! ...). A unit of blueprint `Transport.TransportClass` 1 / 2 / 3 (1 when
//! unset) takes a free small / medium / large slot.
//!
//! Per tick, in unit id order:
//! - Loading onto an air transport (a pick-up, [`join_pickup`] /
//!   [`pick_up`]): the transport joins the load order given to its cargo
//!   and flies to the cargo, which gathers at its group's centre
//!   (movement); it comes down to its `TransportHoverHeight` over it and
//!   sets down there (`Land` layer, [`set_down`]), and the cargo standing
//!   in reach goes up the beam together:
//!   `OnStartTransportBeamUp(transport, bone)` runs, the unit holds still
//!   and rises to its slot over ~9 ticks (~0.9 s, cosine-eased), then it is
//!   attached at the reserved slot, `transport:OnTransportAttach(bone,
//!   unit)` runs (FAF's handler calls `unit:OnAttachedToTransport`), and
//!   the order ends, the cargo still in the `Land` layer. The next tick
//!   the transport lifts off, it and its cargo going `Air` together
//!   ([`lift_off`]). No fitting slot: the order ends unloaded.
//! - Loading otherwise (a carrier, an air staging platform, a ferrying
//!   transport at its beacon, a transport that has left the load order for
//!   another): a unit whose current order is `TransportLoadUnits` on a live
//!   transport goes to it (movement); once within reach (XZ) it boards the
//!   same way, each boarder on its own rise.
//! - Reverse loading: a transport ordered onto a unit
//!   (`TransportReverseLoadUnits`: right-clicking a unit with a transport
//!   selected) flies out to it (movement) and the unit boards the same way
//!   once the transport is in reach (the passenger holds no order of its
//!   own, so the beam-up refusal read off its load order doesn't apply).
//! - Unloading: a transport whose current order is `TransportUnloadUnits`
//!   flies to the free ground nearest the point ([`crate::engine::sim::landing`]:
//!   ashore for one in deep water) at its `Elevation` and comes down to its
//!   `TransportHoverHeight` over it (movement); there, each passenger (id
//!   order) is let go, `transport:OnTransportDetach(bone, unit)` runs, and
//!   it falls to the ground under its slot ([`detach`]); the order ends. `TransportUnloadSpecificUnits` unloads only cargo
//!   in the command's category (`IssueTransportUnloadSpecific`), and of
//!   that, the cargo sharing the order when any does (picked in FAF's
//!   construction panel: [`to_unload`]); picked cargo holds the order
//!   aboard until it's let off. With
//!   nothing aboard (of that category) the order ends at once; a submerged
//!   `SurfacingSub` surfaces before it sets off (moho's `CUnitUnloadUnits`).
//! - Detaching: a passenger ordered out (`DetachFromTransport`) leaves the
//!   transport at once and falls, its order done. Script's
//!   `Entity:DetachFrom` on cargo lets it fall too ([`script_detach`]): FAF
//!   detaches a unit killed aboard that way, so a killed transport's cargo
//!   (which FAF kills first) comes off it, falls and gets `OnImpact`. Live
//!   cargo let go so hears no transport callbacks, and with `skipBallistic`
//!   stays in the air.
//! - Ferrying: a transport on a ferry route reads `Ferrying` and loops it
//!   for as long as the order stands: to the beacon, picking up the units
//!   waiting there, out along the route, unloading at its end, and back
//!   ([`crate::engine::api::ferry`]). As a transport starts a ferry order, moho's ferry task
//!   (`CUnitFerryTask`, MohoEngine.dll 0x101f8b20) puts the route's beacon
//!   there: the order's own if it has one, else (`AI.BeaconName`) a new one
//!   for its army at the order's point, and `OnFerryPointSet` runs; the
//!   beacon goes with the order ([`ferry_tasks`]).
//! - Air staging: an aircraft attached to an `AIRSTAGINGPLATFORM` refuels at
//!   `FuelRechargeRate` seconds of flight per second x the platform's
//!   `RefuelingMultiplier`, and while damaged is repaired
//!   `RefuelingRepairAmount` a second for `RepairConsumeEnergy` /
//!   `RepairConsumeMass` a tick (`OnStartRefueling` when that begins,
//!   `OnGotFuel` once it has fuel again); refuelled and repaired it leaves by
//!   itself, and an aircraft waiting for the slot comes down (FAF's AI docks
//!   with `IssueTransportLoad({plane}, platform)`).
//!
//! Carriers (`Transport.StorageSlots` > 0: Atlantis, Keefer, Czar, ...)
//! take units inside instead of onto attach points, one slot each: the unit
//! rides attached, undrawn, untargetable and without collision, and hears
//! `OnAddToStorage(carrier)`; an unload order (or the carrier's death)
//! releases everything with `OnRemoveFromStorage(carrier)` (a dying
//! carrier's cargo dies with it: [`kill_cargo`], or FAF's `KillCargo` first), each through the
//! carrier's next launch point: aircraft take the bone's transform and fly
//! off along it at `MaxAirspeed`. A carrier that is also air staging
//! (Atlantis, CZAR, carriers) refuels what it holds, keeps it aboard when
//! it's given another order (the order waits in its queue), and unloads
//! without moving: its aircraft are sent to guard the point and leave one
//! every second tick (moho's `CUnitCarrierLaunch`, timings measured in the
//! real game: `dev/probes/maps/probe_launch`). A submerged `SurfacingSub` carrier (Atlantis)
//! surfaces once every unit of a load order onto it is on that order, and
//! takes them in only once it's up (moho's `CUnitCarrierRetrieve`).
//!
//! Load sequence callbacks: a transport that units are ordered aboard is
//! `TransportLoading` and gets `OnTransportOrdered` + `OnStartTransportLoading`;
//! when no load orders for it remain, `OnTransportAborted` (if nobody boarded)
//! and `OnStopTransportLoading`. Each boarding unit gets
//! `OnStartTransportBeamUp(transport, bone)`, then the attach, then
//! `OnStopTransportBeamUp`. No room: the transport's brain hears
//! `OnTransportFull`. Air staging platforms (docking) skip all of these: an
//! aircraft one has no room for waits in the air ([`PadSlots`]). Aircraft
//! low on fuel or hurt go to one by themselves from a patrol, an aggressive
//! move or a guard ([`send_to_pads`]).
//!
//! From the real game (dev/probes probe_mov_air TR1..TR3,
//! probe_ai_transport): the transport flying to its cargo and the cargo
//! attaching together, the flight heights, the cargo's fall and the
//! callbacks of a killed transport's cargo. Inferred, not verified: the
//! reach rule, where each unit of the cargo waits (the real game gives each
//! a spot under the transport; ours lets the group settle round its
//! centre), slot sizes from bone names without adjacent-slot blocking, and
//! unloading all passengers at once (the engine detaches everything in one
//! call: `TransportDetachAllUnits` 0x101d3d00 loops the attached set with
//! no pacing counter).

use std::collections::BTreeMap;

use mlua::prelude::*;

use crate::engine::api::entity::{self, object};
use crate::engine::api::callbacks::{AIBrainCallbacks, UnitCallbacks};
use crate::engine::api::moho;
use crate::lua_api::{Obj, lua_method};
use crate::engine::sim::command::{CommandKind, CommandTarget, Commands};
use crate::engine::sim::entity::{Attachment, EntityId};
use crate::engine::sim::math::{Fx, FxVec3};
use crate::engine::sim::unit_state::UnitStates;

/// A carrier's `Transport.StorageSlots` (0: not a carrier).
pub(crate) fn storage_slots(lua: &Lua, transport: EntityId) -> u32 {
    let bp_id = entity::world(lua).get(transport).map(|e| e.cold.blueprint_id.clone()).unwrap_or_default();
    entity::blueprint_table(lua, crate::engine::api::blueprints::BlueprintKind::Unit, &bp_id)
        .ok()
        .and_then(|bp| bp.get::<Option<LuaTable>>("Transport").ok().flatten())
        .and_then(|t| t.get::<Option<f64>>("StorageSlots").ok().flatten())
        .map_or(0, |n| n.max(0.0) as u32)
}

/// Units stored in `carrier`, id order.
pub(crate) fn stored_units(lua: &Lua, carrier: EntityId) -> Vec<EntityId> {
    let w = entity::world(lua);
    let mut ids = w.attached_to(carrier);
    ids.retain(|&id| w.get(id).is_some_and(|e| !e.destroyed && e.unit.as_deref().is_some_and(|u| u.stored_in == Some(carrier))));
    ids
}

/// Puts `unit` inside `carrier`.
fn store(lua: &Lua, carrier: EntityId, unit: EntityId) -> LuaResult<()> {
    {
        let mut w = entity::world(lua);
        w.attach(unit, Attachment { parent: carrier, parent_bone: None, self_bone: None });
        w.set_collision_override(unit, Some(crate::engine::sim::entity::CollisionShape::None));
        if let Some(u) = w.get_mut(unit).and_then(|e| e.unit.as_deref_mut()) {
            u.stored_in = Some(carrier);
            u.do_not_target = true;
        }
    }
    set_state(lua, unit, "Attached", true);
    if let Some(mut loading) = lua.app_data_mut::<Loading>()
        && let Some(n) = loading.0.get_mut(&carrier) {
        *n += 1;
    }
    if let (Some(c), Some(u)) = (object(lua, carrier)?, object(lua, unit)?) {
        UnitCallbacks::on_add_to_storage(lua, &u, "unit", Obj::new(c))?;
    }
    Ok(())
}

/// Lets `unit` out of `carrier` through the carrier's next launch point
/// (moho's `CAiTransportImpl::TransportRemoveFromStorage`: the callback,
/// the detach, then the launch bone's transform, [`launch_pose`]). An
/// aircraft takes the bone's position and orientation and is flying along
/// its nose at `Air.MaxAirspeed` (`CUnitCarrierLaunch` 298-323; the real
/// game's interceptors leave the Atlantis at the bone, facing along it, and
/// cover 1.44 the first tick: probe_launch), so it leaves by the deck, not
/// the hull centre;
/// anything else is put on the surface under the point. No launch bones:
/// where the carrier is.
fn release(lua: &Lua, carrier: EntityId, unit: EntityId) -> LuaResult<()> {
    end_service(lua, unit);
    let air = {
        let mut w = entity::world(lua);
        let Some(e) = w.get_mut(unit) else { return Ok(()) };
        e.attachment = None;
        let air = e.unit.as_deref().is_some_and(|u| u.motion_params.kind == crate::engine::sim::movement::MotionKind::Air);
        if let Some(u) = e.unit.as_deref_mut() {
            u.stored_in = None;
            u.do_not_target = false;
        }
        w.set_collision_override(unit, None);
        air
    };
    set_state(lua, unit, "Attached", false);
    set_state(lua, unit, "Refueling", false);
    if let (Some(c), Some(u)) = (object(lua, carrier)?, object(lua, unit)?) {
        UnitCallbacks::on_remove_from_storage(lua, &u, "unit", Obj::new(c))?;
    }
    if entity::world(lua).get(unit).is_none_or(|e| e.destroyed) {
        return Ok(());
    }
    let pose = launch_pose(lua, carrier);
    if air {
        if let Some((p, q)) = pose {
            let mut w = entity::world(lua);
            w.set_transform(unit, p, q);
            if let Some(u) = w.get_mut(unit).and_then(|e| e.unit.as_deref_mut()) {
                let m = &mut u.motion_state;
                m.speed = u.motion_params.max_speed;
                m.course = None;
                m.heading = None;
                m.climb = Fx::ZERO;
                m.horz = crate::engine::sim::movement::HorzState::TopSpeed;
            }
        }
        crate::engine::api::movement::set_layer(lua, unit, crate::engine::sim::layer::Layer::Air)?;
    } else {
        let p = match pose {
            Some((p, _)) => p,
            None => match entity::world(lua).get(unit) {
                Some(e) => e.position(),
                None => return Ok(()),
            },
        };
        let y = lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().map_or(p.y, |t| t.surface_at(p.x, p.z));
        entity::world(lua).set_position(unit, FxVec3 { y, ..p });
    }
    Ok(())
}

/// The carrier's next launch point, world position and orientation (moho's
/// `TransportRemoveFromStorage`, `SetUpAttachPoints` for the lists): its
/// bones named `Launchpoint` (any case), else its attach points, in
/// skeleton order; the index (`mLaunchAttachIndex`) advances before use and
/// wraps, so the first launch takes the second point. `None`: no such
/// bones. As posed (the Atlantis' doors open on its deck).
///
/// Moho's generic list holds the attach points of class up to
/// `Transport.ClassGenericUpTo`; every stock carrier's are plain
/// (`AttachpointNN`, class 1, and `ClassGenericUpTo` >= 2), so all of them.
fn launch_pose(lua: &Lua, carrier: EntityId) -> Option<(FxVec3, crate::engine::sim::math::FxQuat)> {
    let mut w = entity::world(lua);
    let e = w.get(carrier)?;
    let bones = &e.cold.skeleton.as_ref()?.bones;
    let mut points: Vec<u32> = bones.iter().enumerate().filter(|(_, b)| b.name.to_ascii_lowercase().contains("launchpoint")).map(|(i, _)| i as u32).collect();
    if points.is_empty() {
        points = bones.iter().enumerate().filter(|(_, b)| slot_class(&b.name).is_some()).map(|(i, _)| i as u32).collect();
    }
    if points.is_empty() {
        return None;
    }
    let index = (e.unit.as_deref()?.launch_index + 1) % points.len() as u32;
    let bone = Some(points[index as usize]);
    let pose = {
        let manips = lua.app_data_ref::<crate::engine::sim::manipulator::Manipulators>();
        let weapons = lua.app_data_ref::<crate::engine::sim::weapon::Weapons>();
        let clips = lua.app_data_ref::<crate::engine::sim::pose::Clips>();
        crate::engine::sim::pose::bone_world(e, bone, manips.as_deref(), weapons.as_deref(), clips.as_deref())
    };
    w.get_mut(carrier)?.unit.as_deref_mut()?.launch_index = index;
    Some(pose)
}

/// Whether `unit` is a carrier that launches what it holds from where it is
/// (`AIRSTAGINGPLATFORM` and `CARRIER`: moho's `CUnitCarrierLaunch`).
fn launches(lua: &Lua, unit: EntityId) -> bool {
    entity::world(lua).get(unit).and_then(|e| e.unit.as_deref()).and_then(|u| u.staging.as_deref()).is_some_and(|s| s.carrier)
}

/// Carriers launching for an unload order (their aircraft already sent to
/// guard the point), carrier to its launch.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct CarrierLaunches(BTreeMap<EntityId, Launch>);

/// One carrier's launch ([`carrier_launch`]).
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Launch {
    /// The unload order it is for.
    command: crate::engine::sim::command::CommandId,
    /// The sim tick of its next step.
    ready_at: u64,
    /// Seen under the water: it waits a tick once up.
    submerged: bool,
    /// Empty: the order ends at `ready_at`.
    finishing: bool,
    /// The order picked units to let off (`to_unload`): only those holding
    /// this guard order (given them at the start) leave.
    #[serde(default)]
    only: Option<crate::engine::sim::command::CommandId>,
}

/// Transports being loaded, with how many units have boarded since.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Loading(BTreeMap<EntityId, u32>);

/// Units rising into a transport on the beam: passenger to its beam state.
/// Moho lifts each boarder over ~9 ticks (~0.9 s, cosine-eased) between
/// `OnStartTransportBeamUp` and the attach (`CUnitCallTransport` 0x101eb661:
/// countdown 10.0 to <= 1.0 at 1.0 a tick); each unit runs its own rise
/// concurrently, so boarding overlaps with no inter-unit interval. The bone
/// is reserved from beam start (moho's `ReserveBone`), so a second boarder
/// picks another slot instead of racing for the same one.
#[derive(serde::Serialize, serde::Deserialize)]
#[derive(Default)]
pub struct Beaming(BTreeMap<EntityId, Beam>);

impl Beaming {
    /// `unit` is rising into a transport (its slot already reserved).
    pub(crate) fn contains(&self, unit: EntityId) -> bool {
        self.0.contains_key(&unit)
    }
}

/// One unit's rise into a transport.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Beam {
    /// The transport rising to.
    transport: EntityId,
    /// The reserved slot.
    bone: u32,
    /// Ticks of rise left.
    left: u32,
}


/// Ticks a unit spends on the beam before attaching (moho 0x101eb661).
const BEAM_TICKS: u32 = 9;

/// An aircraft's slot on an air staging pad: where and which way it comes
/// down.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct PadSlot {
    pub(crate) pad: EntityId,
    pub(crate) bone: u32,
    /// The centre of the map cell its attach point is in, at the point's
    /// height. The real game's planes settle there, not on the point (fitted
    /// within 0.05 on all four slots of a UEF pad, dev/probes
    /// probe_padqueue), and the attach moves them the rest.
    pub(crate) at: FxVec3,
    /// The attach point's heading: they turn to it on the way down.
    pub(crate) facing: Fx,
}

/// Aircraft with a slot on the air staging pad they're ordered onto, not
/// docked yet: aircraft to its slot. Only these come down
/// (`sim::movement`); one the pad has no room for keeps its order and waits
/// in the air by the pad until a slot is free. Moho's
/// `CUnitRefuel` (MohoEngine.dll 0x1020b560, the task of a load or dock
/// order onto a pad: 0x101f4e9f) does so: while `TransportAssignSlot` finds
/// it none (state 0, 0x1020bb4d) it heads for the pad and asks again every
/// 10 ticks, for as long as the pad stands.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct PadSlots(BTreeMap<EntityId, PadSlot>);

impl PadSlots {
    /// The slots, for movement (`sim::movement::Env::pad_slots`).
    pub(crate) fn map(&self) -> &BTreeMap<EntityId, PadSlot> {
        &self.0
    }
}

/// Aircraft on their way to an air staging pad, or in one that is a
/// carrier, that no order sent ([`send_to_pads`]), and their trip.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct PadTrips(BTreeMap<EntityId, PadTrip>);

/// One aircraft's trip to a pad.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct PadTrip {
    pad: EntityId,
    /// The load order put ahead of the unit's own.
    command: crate::engine::sim::command::CommandId,
}

/// Whether `command` is `unit`'s trip to a pad it went on by itself.
pub(crate) fn on_pad_trip(lua: &Lua, unit: EntityId, command: crate::engine::sim::command::CommandId) -> bool {
    lua.app_data_ref::<PadTrips>().is_some_and(|t| t.0.get(&unit).is_some_and(|t| t.command == command))
}

/// Ticks between a waiting aircraft asking a full pad again.
const PAD_ASK_TICKS: u64 = 5;

/// Air transports picking cargo up ([`pick_up`]): transport to its state.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Pickups(BTreeMap<EntityId, Pickup>);

/// One transport's pick-up.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Pickup {
    /// The load order it is for.
    command: crate::engine::sim::command::CommandId,
    /// Ticks in a row it has hovered in place with all the cargo left
    /// standing out of its reach.
    stalled: u32,
}

/// How long a transport in place waits on cargo that has stopped out of its
/// reach (it can't get to the gather point) before going to it.
const STALL_TICKS: u32 = 10;

pub fn register(lua: &Lua) -> LuaResult<()> {
    lua.set_app_data(Loading::default());
    lua.set_app_data(Beaming::default());
    lua.set_app_data(Pickups::default());
    lua.set_app_data(PadSlots::default());
    lua.set_app_data(PadTrips::default());
    lua.set_app_data(FerryTasks::default());
    crate::engine::api::ferry::register(lua);
    lua.set_app_data(CarrierLaunches::default());
    lua_method!(lua, moho::Unit,
        /// Lets everything off: passengers and docked aircraft are detached
        /// (`OnTransportDetach`), stored units released (`OnRemoveFromStorage`).
        /// FAF's air staging calls it as it dies so docked aircraft aren't stuck.
        /// With `destroySomeUnits`, they die with it instead, as when it's killed.
        TransportDetachAllUnits = |lua, (this, destroy_some): (Obj<moho::Unit>, Option<bool>)| {
        let transport = entity::entity_id(&this)?;
        if destroy_some == Some(true) {
            return kill_cargo(lua, transport);
        }
        for unit in stored_units(lua, transport) {
            release(lua, transport, unit)?;
        }
        for unit in passengers(lua, transport) {
            detach(lua, transport, unit)?;
        }
        Ok(())
    })?;
    lua_method!(lua, moho::Unit,
        /// The beacon of the ferry route this unit has queued first (its first
        /// order's focus unit, MohoEngine.dll 0x10287f40), or nil.
        GetTransportFerryBeacon = |lua, this: Obj<moho::Unit>| {
        let unit = entity::entity_id(&this)?;
        // (Its route's beacon, with a leg queued ahead of the ferry order.)
        let beacon = lua.app_data_ref::<Commands>().and_then(|c| c.queue(unit).find(|cmd| cmd.kind == CommandKind::Ferry)?.focus);
        match beacon {
            Some(b) => Ok(object(lua, b)?.map(Obj::<moho::Unit>::new)),
            None => Ok(None),
        }
    })?;
    lua_method!(lua, moho::Unit,
        /// Whether this carrier has a free storage slot.
        TransportHasAvailableStorage = |lua, this: Obj<moho::Unit>| {
        let carrier = entity::entity_id(&this)?;
        Ok((stored_units(lua, carrier).len() as u32) < storage_slots(lua, carrier))
    })?;
    lua_method!(lua, moho::Unit,
        /// Puts `unit` inside this carrier (FAF's carriers store what they build);
        /// nothing happens when it is full or already holds it.
        AddUnitToStorage = |lua, (this, unit): (Obj<moho::Unit>, Obj<moho::Unit>)| {
        let (carrier, unit) = (entity::entity_id(&this)?, entity::entity_id(&unit)?);
        let stored = stored_units(lua, carrier);
        if stored.contains(&unit) || stored.len() as u32 >= storage_slots(lua, carrier) {
            return Ok(());
        }
        store(lua, carrier, unit)
    })?;
    Ok(())
}

/// Slot size of an attach bone name, if it is one (1 small, 2 medium, 3
/// large, 4 super). Moho's `SetUpAttachPoints` (0x101d11d0) tries
/// `Attachpoint_Spr`, `Attachpoint_Lrg`, `Attachpoint_Med`, then plain
/// `Attachpoint`, in that order.
pub fn slot_class(bone: &str) -> Option<u8> {
    let b = bone.to_ascii_lowercase();
    if !b.contains("attachpoint") {
        return None;
    }
    Some(if b.contains("spr") { 4 } else if b.contains("lrg") { 3 } else if b.contains("med") { 2 } else { 1 })
}

/// `transport`'s attach layout ([`crate::engine::sim::carry::Layout`]): its
/// attach bones in bone order with their rest positions, `ClassGenericUpTo`
/// and `ClassNAttachSize` (moho's defaults 2 / 6 / 1 when unset, blueprint
/// constructor 0x1010e1d0).
pub(crate) fn layout(lua: &Lua, transport: EntityId) -> crate::engine::sim::carry::Layout {
    use crate::engine::sim::carry::{AttachPoint, Layout};
    let bp_id = entity::world(lua).get(transport).map(|e| e.cold.blueprint_id.clone()).unwrap_or_default();
    let bp = entity::blueprint_table(lua, crate::engine::api::blueprints::BlueprintKind::Unit, &bp_id).ok().and_then(|bp| bp.get::<Option<LuaTable>>("Transport").ok().flatten());
    let field = |name: &str, default: f64| bp.as_ref().and_then(|t| t.get::<Option<f64>>(name).ok().flatten()).unwrap_or(default).clamp(0.0, 255.0);
    let w = entity::world(lua);
    let points = w
        .get(transport)
        .and_then(|t| t.cold.skeleton.as_ref())
        .map(|sk| {
            sk.bones
                .iter()
                .enumerate()
                .filter_map(|(i, b)| Some(AttachPoint { bone: i as u32, class: slot_class(&b.name)?, at: sk.model.get(i).map_or(FxVec3::default(), |m| m.0) }))
                .collect()
        })
        .unwrap_or_default();
    Layout { points, generic_up_to: field("ClassGenericUpTo", 0.0) as u8, attach_size: [field("Class2AttachSize", 2.0) as u32, field("Class3AttachSize", 6.0) as u32, field("Class4AttachSize", 1.0) as u32] }
}

/// The attach bones `transport` has taken: those each passenger holds (its
/// point and the small points it blocks) and those reserved by units
/// rising to it on the beam (moho's `ReserveBone`, from the slot's
/// assignment to the detach).
pub(crate) fn reserved(lua: &Lua, transport: EntityId, layout: &crate::engine::sim::carry::Layout) -> Vec<u32> {
    let mut held: Vec<(EntityId, u32)> = {
        let w = entity::world(lua);
        w.attached_to(transport).into_iter().filter_map(|id| w.get(id)).filter(|e| !e.destroyed).filter_map(|e| Some((e.id, e.attachment?.parent_bone?))).collect()
    };
    if let Some(b) = lua.app_data_ref::<Beaming>() {
        held.extend(b.0.iter().filter(|(_, beam)| beam.transport == transport).map(|(&u, beam)| (u, beam.bone)));
    }
    if let Some(p) = lua.app_data_ref::<PadSlots>() {
        held.extend(p.0.iter().filter(|(_, slot)| slot.pad == transport).map(|(&u, slot)| (u, slot.bone)));
    }
    held.into_iter().flat_map(|(unit, bone)| layout.held_by(class_of(lua, unit), bone)).collect()
}

/// The attach bone `unit` would take on `transport` now, if there's room
/// ([`crate::engine::sim::carry::Layout::assign`]).
pub(crate) fn assign_slot(lua: &Lua, transport: EntityId, unit: EntityId) -> Option<u32> {
    let layout = layout(lua, transport);
    let taken = reserved(lua, transport, &layout);
    layout.assign(class_of(lua, unit), &taken).map(|(bone, _)| bone)
}

/// A unit's transport class (blueprint `Transport.TransportClass`, 1 when
/// unset; not clamped: classes past 4 fit nowhere).
pub(crate) fn class_of(lua: &Lua, unit: EntityId) -> u8 {
    entity::world(lua).get(unit).and_then(|e| e.unit.as_deref()).map_or(1, |u| u.transport_class)
}

/// `unit` and `transport` as the shared carry rule sees them
/// ([`crate::engine::sim::carry`]).
pub(crate) fn carry_sides(lua: &Lua, unit: EntityId, transport: EntityId) -> (crate::engine::sim::carry::Passenger, crate::engine::sim::carry::Carrier) {
    let w = entity::world(lua);
    carry_sides_in(lua, &w, unit, transport)
}

/// [`carry_sides`] with the world already borrowed.
pub(crate) fn carry_sides_in(lua: &Lua, w: &crate::engine::sim::entity::EntityWorld, unit: EntityId, transport: EntityId) -> (crate::engine::sim::carry::Passenger, crate::engine::sim::carry::Carrier) {
    use crate::engine::sim::carry::{Carrier, Passenger};
    use crate::engine::sim::movement::MotionKind;
    let bp_id = w.get(transport).map(|e| e.cold.blueprint_id.as_str()).unwrap_or_default();
    let transport_bp = entity::blueprint_table(lua, crate::engine::api::blueprints::BlueprintKind::Unit, bp_id)
        .ok()
        .and_then(|bp| bp.get::<Option<LuaTable>>("Transport").ok().flatten());
    let field = |name: &str| transport_bp.as_ref().and_then(|t| t.get::<Option<f64>>(name).ok().flatten());
    let storage = field("StorageSlots").is_some_and(|n| n > 0.0);
    let generic_up_to = field("ClassGenericUpTo").map_or(0, |n| n.clamp(0.0, 255.0) as u8);
    let domain = crate::engine::api::categories::domain(lua).ok();
    let is = |id: EntityId, name: &str| {
        let index = w.get(id).and_then(|e| e.category_index);
        domain.as_ref().and_then(|d| d.named.get(name)).zip(index).is_some_and(|(s, i)| s.contains(i))
    };
    let motion = w.get(unit).and_then(|e| e.unit.as_deref()).map(|u| u.motion_params.kind);
    let passenger = Passenger {
        mobile: motion.is_some_and(|k| k != MotionKind::None),
        air: motion == Some(MotionKind::Air),
        commander: is(unit, "COMMAND"),
        class: w.get(unit).and_then(|e| e.unit.as_deref()).map_or(1, |u| u.transport_class),
    };
    let slot_classes = w
        .get(transport)
        .and_then(|t| t.cold.skeleton.as_ref())
        .map_or(0, |sk| sk.bones.iter().filter_map(|b| slot_class(&b.name)).fold(0u8, |acc, c| acc | 1 << (c - 1)));
    let transport_caps = w.get(transport).and_then(|e| e.unit.as_deref()).is_some_and(|u| u.blueprint_command_caps & 0x100 != 0);
    let carrier = Carrier {
        transport: transport_caps || is(transport, "PODSTAGINGPLATFORM"),
        staging: is(transport, "AIRSTAGINGPLATFORM"), carries_commander: is(transport, "CANTRANSPORTCOMMANDER"), slot_classes, generic_up_to, storage };
    (passenger, carrier)
}

/// `transport` has a free slot `unit` fits (`TransportHasSpaceFor`).
pub fn has_space_for(lua: &Lua, transport: EntityId, unit: EntityId) -> bool {
    assign_slot(lua, transport, unit).is_some()
}

pub(crate) fn set_state(lua: &Lua, unit: EntityId, name: &str, on: bool) {
    if let Some(u) = entity::world(lua).get_mut(unit).and_then(|e| e.unit.as_deref_mut()) {
        u.states.set(UnitStates::index(name).expect("unit state"), on);
    }
}

fn pop(lua: &Lua, unit: EntityId) {
    if let Some(mut c) = lua.app_data_mut::<Commands>() {
        c.pop_front(unit);
    }
}

fn xz_dist2(a: FxVec3, b: FxVec3) -> Fx {
    let (dx, dz) = (a.x - b.x, a.z - b.z);
    dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz))
}

/// How close (XZ) a unit must get to board: both radii plus a margin.
pub fn reach(lua: &Lua, transport: EntityId, unit: EntityId) -> Fx {
    let w = entity::world(lua);
    let r = |id| w.get(id).and_then(|e| e.unit.as_deref()).map_or(Fx::ONE, |u| u.radius);
    r(transport) + r(unit) + Fx::from_num(3)
}

fn is_staging(lua: &Lua, unit: EntityId) -> bool {
    let index = entity::world(lua).get(unit).and_then(|e| e.category_index);
    match (crate::engine::api::categories::domain(lua).ok(), index) {
        (Some(d), Some(i)) => d.named.get("AIRSTAGINGPLATFORM").is_some_and(|s| s.contains(i)),
        _ => false,
    }
}

/// Attaches `unit` to `transport` at `bone` and runs the callbacks.
/// Transported cargo (`hang`) hangs by its own `AttachPoint` bone (the
/// unit's origin without one; an aircraft's root bone) at the transport's
/// bone, facing as that bone does, as moho's `AttachUnitToBone`
/// (0x101d1a30) attaches the bone `GetBestAttachPoint` (0x101d1960) finds:
/// the real game's T1 tanks sit 0.36 under the bone (their `AttachPoint`'s
/// height) and face out to the side on a T1 transport's small points, a T3
/// bot 1.29 under, facing forward (dev/probes probe_transportslots).
/// Air-staging docks keep `hang` false so aircraft sit on the pad; carrier
/// storage never reaches here.
fn attach(lua: &Lua, transport: EntityId, unit: EntityId, bone: u32, hang: bool) -> LuaResult<()> {
    // Docked on a pad it faces as its attach point does (a UEF pad's four
    // small ones each a quarter turn on from the last, dev/probes
    // probe_padqueue).
    let faces = hang || is_staging(lua, transport);
    {
        let manips = lua.app_data_ref::<crate::engine::sim::manipulator::Manipulators>();
        let weapons = lua.app_data_ref::<crate::engine::sim::weapon::Weapons>();
        let clips = lua.app_data_ref::<crate::engine::sim::pose::Clips>();
        let mut w = entity::world(lua);
        let self_bone = if hang { w.get(unit).and_then(hang_bone) } else { None };
        w.attach(unit, Attachment { parent: transport, parent_bone: Some(bone), self_bone });
        w.set_parent_offset(unit, FxVec3::default());
        // Placed by its bones as posed (as each tick after places it), so
        // a bot already folding doesn't jump on the next tick.
        w.set_bone_facing_posed(unit, faces, |p, b| manips.as_deref().is_some_and(|m| m.of(p.id).next().is_some()).then(|| crate::engine::sim::pose::bone_world(p, Some(b), manips.as_deref(), weapons.as_deref(), clips.as_deref())));
    }
    set_state(lua, unit, "Attached", true);
    // Down (on a pad, or picked up): no longer coming down.
    set_state(lua, unit, "MovingDown", false);
    // Passengers take the transport's layer: `Land` on one set down over
    // them to load (the real game's cargo attaches in `Land` and goes `Air`
    // with the transport as it lifts off, [`lift_off`]), `Air` on one
    // hovering (FAF's drop logic waits for the change back on landing).
    if !is_staging(lua, transport) {
        let layer = entity::world(lua).get(transport).and_then(|e| e.unit.as_deref()).map_or(crate::engine::sim::layer::Layer::Air, |u| u.layer);
        crate::engine::api::movement::set_layer(lua, unit, layer)?;
    }
    if is_staging(lua, transport) {
        set_state(lua, unit, "Refueling", true);
        // Docked, it's at rest (the real game's docked interceptor reads
        // `GetVelocity` 0; ours kept its flight speed).
        if let Some(u) = entity::world(lua).get_mut(unit).and_then(|e| e.unit.as_deref_mut()) {
            u.motion_state.speed = Fx::ZERO;
            u.motion_state.climb = Fx::ZERO;
        }
    }
    let name = bone_name(lua, transport, bone);
    if let (Some(t), Some(u)) = (object(lua, transport)?, object(lua, unit)?) {
        UnitCallbacks::on_transport_attach(lua, &t, "unit", name, Obj::new(u))?;
    }
    Ok(())
}

/// An aircraft leaving air staging: its service stops and its repair
/// request is dropped (moho, once it's airborne again).
fn end_service(lua: &Lua, unit: EntityId) {
    let request = entity::world(lua).get_mut(unit).and_then(|e| e.unit.as_deref_mut()).and_then(|u| {
        u.refueling = false;
        u.staging_repair.take()
    });
    if let (Some(id), Some(mut events)) = (request, lua.app_data_mut::<crate::engine::sim::economy::EconomyEvents>()) {
        events.remove(id);
    }
}

fn bone_name(lua: &Lua, entity: EntityId, bone: u32) -> String {
    entity::world(lua).get(entity).and_then(|e| e.cold.skeleton.as_ref().and_then(|s| s.bones.get(bone as usize).map(|b| b.name.clone()))).unwrap_or_default()
}

/// Detaches `unit` from `transport` and runs the callbacks. An aircraft
/// leaves a platform at its height and flies off. Anything else let go
/// above the surface falls to it with the velocity the transport had
/// (`movement::start_cargo_fall`), keeping the `Air` layer it rode in until
/// it lands; on the surface already, it is set down at once and takes the
/// layer of where it stands (after the detach callbacks, which expect the
/// unit still airborne).
fn detach(lua: &Lua, transport: EntityId, unit: EntityId) -> LuaResult<()> {
    detach_notified(lua, transport, unit, true)
}

/// [`detach`], with the transport callbacks (`OnTransportDetach`, and
/// FAF's `OnDetachedFromTransport` from it) only when `notify`.
fn detach_notified(lua: &Lua, transport: EntityId, unit: EntityId, notify: bool) -> LuaResult<()> {
    end_service(lua, unit);
    let (bone, drop) = {
        let mut w = entity::world(lua);
        let carried = w.get(transport).filter(|t| !t.destroyed).map_or(FxVec3::default(), |t| crate::engine::sim::movement::flight_velocity(t, None));
        let Some(e) = w.get_mut(unit) else { return Ok(()) };
        let bone = e.attachment.and_then(|a| a.parent_bone);
        e.attachment = None;
        // Off a pad, that's no longer where it is landing (idle, it looks
        // for a free spot instead of settling under the pad).
        if let Some(u) = e.unit.as_deref_mut() {
            (u.motion_state.landing, u.motion_state.hold, u.motion_state.idle_since) = (None, None, None);
        }
        let p = e.position();
        let air = e.unit.as_deref().is_some_and(|u| u.motion_params.kind == crate::engine::sim::movement::MotionKind::Air);
        drop(w);
        let y = lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().map_or(p.y, |t| t.surface_at(p.x, p.z));
        let falls = !air && p.y - y > Fx::from_num(0.1);
        if !air && !falls {
            entity::world(lua).set_position(unit, FxVec3 { y, ..p });
        }
        (bone, falls.then_some(carried))
    };
    set_state(lua, unit, "Attached", false);
    set_state(lua, unit, "Refueling", false);
    let name = bone.map(|b| bone_name(lua, transport, b)).unwrap_or_default();
    if notify && let (Some(t), Some(u)) = (object(lua, transport)?, object(lua, unit)?) {
        UnitCallbacks::on_transport_detach(lua, &t, "unit", name, Obj::new(u))?;
    }
    if let Some(velocity) = drop {
        if entity::world(lua).get(unit).is_some_and(|e| !e.destroyed && e.attachment.is_none()) {
            crate::engine::api::movement::start_cargo_fall(lua, unit, velocity);
        }
        return Ok(());
    }
    let (kind, offset, p) = match entity::world(lua).get(unit) {
        Some(e) => (e.unit.as_deref().map(|u| u.motion_params.kind).unwrap_or_default(), e.unit.as_deref().map_or(Fx::ZERO, |u| u.motion_params.layer_change_offset), e.position()),
        None => return Ok(()),
    };
    let wet = lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().is_some_and(|t| t.water_surface.is_some_and(|w| crate::engine::sim::layer::wet(kind, t.height_at(p.x, p.z), w, offset)));
    crate::engine::api::movement::set_layer(lua, unit, crate::engine::sim::layer::Layer::for_motion(kind, wet))?;
    Ok(())
}

/// The transport `unit` rides as cargo on one of its attach points: not a
/// unit stored inside a carrier, on a factory's build bone, or on any
/// other `AttachBoneTo` parent.
fn carried_by(lua: &Lua, unit: EntityId) -> Option<EntityId> {
    on_attach_point(&entity::world(lua), unit)
}

/// [`carried_by`] with the world in hand.
fn on_attach_point(w: &crate::engine::sim::entity::EntityWorld, unit: EntityId) -> Option<EntityId> {
    let e = w.get(unit)?;
    let a = e.attachment?;
    if e.unit.as_deref()?.stored_in.is_some() {
        return None;
    }
    let parent = w.get(a.parent).filter(|p| !p.destroyed)?;
    let carries = parent.unit.as_deref()?.blueprint_command_caps & 0x100 != 0 || parent.unit.as_deref()?.staging.is_some();
    let slot = parent.cold.skeleton.as_ref()?.bones.get(a.parent_bone? as usize).is_some_and(|b| slot_class(&b.name).is_some());
    (carries && slot).then_some(a.parent)
}

/// Moho's `Unit::GetTransportedBy` (unit +0x4b0): the transport carrying
/// `unit` on an attach point or holding it in storage. Only a transport's
/// own attach sets it (`CAiTransportImpl::TransportAttachUnit`,
/// MohoEngine.dll 0x101d3a50, and `TransportAddToStorage`, 0x101d44d2);
/// script `AttachBoneTo` / `AttachTo` (`Unit::AttachTo`, 0x1028aa80) never
/// does, so a unit on its factory's build bone isn't transported.
pub(crate) fn transported_by(w: &crate::engine::sim::entity::EntityWorld, unit: EntityId) -> Option<EntityId> {
    w.get(unit)?.unit.as_deref()?.stored_in.or_else(|| on_attach_point(w, unit))
}

/// `Entity:DetachFrom` on a transport's cargo. Nobody hears of it
/// (`probe_cargodrop2`, either form, so FAF doesn't make a live one
/// immobile; one killed over water it can't stand in, `probe_trans_death`
/// `fly-water`: the engine lets go of the rest itself, [`let_go_killed`]).
/// It falls with the transport's velocity; with `skip_ballistic` it
/// doesn't: it stays where it was let go, in the `Air` layer for good (it
/// can still move; moho's `UpdateCurrentLayer` has no way out of `Air` for
/// a ground unit): real game, `probe_cargodrop`, 600 ticks. (The real one
/// slides on 2.7 with the transport's speed: not done. Moving, it keeps its
/// height above the ground; ours walks on the ground: not done.)
/// False: not cargo, nothing done.
pub(crate) fn script_detach(lua: &Lua, unit: EntityId, skip_ballistic: bool) -> LuaResult<bool> {
    let Some(transport) = carried_by(lua, unit) else { return Ok(false) };
    detach_notified(lua, transport, unit, false)?;
    let held = skip_ballistic && lua.app_data_mut::<crate::engine::api::movement::Falling>().is_some_and(|mut f| f.0.remove(&unit).is_some());
    if held {
        // It sinks up to 8 (fitted: 7.8..8.3 in four of five real drops,
        // the fifth 4.7), never below 0.25 above the ground, and settles
        // there: not stood on the ground below.
        let mut w = entity::world(lua);
        if let Some(p) = w.get(unit).map(|e| e.position()) {
            let floor = lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().map_or(p.y, |t| t.surface_at(p.x, p.z)) + Fx::from_num(0.25);
            w.set_position(unit, FxVec3 { y: (p.y - Fx::from_num(8)).max(floor.min(p.y)), ..p });
        }
        if let Some(u) = w.get_mut(unit).and_then(|e| e.unit.as_deref_mut()) {
            u.on_ground = true;
        }
    }
    Ok(true)
}

/// A transport's real unit passengers, id order. Plain `AttachTo` children
/// are not cargo: the Fatboy's external-factory anchor `Entity` and its
/// `ZXA0003` dummy have no `OnDetachedFromTransport`.
pub(crate) fn passengers(lua: &Lua, transport: EntityId) -> Vec<EntityId> {
    let w = entity::world(lua);
    w.attached_to(transport).into_iter().filter(|&c| w.get(c).is_some_and(|e| !e.destroyed && e.unit.is_some())).collect()
}

/// Whether `unit` can't be let go where it is: its transport is in the air
/// and it can't stand on what's below (`CAiTransportImpl`'s detach,
/// MohoEngine.dll 0x101d3b38..0x101d3b86: a tank over deep water).
pub(crate) fn nowhere_to_stand(lua: &Lua, transport: EntityId, unit: EntityId) -> bool {
    use crate::engine::sim::layer::{Layer, wet};
    use crate::engine::sim::movement::MotionKind;
    let w = entity::world(lua);
    let flying = w.get(transport).and_then(|t| t.unit.as_deref()).is_some_and(|t| t.layer == Layer::Air);
    let Some((p, m)) = w.get(unit).and_then(|e| Some((e.position(), &e.unit.as_deref()?.motion_params))) else { return false };
    flying
        && m.kind == MotionKind::Land
        && lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().is_some_and(|t| t.water_surface.is_some_and(|s| wet(m.kind, t.height_at(p.x, p.z), s, m.layer_change_offset)))
}

/// A unit killed aboard a transport is let go before it hears of its death,
/// with the transport's `OnTransportDetach`, unless it has nowhere to stand
/// ([`nowhere_to_stand`]): then it stays on. Whether it was aboard.
pub(crate) fn let_go_killed(lua: &Lua, unit: EntityId) -> LuaResult<bool> {
    let transport = transported_by(&entity::world(lua), unit);
    if let Some(t) = transport
        && carried_by(lua, unit).is_some()
        && !nowhere_to_stand(lua, t, unit) {
        detach(lua, t, unit)?;
    }
    Ok(transport.is_some())
}

/// A transport's death takes its cargo with it, before its own `OnKilled`
/// (`Unit::Kill`, 0x10287b01, and `TransportDetachAllUnits(true)`:
/// MohoEngine.dll 0x101d3d00): what's stored inside is destroyed (its script
/// hears `DestroyedOnTransport`), what hangs from an attach point is killed
/// (instigator the transport, type `Damage`), but for 1 in 100 and those
/// that can't be killed, which are let go alive. FAF's own `Kill` has killed
/// a transport's cargo by now.
pub(crate) fn kill_cargo(lua: &Lua, transport: EntityId) -> LuaResult<()> {
    use crate::lua_api::shapes;
    let (stored, hung): (Vec<EntityId>, Vec<EntityId>) = {
        let w = entity::world(lua);
        let aboard = w.attached_to(transport).into_iter().filter(|&u| w.get(u).is_some_and(|e| !e.destroyed && !e.gone && !e.cold.killed) && transported_by(&w, u) == Some(transport));
        aboard.partition(|&u| w.get(u).and_then(|e| e.unit.as_deref()).is_some_and(|d| d.stored_in.is_some()))
    };
    for unit in hung {
        let lucky = lua.app_data_mut::<crate::engine::sim::rng::SimRng>().is_some_and(|mut r| r.uniform_fx() >= Fx::from_num(0.99));
        let killed = !lucky
            && match (object(lua, unit)?, object(lua, transport)?) {
                (Some(u), Some(t)) => {
                    let kind = shapes::DamageType(LuaValue::String(lua.create_string("Damage")?));
                    entity::kill(lua, Obj::new(u), shapes::Instigator(LuaValue::Table(t)), Some(kind), None)?
                }
                _ => false,
            };
        if !killed && carried_by(lua, unit) == Some(transport) && !nowhere_to_stand(lua, transport, unit) {
            detach(lua, transport, unit)?;
        }
    }
    for unit in stored {
        if let Some(u) = object(lua, unit)? {
            if let LuaValue::Function(f) = u.get::<LuaValue>("DestroyedOnTransport")? {
                f.call::<()>(u.clone())?;
            }
            u.call_method::<()>("Destroy", ())?;
        }
    }
    Ok(())
}

/// A `SurfacingSub` under the water: moho's carrier and unload tasks surface
/// it before taking units in or letting them out.
fn submerged(lua: &Lua, unit: EntityId) -> bool {
    entity::world(lua)
        .get(unit)
        .and_then(|e| e.unit.as_deref())
        .is_some_and(|u| u.motion_params.surfacing_sub && u.layer == crate::engine::sim::layer::Layer::Sub)
}

/// Submerged `SurfacingSub`s that a transport task surfaces, asked for
/// before movement (the order pass, as moho's command tasks tick), so the
/// surfacing starts on the tick a `Dive` order would: the real game's
/// carrier first rises on the second tick after its load order
/// (`dev/probes/maps/probe_carrier`).
pub fn surface_tasks(lua: &Lua) {
    surface_carriers(lua);
    // Unloading (`CUnitUnloadUnits`, MohoEngine.dll 0x10210162): with
    // something to unload, surface before setting off.
    use CommandKind as K;
    let unloading: Vec<(EntityId, Option<crate::engine::sim::category::CategorySet>)> = {
        let Some(c) = lua.app_data_ref::<Commands>() else { return };
        c.units_doing(&[K::TransportUnloadUnits, K::TransportUnloadSpecificUnits])
            .into_iter()
            .filter_map(|u| c.current(u).map(|cmd| (u, if cmd.kind == K::TransportUnloadSpecificUnits { cmd.category.clone() } else { None })))
            .collect()
    };
    for (unit, filter) in unloading {
        if submerged(lua, unit) && passengers(lua, unit).into_iter().any(|c| in_category(lua, c, filter.as_ref())) {
            crate::engine::api::movement::request_surface(lua, unit);
        }
    }
}

/// Submerged carriers whose load orders are under way surface (moho's
/// `CUnitCarrierRetrieve`, MohoEngine.dll 0x101f14a3..0x101f1571: once every
/// unit of the load command has it as its current order, a `SurfacingSub`
/// carrier in the `Sub` layer calls `SetNewTargetLayer(Water)`; the units
/// only go in once it's out of the `Sub` layer, 0x101f1464).
fn surface_carriers(lua: &Lua) {
    let carriers: Vec<EntityId> = {
        let Some(c) = lua.app_data_ref::<Commands>() else { return };
        // Each load command once (its units share it).
        let mut loads: Vec<(crate::engine::sim::command::CommandId, EntityId)> = c
            .units_doing(&[CommandKind::TransportLoadUnits])
            .into_iter()
            .filter_map(|u| c.current(u))
            .filter_map(|cmd| match cmd.target {
                CommandTarget::Entity(t) => Some((cmd.id, t)),
                _ => None,
            })
            .collect();
        loads.sort_unstable();
        loads.dedup();
        let mut out: Vec<EntityId> = loads
            .into_iter()
            .filter(|&(id, _)| c.get(id).is_some_and(|cmd| cmd.units.iter().all(|&u| c.current(u).is_some_and(|cur| cur.id == id))))
            .map(|(_, carrier)| carrier)
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    };
    for carrier in carriers {
        if storage_slots(lua, carrier) > 0 && submerged(lua, carrier) {
            crate::engine::api::movement::request_surface(lua, carrier);
        }
    }
}

/// Transports (not staging platforms) that units are currently ordered
/// aboard, ascending: load orders name the transport as their target, while
/// a reverse-load order sits on the transport itself.
fn ordered_transports(lua: &Lua) -> Vec<EntityId> {
    let mut out: Vec<EntityId> = match lua.app_data_ref::<Commands>() {
        Some(c) => c
            .units_doing(&[CommandKind::TransportLoadUnits, CommandKind::TransportReverseLoadUnits])
            .into_iter()
            .filter_map(|u| c.current(u).map(|c| (u, c.kind, c.target)))
            .filter_map(|(u, kind, target)| match (kind, target) {
                (CommandKind::TransportReverseLoadUnits, _) => Some(u),
                (_, CommandTarget::Entity(t)) => Some(t),
                _ => None,
            })
            .collect(),
        None => return Vec::new(),
    };
    out.sort_unstable();
    out.dedup();
    out.retain(|&t| entity::world(lua).get(t).is_some_and(|e| !e.destroyed) && !is_staging(lua, t));
    out
}

/// Starts loading on transports newly ordered to take units.
fn begin_loading(lua: &Lua) -> LuaResult<()> {
    for transport in ordered_transports(lua) {
        if lua.app_data_ref::<Loading>().is_none_or(|l| l.0.contains_key(&transport)) {
            continue;
        }
        lua.app_data_mut::<Loading>().expect("Loading").0.insert(transport, 0);
        set_state(lua, transport, "TransportLoading", true);
        if let Some(t) = object(lua, transport)? {
            UnitCallbacks::on_transport_ordered(lua, &t, "unit")?;
            UnitCallbacks::on_start_transport_loading(lua, &t, "unit")?;
        }
    }
    Ok(())
}

/// Ends loading on transports with no load orders left.
fn end_loading(lua: &Lua) -> LuaResult<()> {
    let still = ordered_transports(lua);
    let done: Vec<(EntityId, u32)> = match lua.app_data_ref::<Loading>() {
        Some(l) => l.0.iter().filter(|(t, _)| still.binary_search(t).is_err()).map(|(t, n)| (*t, *n)).collect(),
        None => return Ok(()),
    };
    for (transport, boarded) in done {
        lua.app_data_mut::<Loading>().expect("Loading").0.remove(&transport);
        if entity::world(lua).get(transport).is_none_or(|e| e.destroyed) {
            continue;
        }
        set_state(lua, transport, "TransportLoading", false);
        if let Some(t) = object(lua, transport)? {
            if boarded == 0 {
                UnitCallbacks::on_transport_aborted(lua, &t, "unit")?;
            }
            UnitCallbacks::on_stop_transport_loading(lua, &t, "unit")?;
        }
    }
    Ok(())
}

/// `unit` boards `transport` at `bone`: the beam picks it up (`start_beam`;
/// the attach lands `BEAM_TICKS` ticks later).
/// `reverse`: the transport came to pick it up (its own reverse-load
/// order), so the passenger holds no load order of its own; else FAF's
/// refusal (slot taken in its own bookkeeping) is read off the passenger
/// still holding its load order.
fn board(lua: &Lua, transport: EntityId, unit: EntityId, bone: u32, reverse: bool) -> LuaResult<()> {
    if is_staging(lua, transport) {
        return attach(lua, transport, unit, bone, false);
    }
    start_beam(lua, transport, unit, bone, reverse)
}

/// Starts `unit` rising into `transport` at `bone`: beam effects on, and the
/// attach lands `BEAM_TICKS` ticks later (`beam_tick`). The boarder holds
/// still while it rises (moho's mover owns its motion; `Immobile`, cleared
/// at the attach or the abort), keeping its load order until then.
fn start_beam(lua: &Lua, transport: EntityId, unit: EntityId, bone: u32, reverse: bool) -> LuaResult<()> {
    let (t, u) = (object(lua, transport)?, object(lua, unit)?);
    if let (Some(t), Some(u)) = (&t, &u) {
        UnitCallbacks::on_start_transport_beam_up(lua, u, "unit", Obj::new(t.clone()), bone_name(lua, transport, bone))?;
    }
    // FAF refuses (slot taken in its own bookkeeping) by clearing the
    // unit's orders.
    let still_ordered = reverse || lua.app_data_ref::<Commands>().and_then(|c| c.current(unit).map(|c| c.kind)) == Some(CommandKind::TransportLoadUnits);
    if !still_ordered || entity::world(lua).get(unit).is_none_or(|e| e.destroyed) {
        return Ok(());
    }
    set_state(lua, unit, "Immobile", true);
    if let Some(mut beaming) = lua.app_data_mut::<Beaming>() {
        beaming.0.insert(unit, Beam { transport, bone, left: BEAM_TICKS });
    }
    Ok(())
}

/// Advances units on the beam: each rises toward its slot (cosine-eased, as
/// moho 0x101eb661), attaching when its countdown ends. The load order that
/// boarded it ends at the attach; a boarder whose transport died, whose slot
/// filled, or whose orders went away aborts (beam effects off, `Immobile`
/// cleared) and its surviving load order is left for `load_aboard` to
/// re-resolve next tick.
fn beam_tick(lua: &Lua) -> LuaResult<()> {
    let rising: Vec<(EntityId, Beam)> = match lua.app_data_ref::<Beaming>() {
        Some(b) => b.0.iter().map(|(u, beam)| (*u, *beam)).collect(),
        None => return Ok(()),
    };
    for (unit, beam) in rising {
        let Some(now) = lua.app_data_ref::<Beaming>().and_then(|b| b.0.get(&unit).copied()) else { continue };
        // (A killed transport is gone too, though its wreck lingers: a unit
        // rising to it stops, and keeps its orders.)
        let gone = |id| entity::world(lua).get(id).is_none_or(|e| e.destroyed || e.cold.killed);
        // The slot filled underneath (or the transport died): abort and let
        // the load order pick another slot.
        let slot_free = !gone(beam.transport)
            && {
                let w = entity::world(lua);
                w.attached_to(beam.transport).into_iter().filter_map(|id| w.get(id)).filter(|e| !e.destroyed).filter_map(|e| e.attachment.and_then(|a| a.parent_bone)).all(|b| b != beam.bone)
            };
        if gone(unit) || !slot_free {
            stop_beam(lua, unit);
            continue;
        }
        if now.left == 0 {
            // (Refusal already checked at beam start; FAF may still have
            // cleared the orders mid-rise, in which case the attach still
            // lands but no order ends.)
            attach(lua, beam.transport, unit, beam.bone, true)?;
            set_state(lua, unit, "Immobile", false);
            // (`Loading` is always registered with the transport system;
            // benign without it, e.g. a bench driving `tick` on a bare state.)
            if let Some(mut loading) = lua.app_data_mut::<Loading>()
                && let Some(n) = loading.0.get_mut(&beam.transport) {
                *n += 1;
            }
            if let Some(u) = object(lua, unit)? {
                UnitCallbacks::on_stop_transport_beam_up(lua, &u, "unit")?;
            }
            // (The load order that boarded it ends in the order pass below:
            // the passenger reads attached, or the reverse-load order's
            // target does.)
            if let Some(mut beaming) = lua.app_data_mut::<Beaming>() {
                beaming.0.remove(&unit);
            }
            continue;
        }
        // Rise: cosine ease from the ground point to the slot over the
        // countdown (moho 0x101eb661: `0.5*cos(pi*0.1*t) + 0.5` with t
        // down from 10; here the ease runs 0 at the ground to 1 at the
        // slot). One world borrow at a time.
        // The unit rises by the bone it will hang from (its `AttachPoint`,
        // as posed: a T3 bot's fold clip lifts it), so the attach puts it
        // where the rise left it rather than dropping it from the slot.
        let from = entity::world(lua).get(unit).map(|e| e.position());
        let to = slot_world(lua, beam.transport, beam.bone).map(|slot| slot - hang_offset(lua, unit));
        let (Some(from), Some(to)) = (from, to) else {
            stop_beam(lua, unit);
            continue;
        };
        let frac = Fx::from_num(now.left) / Fx::from_num(BEAM_TICKS);
        let (_, cos) = crate::engine::sim::math::sin_cos(frac * Fx::from_num(std::f64::consts::PI));
        // 0 at the ground rising to 1 at the slot, as the countdown runs
        // down (moho 0x101eb661).
        let ease = Fx::from_num(0.5) * cos + Fx::from_num(0.5);
        let at = FxVec3 {
            x: from.x + (to.x - from.x) * ease,
            y: from.y + (to.y - from.y) * ease,
            z: from.z + (to.z - from.z) * ease,
        };
        entity::world(lua).set_position(unit, at);
        if let Some(mut beaming) = lua.app_data_mut::<Beaming>()
            && let Some(entry) = beaming.0.get_mut(&unit) {
            entry.left = now.left - 1;
        }
    }
    Ok(())
}

/// Beam effects off, rise cancelled, the hold released (the unit keeps its
/// orders and walks back into reach).
fn stop_beam(lua: &Lua, unit: EntityId) {
    if let Some(mut beaming) = lua.app_data_mut::<Beaming>() {
        beaming.0.remove(&unit);
    }
    set_state(lua, unit, "Immobile", false);
    if let Ok(Some(u)) = object(lua, unit) {
        let _ = UnitCallbacks::on_stop_transport_beam_up(lua, &u, "unit");
    }
}

/// World position of `transport`'s attach `bone` in its rest pose (see
/// `Entity::bone_world_position`; posed bones don't move transports).
/// Where `unit`'s hang bone is posed, from its origin: its `AttachPoint`
/// (an aircraft without one, its root bone), as [`attach`] picks; zero
/// for none.
fn hang_offset(lua: &Lua, unit: EntityId) -> FxVec3 {
    let manips = lua.app_data_ref::<crate::engine::sim::manipulator::Manipulators>();
    let weapons = lua.app_data_ref::<crate::engine::sim::weapon::Weapons>();
    let clips = lua.app_data_ref::<crate::engine::sim::pose::Clips>();
    let w = entity::world(lua);
    let Some(e) = w.get(unit) else { return FxVec3::default() };
    let Some(bone) = hang_bone(e) else { return FxVec3::default() };
    crate::engine::sim::pose::bone_world(e, Some(bone), manips.as_deref(), weapons.as_deref(), clips.as_deref()).0 - e.position()
}

/// The bone cargo hangs from: its `AttachPoint`, else an aircraft's root.
fn hang_bone(e: &crate::engine::sim::entity::Entity) -> Option<u32> {
    let sk = e.cold.skeleton.as_ref()?;
    let found = sk.bones.iter().position(|b| b.name.eq_ignore_ascii_case("AttachPoint")).map(|i| i as u32);
    let air = e.unit.as_deref().is_some_and(|u| u.motion_params.kind == crate::engine::sim::movement::MotionKind::Air);
    found.or(air.then_some(0))
}

fn slot_world(lua: &Lua, transport: EntityId, bone: u32) -> Option<FxVec3> {
    slot_pose(lua, transport, bone).map(|(at, _)| at)
}

/// Attach bone `bone` of air staging pad `pad` as an aircraft's slot.
fn pad_slot(lua: &Lua, pad: EntityId, bone: u32) -> Option<PadSlot> {
    let (at, facing) = slot_pose(lua, pad, bone)?;
    let half = Fx::from_num(0.5);
    Some(PadSlot { pad, bone, at: FxVec3 { x: at.x.floor() + half, y: at.y, z: at.z.floor() + half }, facing: facing.heading() })
}

/// [`slot_world`] with the way the attach point faces.
fn slot_pose(lua: &Lua, transport: EntityId, bone: u32) -> Option<(FxVec3, crate::engine::sim::math::FxQuat)> {
    // As posed, as the attach places cargo on it (a uea0104's large points
    // ride 0.6 above their rest pose).
    let manips = lua.app_data_ref::<crate::engine::sim::manipulator::Manipulators>();
    let weapons = lua.app_data_ref::<crate::engine::sim::weapon::Weapons>();
    let clips = lua.app_data_ref::<crate::engine::sim::pose::Clips>();
    entity::world(lua).get(transport).map(|e| crate::engine::sim::pose::bone_world(e, Some(bone), manips.as_deref(), weapons.as_deref(), clips.as_deref()))
}

/// The transport's brain hears it has no room (`OnTransportFull`).
fn transport_full(lua: &Lua, transport: EntityId) -> LuaResult<()> {
    let Some(army) = entity::world(lua).get(transport).and_then(|e| e.army) else { return Ok(()) };
    if let LuaValue::Table(b) = crate::engine::api::army::brain(lua, army)? {
        AIBrainCallbacks::on_transport_full(lua, &b, "brain")?;
    }
    Ok(())
}

/// How a boarding attempt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boarding {
    /// Not there yet (or nothing to board any more): the order stays.
    Waiting,
    /// Aboard (or the order went away underneath): the order is done.
    Done,
    /// No room: the order is done (and the brain heard `OnTransportFull`).
    Full,
}

/// Whether `unit` (at `pos`) has lowered to its `TransportHoverHeight`
/// above the ground — moho holds at THH for the tractor / drop
/// (`ShouldHoverInsteadOfLand`, 0x1029b210). THH 0 = no dip.
fn at_hover_height(lua: &Lua, unit: EntityId, pos: FxVec3) -> bool {
    let thh = entity::world(lua).get(unit).and_then(|e| e.unit.as_deref()).map_or(Fx::ZERO, |u| u.motion_params.air.transport_hover_height);
    if thh <= Fx::ZERO {
        return true;
    }
    let ground = lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().map_or(pos.y, |t| t.surface_at(pos.x, pos.z));
    pos.y - ground <= thh + Fx::from_num(0.5)
}

/// Boards `unit` onto `transport` once in reach (shared by load orders,
/// which the passenger owns, and reverse-load orders, which the transport
/// owns): carriers take it inside, others onto a fitting attach slot.
/// `reverse`: the passenger holds no load order of its own, and its queue
/// is left alone (it resumes it on detach); the caller pops the
/// transport's order itself from the outcome. Else pops `unit`'s own order
/// (id `id`) when done, unless FAF already cleared it.
fn load_aboard(lua: &Lua, transport: EntityId, unit: EntityId, id: crate::engine::sim::command::CommandId, reverse: bool) -> LuaResult<Boarding> {
    // (One world borrow at a time: a second `world()` while one lives is a
    // `BorrowMutError`.)
    let pos = entity::world(lua).get(unit).filter(|e| !e.destroyed).map(|e| e.position());
    let tpos = entity::world(lua).get(transport).filter(|e| !e.destroyed && !e.cold.killed).map(|e| e.position());
    let done = |lua: &Lua| {
        if !reverse && lua.app_data_ref::<Commands>().and_then(|c| c.current(unit).map(|c| c.id)) == Some(id) {
            pop(lua, unit);
        }
    };
    let (Some(pos), Some(tpos)) = (pos, tpos) else {
        done(lua);
        return Ok(Boarding::Done);
    };
    if entity::world(lua).get(unit).is_some_and(|e| e.attachment.is_some()) {
        done(lua);
        return Ok(Boarding::Done);
    }
    // Already rising on the beam: the order stays until the attach lands
    // (`beam_tick` ends it).
    if lua.app_data_ref::<Beaming>().is_some_and(|b| b.0.contains_key(&unit)) {
        return Ok(Boarding::Waiting);
    }
    // An air staging pad gives an aircraft its slot before it comes down;
    // with none free it waits in the air ([`PadSlots`]).
    let mut slot = None;
    if !reverse && is_staging(lua, transport) && storage_slots(lua, transport) == 0 {
        slot = lua.app_data_ref::<PadSlots>().and_then(|p| p.0.get(&unit).map(|s| s.bone));
        if slot.is_none() {
            if !crate::engine::api::sim_time::current_tick(lua).is_multiple_of(PAD_ASK_TICKS) {
                return Ok(Boarding::Waiting);
            }
            let (passenger, carrier) = carry_sides(lua, unit, transport);
            if crate::engine::sim::carry::can_carry(&passenger, &carrier) {
                slot = assign_slot(lua, transport, unit);
                let Some(dock) = slot.and_then(|bone| pad_slot(lua, transport, bone)) else { return Ok(Boarding::Waiting) };
                if let Some(mut p) = lua.app_data_mut::<PadSlots>() {
                    p.0.insert(unit, dock);
                }
            }
        }
    }
    let r = reach(lua, transport, unit);
    if xz_dist2(pos, tpos) > r.saturating_mul(r) {
        return Ok(Boarding::Waiting);
    }
    // Reverse load: the transport lowers to its hover height before the
    // tractor starts (moho holds at THH, `ShouldHoverInsteadOfLand`).
    if reverse && !at_hover_height(lua, transport, tpos) {
        return Ok(Boarding::Waiting);
    }
    // One it can't carry (the shared rule, as the order check; asked once
    // in reach, not every tick of the walk): over.
    let (passenger, carrier) = carry_sides(lua, unit, transport);
    if !crate::engine::sim::carry::can_carry(&passenger, &carrier) {
        done(lua);
        return Ok(Boarding::Done);
    }
    // Carriers take it inside while there's room, once surfaced.
    let slots = storage_slots(lua, transport);
    if slots > 0 {
        if submerged(lua, transport) {
            return Ok(Boarding::Waiting);
        }
        if (stored_units(lua, transport).len() as u32) < slots {
            store(lua, transport, unit)?;
            done(lua);
            return Ok(Boarding::Done);
        }
        transport_full(lua, transport)?;
        done(lua);
        return Ok(Boarding::Full);
    }
    let free = slot.or_else(|| assign_slot(lua, transport, unit));
    // A plane docks on an air staging pad only once it's down on it
    // (movement lands it there): the real game's interceptor touched down
    // on the deck (`Air -> Land` at h 1.35) and docked the next tick
    // (dev/probes probe_mov_air F4).
    let flying = entity::world(lua).get(unit).and_then(|e| e.unit.as_deref()).is_some_and(|u| u.motion_params.winged && u.motion_params.kind == crate::engine::sim::movement::MotionKind::Air && u.layer == crate::engine::sim::layer::Layer::Air);
    if flying && is_staging(lua, transport)
        && let Some(bone) = free {
        // (Within half a unit of where it comes down: the real game's all
        // docked on the tick they came inside it, dev/probes
        // probe_padqueue.)
        let dock = lua.app_data_ref::<PadSlots>().and_then(|p| p.0.get(&unit).copied()).or_else(|| pad_slot(lua, transport, bone));
        let at = dock.map_or(tpos, |d| d.at);
        if pos.y > at.y + Fx::from_num(0.1) || xz_dist2(pos, at) >= Fx::from_num(0.25) {
            return Ok(Boarding::Waiting);
        }
        crate::engine::api::movement::set_layer(lua, unit, crate::engine::sim::layer::Layer::Land)?;
    }
    match free {
        // Boards over the next ticks: the order stays until the attach
        // lands (or FAF clears it, refusing the slot).
        Some(bone) => {
            board(lua, transport, unit, bone, reverse)?;
            if lua.app_data_ref::<Beaming>().is_none_or(|b| !b.0.contains_key(&unit)) {
                // Refused (or died) on the beam: the order ends.
                done(lua);
                return Ok(Boarding::Done);
            }
            Ok(Boarding::Waiting)
        }
        None => {
            tracing::debug!(unit, transport, "transport full; load order dropped");
            transport_full(lua, transport)?;
            done(lua);
            Ok(Boarding::Full)
        }
    }
}

/// A load order was just given: an air transport it names joins it, to come
/// and pick its cargo up, as the real game's does (dev/probes probe_mov_air
/// TR1..TR3, probe_ai_transport: "units and transport get one order each";
/// the T1 transport 28 from its four tanks set off on the order's tick,
/// they closed up on their group's centre, it came down over them and all
/// four attached on one tick; [`pick_up`]). The order's gather point is the centre of
/// its units; with `clear` (a player's order without Shift) the transport
/// drops what it was doing, else the order waits its turn in its queue (a
/// script's `IssueTransportUnload` given straight after then follows the
/// load).
///
/// Not for carriers and air staging platforms (aircraft fly to those), a
/// transport riding something, or one on a ferry route (its beacon's units
/// board it there): those keep the cargo coming to the transport.
pub(crate) fn join_pickup(lua: &Lua, command: crate::engine::sim::command::CommandId, clear: bool) {
    let (transport, units) = {
        let Some(c) = lua.app_data_ref::<Commands>() else { return };
        match c.get(command) {
            Some(cmd) if cmd.kind == CommandKind::TransportLoadUnits => match cmd.target {
                CommandTarget::Entity(t) if cmd.units.binary_search(&t).is_err() && !c.queue(t).any(|q| q.kind == CommandKind::Ferry) => (t, cmd.units.clone()),
                _ => return,
            },
            _ => return,
        }
    };
    let flies = entity::world(lua)
        .get(transport)
        .filter(|e| !e.destroyed && !e.cold.killed && e.attachment.is_none() && e.fraction_complete >= Fx::ONE)
        .and_then(|e| e.unit.as_deref())
        .is_some_and(|u| u.motion_params.kind == crate::engine::sim::movement::MotionKind::Air && u.staging.is_none());
    if !flies || storage_slots(lua, transport) > 0 || is_staging(lua, transport) || lua.app_data_ref::<crate::engine::api::ferry::FerryRoutes>().is_some_and(|r| r.0.contains_key(&transport)) {
        return;
    }
    let Some(gather) = centre(lua, &units) else { return };
    let Some(mut c) = lua.app_data_mut::<Commands>() else { return };
    if clear {
        c.clear(transport);
    }
    if let Some(cmd) = c.get_mut(command) {
        cmd.gather = Some(gather);
    }
    c.join(command, transport);
}

/// A transport in place over its cargo sets down: it stays at its
/// `TransportHoverHeight` but reads landed, `OnLayerChange(Land, Air)`
/// (`Water` over water: inferred, as an aircraft landing there) and then
/// `OnMotionVertEventChange(Hover, Down)`, at rest, until it lifts off
/// ([`lift_off`]; movement holds it while `Hover`). The real game's T1
/// transport did so on the tick it came to rest 3.87 over the ground, 12
/// ticks before its cargo attached, and its T2 the same (dev/probes
/// probe_mov_air TR1..TR3). Once only: a no-op while it's down.
fn set_down(lua: &Lua, transport: EntityId) -> LuaResult<()> {
    use crate::engine::sim::layer::Layer;
    use crate::engine::sim::movement::VerticalMotion;
    static DOWN: std::sync::LazyLock<u32> = std::sync::LazyLock::new(|| UnitStates::index("MovingDown").expect("state"));
    let layer = {
        let mut w = entity::world(lua);
        let Some(e) = w.get_mut(transport).filter(|e| !e.destroyed && !e.cold.killed) else { return Ok(()) };
        let p = e.position();
        let Some(u) = e.unit.as_deref_mut().filter(|u| u.layer == Layer::Air && u.motion_state.vertical != VerticalMotion::Hover) else { return Ok(()) };
        // At rest, no longer coming down.
        (u.motion_state.speed, u.motion_state.climb, u.motion_state.spin) = (Fx::ZERO, Fx::ZERO, FxVec3::default());
        u.states.set(*DOWN, false);
        let wet = lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().is_some_and(|t| t.surface_at(p.x, p.z) > t.height_at(p.x, p.z));
        if wet { Layer::Water } else { Layer::Land }
    };
    crate::engine::api::movement::set_layer(lua, transport, layer)?;
    vertical_event(lua, transport, VerticalMotion::Hover)
}

/// A transport set down to load ([`set_down`]) lifts off once its pick-up
/// is over (loaded, or given something else to do): `Hover -> Up`, then
/// `OnLayerChange(Air, Land)` for it and, on the same tick, for each unit
/// aboard (id order). The real game's T1 transport lifted off the tick
/// after its four tanks attached, all five changing layer on that tick
/// (dev/probes probe_mov_air TR1; TR3 the same). Its movement climbs it
/// back to its `Elevation` from here.
fn lift_off(lua: &Lua, transport: EntityId) -> LuaResult<()> {
    use crate::engine::sim::layer::Layer;
    use crate::engine::sim::movement::VerticalMotion;
    let down = entity::world(lua).get(transport).filter(|e| !e.destroyed && !e.cold.killed).and_then(|e| e.unit.as_deref()).is_some_and(|u| u.motion_state.vertical == VerticalMotion::Hover);
    if !down {
        return Ok(());
    }
    vertical_event(lua, transport, VerticalMotion::Up)?;
    crate::engine::api::movement::set_layer(lua, transport, Layer::Air)?;
    for unit in passengers(lua, transport) {
        crate::engine::api::movement::set_layer(lua, unit, Layer::Air)?;
    }
    Ok(())
}

/// Sets `unit`'s vertical motion state to `new`, with
/// `OnMotionVertEventChange(new, old)` if it changed.
fn vertical_event(lua: &Lua, unit: EntityId, new: crate::engine::sim::movement::VerticalMotion) -> LuaResult<()> {
    let old = {
        let mut w = entity::world(lua);
        let Some(u) = w.get_mut(unit).and_then(|e| e.unit.as_deref_mut()) else { return Ok(()) };
        std::mem::replace(&mut u.motion_state.vertical, new)
    };
    if old != new
        && let Some(u) = object(lua, unit)? {
        UnitCallbacks::on_motion_vert_event_change(lua, &u, "unit", new.name(), old.name())?;
    }
    Ok(())
}

/// The mean position of the live ones of `units`.
fn centre(lua: &Lua, units: &[EntityId]) -> Option<FxVec3> {
    let w = entity::world(lua);
    let (mut sum, mut n) = (FxVec3::default(), 0i32);
    for p in units.iter().filter_map(|&u| w.get(u).filter(|e| !e.destroyed).map(|e| e.position())) {
        sum = sum + p;
        n += 1;
    }
    (n > 0).then(|| sum * (Fx::ONE / Fx::from_num(n)))
}

/// One tick of a transport's side of a pick-up (its current order is the
/// load order it joined). It flies to the order's gather point and comes
/// down to its `TransportHoverHeight` over it (movement) while the cargo
/// gathers there. Once it hovers in place, every unit of the order that is
/// on the order, at a standstill and in reach starts up the beam (each onto
/// a slot of its own, id order), `BEAM_TICKS` to the attach: cargo that was
/// waiting goes up together and attaches on one tick, later arrivals as
/// they get there. With nothing left to come the order ends and it climbs
/// away. The real game's four waiting tanks rose together over 9 ticks and
/// attached on one tick, `OnStopTransportLoading` on that tick, lift-off on
/// the next (dev/probes probe_mov_air TR1; TR2's eight units the same); a
/// platoon's three units still closing up as their transport arrived
/// attached over 10 ticks (probe_ai_transport `LoadUnits`).
///
/// Ours sets down and starts the beam as soon as the transport is in
/// place: the real one hovered 13 ticks more before it settled, and 3 more
/// before the beam
/// (shorter waits are wanted here). Inferred, for cargo that can't get
/// there (a group split by water, a gather point it can't stand on): when
/// what is left has stood out of reach for `STALL_TICKS`, the gather point
/// moves to the unit nearest the transport, which comes to it.
fn pick_up(lua: &Lua, transport: EntityId, id: crate::engine::sim::command::CommandId) -> LuaResult<()> {
    let order = lua.app_data_ref::<Commands>().and_then(|c| c.get(id).and_then(|cmd| Some((cmd.gather?, cmd.units.clone()))));
    let Some((gather, members)) = order else {
        pop(lua, transport);
        return Ok(());
    };
    let mut state = lua.app_data_ref::<Pickups>().and_then(|p| p.0.get(&transport).copied()).filter(|p| p.command == id).unwrap_or(Pickup { command: id, stalled: 0 });
    let save = |lua: &Lua, state: Pickup| {
        if let Some(mut p) = lua.app_data_mut::<Pickups>() {
            p.0.insert(transport, state);
        }
    };
    // The cargo still to come: (unit, position, radius, at a standstill on
    // this order, rising on the beam).
    let pending: Vec<(EntityId, FxVec3, Fx, bool, bool)> = {
        let w = entity::world(lua);
        let c = lua.app_data_ref::<Commands>();
        let beaming = lua.app_data_ref::<Beaming>();
        members
            .iter()
            .filter(|&&u| u != transport)
            .filter_map(|&u| {
                let e = w.get(u).filter(|e| !e.destroyed && !e.cold.killed && e.attachment.is_none())?;
                let d = e.unit.as_deref()?;
                let waiting = d.motion_state.speed == Fx::ZERO && c.as_ref().is_some_and(|c| c.current(u).is_some_and(|cur| cur.id == id));
                Some((u, e.position(), d.radius, waiting, beaming.as_ref().is_some_and(|b| b.0.contains_key(&u))))
            })
            .collect()
    };
    if pending.is_empty() {
        // (Its entry stays: next tick's pass sees the order gone and lifts
        // it off.)
        save(lua, state);
        pop(lua, transport);
        return Ok(());
    }
    let Some((tpos, speed, radius)) = entity::world(lua).get(transport).and_then(|e| Some((e.position(), e.unit.as_deref()?.motion_state.speed, e.unit.as_deref()?.radius))) else { return Ok(()) };
    let in_place = xz_dist2(tpos, gather) <= Fx::from_num(2.25) && speed < Fx::ONE && at_hover_height(lua, transport, tpos);
    if !in_place {
        state.stalled = 0;
        save(lua, state);
        return Ok(());
    }
    // In place: it sets down, at its hover height ([`set_down`]).
    set_down(lua, transport)?;
    // In reach: under the transport, or settled in the clump the cargo
    // makes round the gather point.
    let count = pending.len() as u32;
    let in_reach = |pos: FxVec3, r: Fx| {
        let reach = (radius + r + Fx::from_num(3)).max(crate::engine::sim::avoidance::crowd_radius(r, count) + Fx::ONE);
        xz_dist2(pos, tpos) <= reach.saturating_mul(reach)
    };
    // Largest first, then nearest the transport (then id): the real
    // game's T1 transport took a T3 listed last and two T1 rather than the
    // T1 listed first, and of more units of a size than it had room for,
    // those nearest it (dev/probes probe_transportslots).
    let mut ready: Vec<(u8, Fx, EntityId)> = pending
        .iter()
        .filter(|&&(_, pos, r, waiting, rising)| waiting && !rising && in_reach(pos, r))
        .map(|&(u, pos, ..)| (class_of(lua, u), xz_dist2(pos, tpos), u))
        .collect();
    ready.sort_by_key(|&(class, d, u)| (std::cmp::Reverse(class), d, u));
    let ready: Vec<EntityId> = ready.into_iter().map(|(.., u)| u).collect();
    if ready.is_empty() {
        // Nothing to take, nothing on the beam, and all that is left
        // stands out of reach: after a while, go to the nearest.
        let stuck = pending.iter().all(|&(_, pos, r, waiting, rising)| waiting && !rising && !in_reach(pos, r));
        state.stalled = if stuck { state.stalled + 1 } else { 0 };
        if state.stalled >= STALL_TICKS {
            state.stalled = 0;
            // (Set down: it lifts off to fly there.)
            lift_off(lua, transport)?;
            let nearest = pending.iter().min_by_key(|p| (xz_dist2(p.1, tpos), p.0)).map(|p| p.1);
            if let (Some(at), Some(mut c)) = (nearest, lua.app_data_mut::<Commands>())
                && let Some(cmd) = c.get_mut(id) {
                cmd.gather = Some(at);
            }
        }
        save(lua, state);
        return Ok(());
    }
    state.stalled = 0;
    let done = |lua: &Lua, unit: EntityId| {
        if lua.app_data_ref::<Commands>().and_then(|c| c.current(unit).map(|c| c.id)) == Some(id) {
            pop(lua, unit);
        }
    };
    let mut full = false;
    for unit in ready {
        let (passenger, carrier) = carry_sides(lua, unit, transport);
        if !crate::engine::sim::carry::can_carry(&passenger, &carrier) {
            done(lua, unit);
            continue;
        }
        match assign_slot(lua, transport, unit) {
            Some(bone) => {
                start_beam(lua, transport, unit, bone, false)?;
                // Refused (or died) on the beam: its order ends.
                if lua.app_data_ref::<Beaming>().is_none_or(|b| !b.0.contains_key(&unit)) {
                    done(lua, unit);
                }
            }
            None => {
                tracing::debug!(unit, transport, "transport full; load order dropped");
                full = true;
                done(lua, unit);
            }
        }
    }
    // The brain hears it once for the units left behind (the real game's
    // once per transport, as the order was given).
    if full {
        transport_full(lua, transport)?;
    }
    save(lua, state);
    Ok(())
}

/// Whether `filter` keeps `passenger` (`None` keeps everything).
fn in_category(lua: &Lua, passenger: EntityId, filter: Option<&crate::engine::sim::category::CategorySet>) -> bool {
    filter.is_none_or(|f| entity::world(lua).get(passenger).and_then(|e| e.category_index).is_some_and(|i| f.contains(i)))
}

/// The passengers of `transport` an unload order (`id`, of `kind`) lets
/// off, id order. A plain unload: all of them. Unload-specific: those in
/// its category (all when it has none: the interface's sends none), and of
/// those, the ones that hold the order themselves when any do. The
/// interface gives the order to the units picked from the cargo too
/// (FAF's construction panel, `AddToSessionExtraSelectList`), so the units
/// sharing it are the ones to let off; none of them aboard (none picked,
/// or all let off or ordered elsewhere since), it lets off everything, as
/// the real game does (issue #251's probe).
fn to_unload(lua: &Lua, transport: EntityId, kind: CommandKind, id: crate::engine::sim::command::CommandId) -> Vec<EntityId> {
    let aboard = passengers(lua, transport);
    if kind != CommandKind::TransportUnloadSpecificUnits {
        return aboard;
    }
    let Some(c) = lua.app_data_ref::<Commands>() else { return aboard };
    let Some(cmd) = c.get(id) else { return aboard };
    let aboard: Vec<EntityId> = aboard.into_iter().filter(|&p| in_category(lua, p, cmd.category.as_ref())).collect();
    let picked: Vec<EntityId> = aboard.iter().copied().filter(|p| cmd.units.binary_search(p).is_ok()).collect();
    if picked.is_empty() { aboard } else { picked }
}

/// Puts ashore `who`, passengers of `unit` (id order): stored ones
/// released, the rest detached. Each lets go of the unload order `id` if it
/// holds it (a picked unit: [`to_unload`]).
fn unload_at(lua: &Lua, unit: EntityId, id: crate::engine::sim::command::CommandId, who: &[EntityId]) -> LuaResult<()> {
    set_state(lua, unit, "TransportUnloading", true);
    for &passenger in who {
        if entity::world(lua).get(passenger).and_then(|e| e.unit.as_deref()).is_some_and(|u| u.stored_in == Some(unit)) {
            release(lua, unit, passenger)?;
        } else {
            detach(lua, unit, passenger)?;
        }
        if let Some(mut c) = lua.app_data_mut::<Commands>() {
            c.remove_from_queue(passenger, id);
        }
    }
    set_state(lua, unit, "TransportUnloading", false);
    pop(lua, unit);
    Ok(())
}

/// Ticks between a carrier's launch steps (the real game: probe_launch).
const LAUNCH_INTERVAL: u64 = 2;

/// One tick of a carrier's launch (moho's `CUnitCarrierLaunch`), from where
/// the carrier is, as the real game does it (`dev/probes/maps/probe_launch`):
/// - the first tick it reads `TransportUnloading` and the carried set (the
///   order lets off: [`to_unload`]) is ordered to guard the unload point,
///   queues cleared, under the water or not; only units on that guard
///   order leave after (when the order picked some);
/// - a submerged `SurfacingSub` waits until it is up (`surface_tasks`
///   surfaces it), then a tick more;
/// - from two ticks after the start, one leaves every second tick, id
///   order, through the next launch point ([`release`]);
/// - empty, the order ends four ticks after the last one left.
///
/// An order with nothing aboard at the start ends at once (the caller).
fn carrier_launch(lua: &Lua, carrier: EntityId, kind: CommandKind, id: crate::engine::sim::command::CommandId, at: FxVec3) -> LuaResult<()> {
    let now = crate::engine::api::sim_time::current_tick(lua);
    let launch = lua.app_data_ref::<CarrierLaunches>().and_then(|l| l.0.get(&carrier).copied()).filter(|l| l.command == id);
    let Some(mut launch) = launch else {
        let aboard = to_unload(lua, carrier, kind, id);
        // Picked units (not everything in the category): only they leave.
        let picked = kind == CommandKind::TransportUnloadSpecificUnits && lua.app_data_ref::<Commands>().and_then(|c| c.get(id).map(|cmd| aboard.iter().any(|u| cmd.units.binary_search(u).is_ok()))).unwrap_or(false);
        set_state(lua, carrier, "TransportUnloading", true);
        if let Some(mut c) = lua.app_data_mut::<Commands>() {
            for &u in &aboard {
                c.clear(u);
            }
        }
        let guard = crate::engine::api::command::issue(lua, &aboard, CommandKind::Guard, CommandTarget::Ground(at), None, 0);
        if let Some(mut l) = lua.app_data_mut::<CarrierLaunches>() {
            l.0.insert(carrier, Launch { command: id, ready_at: now + LAUNCH_INTERVAL, submerged: false, finishing: false, only: picked.then_some(guard.0) });
        }
        return Ok(());
    };
    let category = if kind == CommandKind::TransportUnloadSpecificUnits { lua.app_data_ref::<Commands>().and_then(|c| c.get(id).and_then(|cmd| cmd.category.clone())) } else { None };
    let mut aboard: Vec<EntityId> = passengers(lua, carrier).into_iter().filter(|&c| in_category(lua, c, category.as_ref())).collect();
    if let (Some(guard), Some(c)) = (launch.only, lua.app_data_ref::<Commands>()) {
        aboard.retain(|&u| c.queue(u).any(|cmd| cmd.id == guard));
    }
    if submerged(lua, carrier) {
        launch.submerged = true;
    } else if launch.submerged {
        launch.submerged = false;
        launch.ready_at = launch.ready_at.max(now + 1);
    } else if now >= launch.ready_at {
        launch.ready_at = now + LAUNCH_INTERVAL;
        if let Some(&unit) = aboard.first() {
            if entity::world(lua).get(unit).and_then(|e| e.unit.as_deref()).is_some_and(|u| u.stored_in == Some(carrier)) {
                release(lua, carrier, unit)?;
            } else {
                detach(lua, carrier, unit)?;
            }
        } else if !launch.finishing {
            launch.finishing = true;
        } else {
            set_state(lua, carrier, "TransportUnloading", false);
            if let Some(mut l) = lua.app_data_mut::<CarrierLaunches>() {
                l.0.remove(&carrier);
            }
            pop(lua, carrier);
            return Ok(());
        }
    }
    if let Some(mut l) = lua.app_data_mut::<CarrierLaunches>() {
        l.0.insert(carrier, launch);
    }
    Ok(())
}

/// Whether a pad takes an aircraft that comes by itself: finished, with no
/// orders of its own and not under water (MohoEngine.dll 0x10218e29..0x10218f16).
fn pad_open(w: &crate::engine::sim::entity::EntityWorld, c: &Commands, pad: EntityId) -> bool {
    use crate::engine::sim::layer::Layer;
    w.get(pad).is_some_and(|e| {
        !e.destroyed && !e.cold.killed && e.fraction_complete >= Fx::ONE && e.unit.as_deref().is_some_and(|u| u.staging.is_some() && !matches!(u.layer, Layer::Seabed | Layer::Sub))
    }) && c.is_idle(pad)
}

/// Sends those of `units` (id order; each low on fuel or hurt,
/// `Entity::needs_air_staging`) that have an air staging pad to go to, each
/// to the first of its army's in id order (the oldest, not the nearest)
/// that's within the pad's `StagingPlatformScanRadius` of it, in the
/// playable area, open ([`pad_open`]) and has room. The rest carry on, and
/// ask again at their next step. Allies' pads don't count. Moho's patrol
/// and guard tasks do this (0x1020652a, 0x101fedb1, the search 0x10218c80)
/// and run `CUnitRefuel` as a subtask: the order stays, and carries on once
/// the aircraft leaves the pad. Ours queues a load order ahead of it.
pub(crate) fn send_to_pads(lua: &Lua, units: &[EntityId]) {
    use CommandKind as K;
    if units.is_empty() {
        return;
    }
    let pads: Vec<(EntityId, Option<u32>, FxVec3, Fx)> = {
        let w = entity::world(lua);
        let Some(c) = lua.app_data_ref::<Commands>() else { return };
        w.units().filter_map(|e| Some((e, e.unit.as_deref()?.staging.as_deref()?))).filter(|(e, _)| pad_open(&w, &c, e.id)).map(|(e, s)| (e.id, e.army, e.position(), s.scan_radius)).collect()
    };
    if pads.is_empty() {
        return;
    }
    let waiting: Vec<(EntityId, EntityId)> = lua.app_data_ref::<Commands>().map_or_else(Vec::new, |c| {
        let loads = c.units_doing(&[K::TransportLoadUnits]);
        loads.into_iter().filter_map(|u| if let CommandTarget::Entity(pad) = c.current(u)?.target { Some((u, pad)) } else { None }).collect()
    });
    let slotless = |u: EntityId| lua.app_data_ref::<PadSlots>().is_none_or(|p| !p.0.contains_key(&u));
    for &unit in units {
        // (A patrol in formation doesn't look: 0x10206525.)
        if lua.app_data_ref::<Commands>().and_then(|c| c.current(unit).map(|c| c.kind)).is_none_or(|k| matches!(k, K::FormPatrol | K::FormAggressiveMove)) {
            continue;
        }
        let Some((army, at)) = entity::world(lua).get(unit).map(|e| (e.army, e.position())) else { continue };
        let found = pads.iter().find_map(|&(pad, owner, p, radius)| {
            if owner != army || xz_dist2(at, p) > radius.saturating_mul(radius) || !crate::engine::api::command::playable(lua, owner, p) {
                return None;
            }
            let (passenger, carrier) = carry_sides(lua, unit, pad);
            if !crate::engine::sim::carry::can_carry(&passenger, &carrier) {
                return None;
            }
            let slots = storage_slots(lua, pad);
            if slots > 0 {
                let coming = lua.app_data_ref::<PadTrips>().map_or(0, |t| t.0.iter().filter(|(u, t)| t.pad == pad && entity::world(lua).get(**u).is_some_and(|e| e.attachment.is_none())).count());
                return (stored_units(lua, pad).len() + coming < slots as usize).then_some((pad, None));
            }
            let bone = assign_slot(lua, pad, unit)?;
            // One ordered here that's about to be given a slot (it asks each
            // `PAD_ASK_TICKS`) goes first: the real one asks as its order
            // starts, so a pad four are ordered to is full at once.
            if waiting.iter().any(|&(u, p)| p == pad && slotless(u) && has_space_for(lua, pad, u)) {
                return None;
            }
            Some((pad, Some(pad_slot(lua, pad, bone)?)))
        });
        let Some((pad, dock)) = found else { continue };
        let Some(command) = lua.app_data_mut::<Commands>().map(|mut c| c.issue_front(unit, K::TransportLoadUnits, CommandTarget::Entity(pad), None, 0)) else { continue };
        if let Some(mut t) = lua.app_data_mut::<PadTrips>() {
            t.0.insert(unit, PadTrip { pad, command });
        }
        // From the moment it sets off (the task's constructor, 0x1020b15c).
        set_state(lua, unit, "Refueling", true);
        // Its slot is taken from now on, so the next one sees what's left.
        if let (Some(dock), Some(mut p)) = (dock, lua.app_data_mut::<PadSlots>()) {
            p.0.insert(unit, dock);
        }
    }
}

/// Aircraft on guard look for a pad themselves as those on patrol do
/// ([`send_to_pads`]; those ask from `Weapons::needs_pad`), at each step of
/// their task that isn't in a fight.
fn guards_to_pads(lua: &Lua) {
    let tick = crate::engine::api::sim_time::current_tick(lua);
    let units: Vec<EntityId> = {
        let Some(c) = lua.app_data_ref::<Commands>() else { return };
        let w = entity::world(lua);
        let weapons = lua.app_data_ref::<crate::engine::sim::weapon::Weapons>();
        let fights = |u: EntityId| weapons.as_deref().is_some_and(|w| w.of(u).iter().any(|w| matches!(w.target, Some(crate::engine::sim::weapon::WeaponTarget::Entity(_)))));
        c.units_doing(&[CommandKind::Guard])
            .into_iter()
            .filter(|&u| (tick + u64::from(u)).is_multiple_of(crate::engine::sim::movement::PATROL_STEP_TICKS) && w.get(u).is_some_and(|e| e.needs_air_staging()) && !fights(u))
            .collect()
    };
    send_to_pads(lua, &units);
}

/// Trips to a pad whose load order is over end, but for an aircraft inside
/// a carrier ([`staging`] lets it out); one still flying gives up on a pad
/// that's no longer open ([`pad_open`]; `CUnitRefuel`'s update,
/// 0x1020b5e4..0x1020b625).
fn pad_trips(lua: &Lua) {
    let (mut given_up, mut over) = (Vec::new(), Vec::new());
    if let (Some(c), Some(mut t)) = (lua.app_data_ref::<Commands>(), lua.app_data_mut::<PadTrips>()) {
        let w = entity::world(lua);
        t.0.retain(|&unit, trip| {
            let Some(e) = w.get(unit).filter(|e| !e.destroyed && !e.cold.killed) else { return false };
            if e.unit.as_deref().is_some_and(|u| u.stored_in == Some(trip.pad)) {
                return true;
            }
            let flying = c.current(unit).is_some_and(|cmd| cmd.id == trip.command);
            let open = pad_open(&w, &c, trip.pad);
            if e.attachment.is_none() && !(flying && open) {
                over.push(unit);
                if flying {
                    given_up.push(unit);
                }
            }
            flying && open
        });
    }
    for unit in over {
        set_state(lua, unit, "Refueling", false);
    }
    for unit in given_up {
        pop(lua, unit);
    }
}

pub fn tick(lua: &Lua) -> LuaResult<()> {
    use CommandKind as K;
    pad_trips(lua);
    guards_to_pads(lua);
    // Launches whose order is gone (stopped, the carrier died) are over.
    let ended: Vec<EntityId> = match (lua.app_data_ref::<Commands>(), lua.app_data_mut::<CarrierLaunches>()) {
        (Some(c), Some(mut l)) => {
            let ended = l.0.iter().filter(|&(&carrier, launch)| c.current(carrier).is_none_or(|cmd| cmd.id != launch.command)).map(|(&carrier, _)| carrier).collect();
            l.0.retain(|&carrier, launch| c.current(carrier).is_some_and(|cmd| cmd.id == launch.command));
            ended
        }
        _ => Vec::new(),
    };
    for carrier in ended {
        set_state(lua, carrier, "TransportUnloading", false);
    }
    // Pick-ups whose order is gone (done, or the transport was given
    // another) are over.
    // One set down over its cargo lifts off now, the tick after its last
    // attach ([`lift_off`]).
    let ended: Vec<EntityId> = match (lua.app_data_ref::<Commands>(), lua.app_data_mut::<Pickups>()) {
        (Some(c), Some(mut p)) => {
            let ended = p.0.iter().filter(|&(&transport, pickup)| c.current(transport).is_none_or(|cmd| cmd.id != pickup.command)).map(|(&transport, _)| transport).collect();
            p.0.retain(|&transport, pickup| c.current(transport).is_some_and(|cmd| cmd.id == pickup.command));
            ended
        }
        _ => Vec::new(),
    };
    for transport in ended {
        lift_off(lua, transport)?;
    }
    // Pad slots go back once docked, or no longer on the order.
    if let (Some(c), Some(mut p)) = (lua.app_data_ref::<Commands>(), lua.app_data_mut::<PadSlots>()) {
        let w = entity::world(lua);
        p.0.retain(|&unit, &mut PadSlot { pad, .. }| {
            w.get(unit).is_some_and(|e| !e.destroyed && !e.cold.killed && e.attachment.is_none())
                && w.get(pad).is_some_and(|e| !e.destroyed && !e.cold.killed)
                && c.current(unit).is_some_and(|cmd| cmd.kind == K::TransportLoadUnits && cmd.target == CommandTarget::Entity(pad))
        });
    }
    begin_loading(lua)?;
    ferry_tasks(lua)?;
    crate::engine::api::ferry::waits(lua);
    crate::engine::api::ferry::routes(lua)?;
    ferry_states(lua);
    // Rises in progress first: finishes attach before the order pass reads
    // them (the load order that boarded each one ends on the attach).
    beam_tick(lua)?;
    // (With whether the order is a pick-up: its transport joined it,
    // [`join_pickup`], and still has it queued.)
    let orders: Vec<(EntityId, CommandKind, CommandTarget, Option<crate::engine::sim::category::CategorySet>, crate::engine::sim::command::CommandId, bool)> = {
        let Some(c) = lua.app_data_ref::<Commands>() else { return Ok(()) };
        c.units_doing(&[K::TransportLoadUnits, K::TransportReverseLoadUnits, K::TransportUnloadUnits, K::TransportUnloadSpecificUnits, K::DetachFromTransport])
            .into_iter()
            .filter_map(|u| {
                c.current(u).map(|c| {
                    let pickup = c.gather.is_some() && matches!(c.target, CommandTarget::Entity(t) if c.units.binary_search(&t).is_ok());
                    (u, c.kind, c.target, c.category.clone(), c.id, pickup)
                })
            })
            .collect()
    };
    let waiting = crate::engine::api::ferry::beacon_orders(lua);
    for (unit, kind, target, category, id, pickup) in orders {
        let Some(pos) = entity::world(lua).get(unit).filter(|e| !e.destroyed).map(|e| e.position()) else { continue };
        match (kind, target) {
            // A load onto a ferry beacon waits there (`ferry::waits`).
            (K::TransportLoadUnits, CommandTarget::Entity(_)) if waiting.binary_search(&(unit, id)).is_ok() => {}
            // An air transport on the load order it joined: it picks its
            // cargo up.
            (K::TransportLoadUnits, CommandTarget::Entity(transport)) if pickup && transport == unit => {
                pick_up(lua, unit, id)?;
            }
            // Cargo of a pick-up gathers (`movement`) and rises on the
            // transport's beam ([`pick_up`]); its order ends once aboard.
            (K::TransportLoadUnits, CommandTarget::Entity(_)) if pickup => {
                if entity::world(lua).get(unit).is_some_and(|e| e.attachment.is_some()) {
                    pop(lua, unit);
                }
            }
            // The passenger walks to the transport (`movement`); aboard once
            // in reach.
            (K::TransportLoadUnits, CommandTarget::Entity(transport)) => {
                load_aboard(lua, transport, unit, id, false)?;
            }
            // The transport flies out to the passenger (`movement`); it
            // boards once the transport is in reach. The transport owns
            // this order, so it ends on the outcome: aboard, gone, or no
            // room (else it would wait forever, crying full every tick).
            (K::TransportReverseLoadUnits, CommandTarget::Entity(passenger)) => {
                if entity::world(lua).get(passenger).is_none_or(|e| e.destroyed || e.attachment.is_some()) {
                    pop(lua, unit);
                    continue;
                }
                if load_aboard(lua, unit, passenger, id, true)? != Boarding::Waiting {
                    pop(lua, unit);
                }
            }
            // A unit picked from a transport's cargo holds the
            // unload-specific order with it until let off ([`to_unload`]).
            (K::TransportUnloadSpecificUnits, CommandTarget::Ground(_)) if transported_by(&entity::world(lua), unit).is_some() => {}
            // Moho's unload task (`CUnitUnloadUnits`, MohoEngine.dll
            // 0x102100f0) ends at once with nothing aboard (none of the
            // category, unloading specific units); a submerged
            // `SurfacingSub` surfaces before setting off (`surface_tasks`;
            // the movement waits for it).
            (K::TransportUnloadUnits | K::TransportUnloadSpecificUnits, CommandTarget::Ground(p)) => {
                let filter = if kind == K::TransportUnloadSpecificUnits { category.as_ref() } else { None };
                let launching = launches(lua, unit) && lua.app_data_ref::<CarrierLaunches>().is_some_and(|l| l.0.get(&unit).is_some_and(|l| l.command == id));
                if !launching && !passengers(lua, unit).into_iter().any(|c| in_category(lua, c, filter)) {
                    pop(lua, unit);
                    continue;
                }
                if launches(lua, unit) {
                    carrier_launch(lua, unit, kind, id, p)?;
                    continue;
                }
                if submerged(lua, unit) {
                    continue;
                }
                // (Where it found room, `sim::landing`.)
                let p = entity::world(lua).get(unit).and_then(|e| e.unit.as_deref()?.drop_spot.as_deref()).filter(|s| s.0 == id).map_or(p, |s| s.1);
                if xz_dist2(pos, p) > Fx::from_num(9) || !at_hover_height(lua, unit, pos) {
                    continue;
                }
                let who = to_unload(lua, unit, kind, id);
                unload_at(lua, unit, id, &who)?;
            }
            // Bails out of the transport mid-flight (ordered on the
            // passenger); on the ground it is already over.
            (K::DetachFromTransport, _) => {
                // (Owned before detaching: the world borrow must end
                // before `detach` takes it.)
                let parent = entity::world(lua).get(unit).and_then(|e| e.attachment.map(|a| a.parent));
                if let Some(transport) = parent {
                    detach(lua, transport, unit)?;
                }
                pop(lua, unit);
            }
            _ => pop(lua, unit),
        }
    }
    end_loading(lua)?;
    staging(lua)
}

/// Transports flying a ferry route read `Ferrying` (cleared when the route
/// ends); the state pass only runs the delta, in id order.
fn ferry_states(lua: &Lua) {
    use CommandKind as K;
    // A current ferry order, or a route running (its legs queued ahead).
    let ferrying: Vec<EntityId> = match lua.app_data_ref::<Commands>() {
        Some(c) => {
            let mut v = c.units_doing(&[K::Ferry]);
            if let Some(r) = lua.app_data_ref::<crate::engine::api::ferry::FerryRoutes>() {
                v.extend(r.0.keys().copied());
            }
            v.sort_unstable();
            v.dedup();
            v
        }
        None => return,
    };
    let index = match UnitStates::index("Ferrying") {
        Some(i) => i,
        None => return,
    };
    let mut world = entity::world(lua);
    let mut was: Vec<EntityId> = Vec::new();
    for e in world.units() {
        if e.unit.as_deref().is_some_and(|u| u.states.contains(index)) {
            was.push(e.id);
        }
    }
    for id in &ferrying {
        if was.binary_search(id).is_err()
            && let Some(u) = world.get_mut(*id).and_then(|e| e.unit.as_deref_mut()) {
            u.states.set(index, true);
        }
    }
    for id in &was {
        if ferrying.binary_search(id).is_err()
            && let Some(u) = world.get_mut(*id).and_then(|e| e.unit.as_deref_mut()) {
            u.states.set(index, false);
        }
    }
}

/// Which ferry order each ferrying transport has started (its task made).
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct FerryTasks(std::collections::BTreeMap<EntityId, crate::engine::sim::command::CommandId>);

/// Moho's ferry task (`CUnitFerryTask` ctor, MohoEngine.dll 0x101f8b20), as
/// a transport's current order becomes a ferry order: the order's beacon
/// (its focus unit) if it has one; else, if the transport's `AI.BeaconName`
/// names a unit blueprint, that unit for its army at the order's point
/// (identity orientation; `CUnitCommand::CreateCommandFocusUnit` 0x102c36f0)
/// becomes it and the transport hears `OnFerryPointSet`. So one shared ferry
/// order has one beacon, made by its first transport. Orders done take their
/// beacons with them (`~CUnitCommand` 0x102c34e0). In unit id order.
fn ferry_tasks(lua: &Lua) -> LuaResult<()> {
    use CommandKind as K;
    let dropped = lua.app_data_mut::<Commands>().map(|mut c| c.take_dropped_focus()).unwrap_or_default();
    for beacon in dropped {
        if let Some(obj) = entity::object(lua, beacon)?
            && !obj.call_method::<bool>("BeenDestroyed", ())? {
            obj.call_method::<()>("Destroy", ())?;
        }
    }
    let starting: Vec<(EntityId, crate::engine::sim::command::CommandId, Option<EntityId>, CommandTarget)> = {
        let Some(c) = lua.app_data_ref::<Commands>() else { return Ok(()) };
        let ferrying = c.units_doing(&[K::Ferry]);
        let Some(mut tasks) = lua.app_data_mut::<FerryTasks>() else { return Ok(()) };
        tasks.0.retain(|u, _| ferrying.binary_search(u).is_ok());
        ferrying
            .iter()
            .filter_map(|&u| {
                let cmd = c.current(u)?;
                (tasks.0.insert(u, cmd.id) != Some(cmd.id)).then_some((u, cmd.id, cmd.focus, cmd.target))
            })
            .collect()
    };
    for (unit, id, focus, target) in starting {
        // The order's beacon already: the task links it, nothing more. (A
        // beacon made earlier this pass for the same order counts.)
        if focus.is_some() || lua.app_data_ref::<Commands>().and_then(|c| c.get(id)?.focus).is_some() {
            continue;
        }
        let (army, bp_id) = {
            let w = entity::world(lua);
            let Some((army, e)) = w.get(unit).and_then(|e| Some((e.army?, e))) else { continue };
            (army, e.cold.blueprint_id.clone())
        };
        let bp = entity::blueprint_table(lua, crate::engine::api::blueprints::BlueprintKind::Unit, &bp_id)?;
        let beacon = bp.get::<Option<LuaTable>>("AI")?.map(|a| a.get::<Option<String>>("BeaconName")).transpose()?.flatten().map(|n| n.to_lowercase());
        let Some(beacon) = beacon.filter(|n| !n.is_empty() && entity::blueprint_table(lua, crate::engine::api::blueprints::BlueprintKind::Unit, n).is_ok()) else { continue };
        let at = match target {
            CommandTarget::Ground(p) => p,
            CommandTarget::Entity(e) => match entity::world(lua).get(e) {
                Some(e) => e.position(),
                None => continue,
            },
            _ => continue,
        };
        let made = crate::engine::api::unit::spawn_unit(lua, &beacon, army, at, crate::engine::sim::math::FxQuat::IDENTITY)?;
        let made = entity::entity_id(&made)?;
        if let Some(mut c) = lua.app_data_mut::<Commands>()
            && let Some(cmd) = c.get_mut(id) {
            cmd.focus = Some(made);
        }
        ferry_point_set(lua, unit)?;
    }
    Ok(())
}

/// The transport hears `OnFerryPointSet()` (its ferry task starting).
pub(crate) fn ferry_point_set(lua: &Lua, unit: EntityId) -> LuaResult<()> {
    let Some(bp_id) = entity::world(lua).get(unit).filter(|e| !e.destroyed).map(|e| e.cold.blueprint_id.clone()) else { return Ok(()) };
    if let Some(obj) = entity::object(lua, unit)? {
        UnitCallbacks::on_ferry_point_set(lua, &Obj::<moho::Unit>::new(obj), &bp_id)?;
    }
    Ok(())
}

/// Docked aircraft: moho's docked branch of the fuel tick
/// (`CUnitMotion::ProcessFuelLevels`, MohoEngine.dll 0x102982f0), and
/// leaving a pad once refuelled and repaired. Per tick:
/// - refuel `FuelRechargeRate` / `FuelUseTime` / 10 x the platform's
///   `RefuelingMultiplier` (capped at a full tank);
/// - `OnStartRefueling` when the service starts (fuel below full);
/// - damaged: an economy request for `RepairConsumeEnergy` /
///   `RepairConsumeMass`; each time it is paid in full, health +=
///   `RefuelingRepairAmount` / 10 and it asks again (moho stores the request
///   as given, a per-tick amount: the blueprint values are per tick);
/// - fuel above 0.99 and undamaged: the service stops (no callback).
fn staging(lua: &Lua) -> LuaResult<()> {
    let docked: Vec<(EntityId, EntityId)> = {
        let w = entity::world(lua);
        let mut attached = Vec::new();
        w.attached_into(&mut attached);
        attached
            .into_iter()
            .filter_map(|id| w.get(id))
            .filter(|e| !e.destroyed && e.unit.as_deref().is_some_and(|u| u.fuel_use_time > Fx::ZERO))
            .filter_map(|e| e.attachment.map(|a| (e.id, a.parent)))
            .collect()
    };
    let mut started = Vec::new();
    let mut refuelled = Vec::new();
    let mut leaving = Vec::new();
    for (unit, platform) in docked {
        let service = entity::world(lua).get(platform).and_then(|e| e.unit.as_deref()).and_then(|u| u.staging.as_deref().cloned());
        let Some(service) = service else { continue };
        // Docked on a pad, it leaves by itself once refuelled and repaired,
        // for its next order if it has one; until then it stays, whatever
        // is queued (moho's `CUnitRefuel`, state 3, MohoEngine.dll
        // 0x1020be18: fuel over 0.99 and full health, then
        // `TransportDetachUnit`). Held inside a carrier it stays until the
        // carrier unloads: the real game's stored interceptors ordered to
        // move stay aboard (probe_launch). One that came by itself leaves
        // a carrier too (state 1, 0x1020b837).
        let visiting = lua.app_data_ref::<PadTrips>().is_some_and(|t| t.0.contains_key(&unit));
        let serviced = entity::world(lua).get(unit).is_some_and(|e| e.health >= e.max_health && e.unit.as_deref().is_some_and(|u| (visiting || u.stored_in != Some(platform)) && u.fuel_ratio > Fx::from_num(0.99)));
        if serviced {
            leaving.push((unit, platform));
            continue;
        }
        let mut events = lua.app_data_mut::<crate::engine::sim::economy::EconomyEvents>();
        let mut w = entity::world(lua);
        let Some(e) = w.get_mut(unit) else { continue };
        let damaged = e.health < e.max_health;
        let Some(u) = e.unit.as_deref_mut() else { continue };
        let old = u.fuel_ratio;
        if !u.refueling && old < Fx::ONE {
            u.refueling = true;
            started.push(unit);
        }
        let mut heal = Fx::ZERO;
        if let (true, Some(events)) = (damaged, events.as_deref_mut()) {
            let ask = |events: &mut crate::engine::sim::economy::EconomyEvents| events.create(unit, service.repair_energy, service.repair_mass, Fx::ZERO);
            match u.staging_repair {
                None => {
                    u.refueling = true;
                    u.staging_repair = Some(ask(events));
                }
                Some(id) if events.is_done(id) => {
                    events.remove(id);
                    heal = service.repair_amount / Fx::from_num(10);
                    u.staging_repair = Some(ask(events));
                }
                Some(_) => {}
            }
        }
        if u.refueling && old > Fx::from_num(0.99) && !damaged {
            u.refueling = false;
            if let (Some(id), Some(events)) = (u.staging_repair.take(), events.as_deref_mut()) {
                events.remove(id);
            }
        }
        let step = u.fuel_recharge / (u.fuel_use_time * Fx::from_num(10)) * service.refuel_multiplier;
        u.fuel_ratio = (old.max(Fx::ZERO) + step).min(Fx::ONE);
        if old <= Fx::ZERO && u.fuel_ratio > Fx::ZERO {
            refuelled.push(unit);
        }
        e.health = (e.health + heal).min(e.max_health);
    }
    for unit in started {
        if let Some(obj) = object(lua, unit)? {
            UnitCallbacks::on_start_refueling(lua, &obj, "unit")?;
        }
    }
    for unit in refuelled {
        if let Some(obj) = object(lua, unit)? {
            UnitCallbacks::on_got_fuel(lua, &obj, "unit")?;
        }
    }
    for (unit, platform) in leaving {
        if entity::world(lua).get(unit).and_then(|e| e.unit.as_deref()).is_some_and(|u| u.stored_in == Some(platform)) {
            // (A carrier under water keeps them until it's up.)
            if !submerged(lua, platform) {
                release(lua, platform, unit)?;
            }
        } else {
            detach(lua, platform, unit)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::slot_class;

    #[test]
    fn slot_sizes_from_bone_names() {
        // Names from uea0107, uaa0107, uea0104 and xsa0107.
        for (name, class) in [
            ("Left_Attachpoint_sml_02", Some(1)),
            ("Attachpoint_Small_01", Some(1)),
            ("Left_Attachpoint03", Some(1)),
            ("Attachpoint_Med_01", Some(2)),
            ("Attachpoint_Med01", Some(2)),
            ("Attachpoint_Lrg_02", Some(3)),
            ("Attachpoint_Lrg01", Some(3)),
            ("Attachpoint_Spr01", Some(4)),
            ("Turret_Muzzle", None),
        ] {
            assert_eq!(slot_class(name), class, "{name}");
        }
    }
}
