//! Sim -> render snapshots.
//!
//! At the end of each tick, if a renderer is attached (windowed mode only:
//! headless runs never install a sink and pay nothing), the sim packs what
//! the renderer draws into a [`Snapshot`] and offers it on a bounded channel.
//! The sim never blocks: if the renderer is behind, the snapshot is dropped.
//! Snapshots hold render-side floats; nothing in them flows back into the
//! sim, so float conversion here can't affect determinism.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};

use crate::engine::sim::entity::{CollisionShape, EntityKind, EntityWorld};
use crate::engine::sim::terrain::Terrain;

mod fog;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewKind {
    Unit,
    Structure,
    Prop,
    Projectile,
    /// A killed unit still in the world (a plane falling, a wreck sinking,
    /// a death animation): drawn, but no longer a unit to the interface: no
    /// strategic icon, bars or order lines, not selectable, and gone from
    /// the selection and the user layer (`UserUnit:IsDead()`).
    Dying,
    Other,
}

impl ViewKind {
    /// A live unit (a structure too): not a `Dying` one.
    pub fn is_unit(self) -> bool {
        matches!(self, ViewKind::Unit | ViewKind::Structure)
    }
}

/// One drawable entity.
#[derive(Clone, Copy, Debug)]
pub struct EntityView {
    pub id: u32,
    pub kind: ViewKind,
    /// Army index (1-based), 0 = none.
    pub army: u32,
    pub position: [f32; 3],
    /// Quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// Collision volume: centre offset (entity frame) and half extents.
    /// All zero: not clickable (an upgrade's unit, built inside the
    /// structure with no collision: clicks and its icon go to the builder).
    pub center: [f32; 3],
    pub half: [f32; 3],
    /// 0..1.
    pub health: f32,
    /// Its maximum health now (`GetMaxHealth`: a buff or script may have
    /// changed it from the blueprint's).
    pub max_health: f32,
    /// Its build rate now (`GetBuildRate`: an enhancement, buff or
    /// veterancy may have changed it from the blueprint's); 0 if not a unit.
    pub build_rate: f32,
    /// 0..1 (1 = finished).
    pub build: f32,
    /// 0..1 of its current job (`GetWorkProgress`: building, an upgrade, an
    /// enhancement, a silo missile, reclaim, capture); 0 = none.
    pub work: f32,
    /// Its shield's strength, 0..1 (`SetShieldRatio`); -1 = no shield.
    pub shield: f32,
    /// Its fuel, 0..1 (`GetFuelRatio`); -1 = it uses none (no
    /// `FuelUseTime`). Render-side: the lifebars' second bar.
    pub fuel: f32,
    /// Index into [`Snapshot::blueprints`] (`u32::MAX` = unknown); for a
    /// projectile, its strategic icon (`Snapshot::new_projectile_icons`).
    pub blueprint: u32,
    /// Index of its mesh in the snapshots' `new_meshes` (`u32::MAX` = none).
    pub mesh: u32,
    /// Mesh scale per axis (blueprint `Display.UniformScale`, or `SetScale`).
    pub scale: [f32; 3],
    /// Its bone poses: `Snapshot::poses[pose_start..pose_start + pose_len]`.
    pub pose_start: u32,
    pub pose_len: u32,
    /// What the viewing army knows of it (fog of war).
    pub sighting: Sighting,
    /// Not selectable: a unit still being built attached to its builder (a
    /// factory's, a carrier's), or an upgrade's unfinished structure
    /// (`BeingUpgraded`), as moho's interface won't pick or select either
    /// until it's finished; a click goes to the factory or old structure.
    pub in_builder: bool,
    /// A finished unit attached to another (carried by a transport, on a
    /// carrier): moho's lifebars skip it unless the profile's
    /// `show_attached_unit_lifebars` is on.
    pub attached: bool,
    /// Texture scroll (treads): last tick's pair, then this tick's; the
    /// renderer blends them. All zero: none.
    pub scroll: [f32; 4],
    /// What the right-click order reads of a unit beyond the above
    /// ([`order_flags`] bits).
    pub order_flags: u8,
}

/// [`EntityView::order_flags`] bits.
pub mod order_flags {
    /// Can be captured (`SetCapturable`; moho's unit attributes +0x69).
    pub const CAPTURABLE: u8 = 1;
    /// In the `Upgrading` state.
    pub const UPGRADING: u8 = 2;
    /// On fire state 2 (ground fire): the attack mode's ground click gives
    /// it an attack on the ground, not an attack-move (MohoEngine.dll
    /// 0x103e7960 reads UserUnit +0x1b8).
    pub const GROUND_FIRE: u8 = 4;
    /// Paused, or with an ability switched off: what moho draws its pause
    /// badge for (`switched_off`).
    pub const PAUSED: u8 = 8;
    /// Stunned now.
    pub const STUNNED: u8 = 16;
}

/// Is `u` paused, or one of its toggles off? Moho's pause badge
/// (MohoEngine.dll 0x104206e6..0x104207a3): the shield's script bit clear,
/// or the jamming, intel, production, stealth, generic or cloak one set
/// (those bits switch theirs off), each only with its toggle cap. The weapon
/// and special toggles don't count.
fn switched_off(u: &crate::engine::sim::entity::UnitData) -> bool {
    const SHIELD: u32 = 1;
    const OFF_WHEN_SET: u32 = 1 << 2 | 1 << 3 | 1 << 4 | 1 << 5 | 1 << 6 | 1 << 8;
    let bits = u.script_bits as u32;
    u.paused || u.toggle_caps & SHIELD & !bits != 0 || u.toggle_caps & bits & OFF_WHEN_SET != 0
}

/// [`Snapshot::blueprint_order_categories`] bits: the categories moho's
/// right-click order asks of the unit under the cursor (MohoEngine.dll
/// 0x103e7a40).
pub mod order_categories {
    pub const RECLAIMABLE: u16 = 1;
    pub const RECLAIMFRIENDLY: u16 = 2;
    pub const FACTORY: u16 = 4;
    pub const CAMPAIGNGATE: u16 = 8;
    pub const COMMAND: u16 = 16;
    pub const CANTRANSPORTCOMMANDER: u16 = 32;
    pub const AIRSTAGINGPLATFORM: u16 = 64;
    pub const TRANSPORTATION: u16 = 128;
    pub const TELEPORTATION: u16 = 256;
    pub const FERRYBEACON: u16 = 512;
    pub const TRANSPORTFOCUS: u16 = 1024;
    pub const EXPERIMENTAL: u16 = 2048;
    /// Not a category: `Physics.MotionType` is `RULEUMT_Air` (an air unit).
    pub const AIR: u16 = 4096;
}

impl EntityView {
    /// A unit the interface knows (a `UserUnit`): live and identified. A
    /// killed unit still falling or sinking isn't (`UserUnit:IsDead()`),
    /// nor is a radar blip.
    pub fn is_interface_unit(&self) -> bool {
        self.kind.is_unit() && self.sighting != Sighting::Blip
    }

    /// This view (the latest snapshot's) as a frame `alpha` (0..1) of the
    /// way from the last snapshot draws it: from `before` (its view then),
    /// or, launched since, from `launched` (where it was fired from).
    /// Position and rotation; the rest is the latest's.
    pub fn blended(mut self, before: Option<&EntityView>, launched: Option<[f32; 3]>, alpha: f32) -> EntityView {
        let lerp = |a: [f32; 3], b: [f32; 3]| [0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * alpha);
        if let Some(p) = before {
            self.position = lerp(p.position, self.position);
            self.rotation = glam::Quat::from_array(p.rotation).slerp(glam::Quat::from_array(self.rotation), alpha).to_array();
        } else if let Some(from) = launched {
            // Launched this tick: it already flew a tick, so lerp it from
            // its muzzle.
            self.position = lerp(from, self.position);
        }
        self
    }
}

/// The views of `latest` (id order) each with its view in `previous` (id
/// order), if it had one: one walk over both.
pub fn paired<'a>(latest: &'a [EntityView], previous: &'a [EntityView]) -> impl Iterator<Item = (&'a EntityView, Option<&'a EntityView>)> + 'a {
    let mut j = 0;
    latest.iter().map(move |e| {
        while j < previous.len() && previous[j].id < e.id {
            j += 1;
        }
        (e, previous.get(j).filter(|p| p.id == e.id))
    })
}

/// A copy of the props by id ([`apply_props`]): changes are many a tick in
/// a battle (wrecks, crushed trees) to tens of thousands of props, which a
/// sorted list would shift its tail for, each.
pub type Props = std::collections::BTreeMap<u32, EntityView>;

/// Brings a copy of the props up to date with `snap`: every prop in a
/// session's first snapshot, then the changes. Each side of the renderer
/// keeps its own copy, so a snapshot carries props only as they change
/// (see [`Snapshot::props`]).
pub fn apply_props(props: &mut Props, snap: &Snapshot) {
    if let Some(all) = &snap.props {
        *props = all.iter().map(|e| (e.id, *e)).collect();
    }
    for &(id, view) in &snap.prop_changes {
        match view {
            Some(v) => drop(props.insert(id, v)),
            None => drop(props.remove(&id)),
        }
    }
}

/// Another army's unit as one army's player sees it (see
/// [`Snapshot::sightings`]). A blip has no army or blueprint (`0`,
/// `u32::MAX`); a jammer's fake is a blip with id 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SeatSighting {
    pub id: u32,
    pub army: u32,
    /// Blueprint index (as [`EntityView::blueprint`]).
    pub blueprint: u32,
    pub position: [f32; 3],
    pub sighting: Sighting,
}

/// A jammer's fake radar contact as the view army sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FakeBlip {
    pub position: [f32; 3],
    /// The jammer's blueprint index (as [`EntityView::blueprint`]): fakes
    /// show the jammer's own contact shape.
    pub blueprint: u32,
}

/// How the viewing army knows an entity it is shown (fog of war; see
/// [`DebugRequest::view`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sighting {
    /// Seen now (or its own side's, or no fog): drawn as it is.
    #[default]
    Seen,
    /// A radar / sonar contact it doesn't see: only an unidentified
    /// strategic icon at its position (no mesh, no blueprint for the
    /// interface).
    Blip,
    /// A structure seen before and out of sight now: its last-seen state
    /// (it may be gone).
    Remembered,
    /// A unit seen before, out of sight now but on radar / sonar: its full
    /// strategic icon in its army's colour (no mesh for a mobile unit; a
    /// structure is its remembered state). FAF probe `probe_intel_icons`.
    Identified,
}

/// The fog of war texture's changes (see [`Snapshot::fog`]).
#[derive(Clone, Debug, PartialEq)]
pub enum FogUpdate {
    /// No fog: the whole map shows clear (fog off, an observer, `'none'`).
    Off,
    /// The intel grid's fog levels (`vision::fog_level`, one byte a cell,
    /// row-major): `cols` x `rows` cells of `cell` world units; `bands` are
    /// runs of changed rows `(first row, rows' bytes)`. `full`: the bands
    /// cover every row (a new view: the renderer reallocates).
    Grid { cols: u32, rows: u32, cell: f32, full: bool, bands: Vec<(u32, Vec<u8>)> },
}

/// A vision source of the view army's side (see [`Snapshot::vision`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VisionSource {
    pub id: u32,
    /// World x, z.
    pub position: [f32; 2],
    /// Vision radius, whole world units.
    pub radius: f32,
}

/// A timed splat for the renderer (see [`Snapshot::splats`]).
#[derive(Clone, Debug, PartialEq)]
pub struct GroundSplat {
    /// Full texture path (shared: one per texture, not per splat).
    pub texture: Arc<str>,
    pub centre: [f32; 3],
    pub heading: f32,
    pub size: [f32; 2],
    /// Sim tick it was made on.
    pub created: u64,
    /// Seconds.
    pub duration: f32,
    /// Camera depth it's drawn to (`lodParam`).
    pub lod: f32,
    /// Seen by this army's allies only (`None`: everyone).
    pub army: Option<u32>,
}

/// One change to an entity's rest pose, from a manipulator (or a hidden
/// bone). Applied in order: clips set bone poses, the rest compose on top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PoseOp {
    /// Plays `clip` (index into the snapshots' `new_clips`) at `time`
    /// seconds of `duration`.
    Clip { clip: u32, time: f32, duration: f32, looping: bool },
    /// Turns `bone` about its local `axis`.
    Rotate { bone: u32, axis: [f32; 3], radians: f32 },
    /// Moves `bone` by `offset` (mesh units, parent frame).
    Translate { bone: u32, offset: [f32; 3] },
    Hide { bone: u32 },
    /// Puts `bone` at `position` / `rotation` (`[x, y, z, w]`) in the
    /// entity's mesh space, whatever its parents do (a bone following
    /// another entity: `AttachBoneToEntityBone`); its children follow it.
    Place { bone: u32, position: [f32; 3], rotation: [f32; 4] },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectViewKind {
    Emitter,
    Light,
    Trail,
    Beam,
}

/// A live particle effect (`moho.IEffect`), render-only.
#[derive(Clone, Copy, Debug)]
pub struct EffectView {
    pub id: u32,
    pub kind: EffectViewKind,
    /// Index into the snapshots' `new_effect_assets`: the blueprint path
    /// (lights and textured beams: the texture).
    pub asset: u32,
    /// Lights: the ramp texture (`u32::MAX` = none).
    pub ramp: u32,
    /// Army (1-based), 0 = none.
    pub army: u32,
    /// The entity and bone it spawned at (`u32::MAX` = none / origin), so
    /// the renderer can place it on the posed, interpolated bone; followed
    /// every frame if `attached`, else only where it started.
    pub entity: u32,
    pub bone: u32,
    pub attached: bool,
    /// Offset in the bone's frame (`OffsetEmitter`).
    pub offset: [f32; 3],
    /// Where it emits from now (attached: its entity's rest-pose bone, plus
    /// offset; the renderer's fallback).
    pub position: [f32; 3],
    /// That bone's world orientation `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// Beams: the far end.
    pub end: [f32; 3],
    pub scale: f32,
    /// Sim tick it was created on.
    pub created: u64,
    /// Overrides from Lua (NaN = blueprint value): lifetime, repeat time,
    /// beam length, beam thickness, light size.
    pub params: [f32; 5],
    /// Its curve overrides: `Snapshot::effect_curves[curves_start..+curves_len]`.
    pub curves_start: u32,
    pub curves_len: u32,
    /// Its entity was destroyed this tick: this is its last view, at the
    /// entity's final transform (a trail lays its last segment there).
    pub ended: bool,
}

/// A `SetEmitterCurveParam` override: curve (`effect_bp::CurveId` index),
/// constant value and random range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectCurve {
    pub curve: u8,
    pub value: f32,
    pub range: f32,
}

/// A pose op and the manipulator it came from (`u32::MAX`: hidden bone),
/// to pair it with the previous snapshot's for interpolation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub source: u32,
    pub op: PoseOp,
}

/// Heightfield for the terrain mesh.
#[derive(Debug)]
pub struct TerrainView {
    pub width: u32,
    pub height: u32,
    /// `(width + 1) x (height + 1)` samples, row-major.
    pub heights: Vec<f32>,
    pub water: Option<f32>,
    /// VFS path of the `.scmap`, for the renderer to read its textures,
    /// lighting and decals.
    pub map: Option<String>,
}

/// The loaded map's `.scmap` path (render plumbing; the sim never reads it).
pub struct MapPath(pub String);

/// Game speed, set by the renderer and read by the real-time sim loop. It
/// only paces wall-clock time between ticks; the ticks themselves are
/// identical at any speed.
#[derive(Debug)]
pub struct SimControl {
    /// Percent of normal speed (100 = 10 ticks/s); `MAX` = no waiting.
    speed: std::sync::atomic::AtomicU32,
    paused: std::sync::atomic::AtomicBool,
    /// The sim stops before stepping past this tick (`--screenshot-tick`),
    /// so the frame is captured at exactly that tick whatever the speed or
    /// window start-up time. `u64::MAX` = never.
    hold_at: std::sync::atomic::AtomicU64,
    /// A networked game's speed, as everyone applied it (percent); 0 when
    /// not networked. `speed` is then only this player's request: changes
    /// travel as commands and apply on every client at the same tick
    /// (`net::lockstep::apply_game_speed`).
    agreed: std::sync::atomic::AtomicU32,
    /// Who changed the speed last: their `GetSessionClients()` index
    /// (1-based), for FAF's "adjusting game speed" message.
    changed_by: std::sync::atomic::AtomicU32,
    /// The speed the game actually runs at (percent; 0 until known): the
    /// agreed or set one, capped by the slowest machine in a networked
    /// game, and as measured when running flat out ("max").
    effective: std::sync::atomic::AtomicU32,
    /// The player left the session (the interface's `SessionEndGame`: the
    /// score screen, quitting): this client's sim ends its game with one
    /// last tick.
    left: std::sync::atomic::AtomicBool,
    /// A networked game whose lobby fixed the game speed (`normal`, `fast`):
    /// the speed selector is off.
    speed_fixed: std::sync::atomic::AtomicBool,
    /// The renderer is done with the session (back to the main menu, or
    /// launching another): the real-time loop returns and the engine
    /// thread starts the next session.
    closed: std::sync::atomic::AtomicBool,
}

impl SimControl {
    pub const MAX: u32 = u32::MAX;
    /// Speed steps for `+` / `-`, percent.
    pub const STEPS: [u32; 8] = [25, 50, 100, 200, 400, 800, 1600, Self::MAX];

    pub fn new(speed: u32) -> Arc<Self> {
        Arc::new(Self { speed: speed.into(), paused: false.into(), hold_at: u64::MAX.into(), agreed: 0.into(), changed_by: 1.into(), effective: 0.into(), left: false.into(), speed_fixed: false.into(), closed: false.into() })
    }

    pub fn speed(&self) -> u32 {
        self.speed.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_speed(&self, percent: u32) {
        self.speed.store(percent.max(1), std::sync::atomic::Ordering::Relaxed);
    }

    /// A networked game's applied speed (percent), `None` when not networked.
    pub fn agreed(&self) -> Option<u32> {
        Some(self.agreed.load(std::sync::atomic::Ordering::Relaxed)).filter(|&p| p != 0)
    }

    /// Everyone applied speed `percent`, asked for by session client `by`
    /// (1-based): the request becomes it too.
    pub fn set_agreed(&self, percent: u32, by: u32) {
        self.changed_by.store(by, std::sync::atomic::Ordering::Relaxed);
        self.agreed.store(percent.max(1), std::sync::atomic::Ordering::Relaxed);
        self.set_speed(percent);
    }

    /// The speed the game runs at, as players see it: the agreed one in a
    /// networked game, else the set one.
    pub fn shown(&self) -> u32 {
        self.agreed().unwrap_or_else(|| self.speed())
    }

    /// The speed the game actually runs at (percent), as the sim loop last
    /// paced or measured it; else the shown one (`MAX` only then: a
    /// measured speed is a number).
    pub fn effective(&self) -> u32 {
        self.measured().unwrap_or_else(|| self.shown())
    }

    /// The speed the sim loop last paced or measured (percent), `None`
    /// before it knows.
    pub fn measured(&self) -> Option<u32> {
        Some(self.effective.load(std::sync::atomic::Ordering::Relaxed)).filter(|&p| p != 0)
    }

    /// The sim loop's actual speed ([`RateMeter::actual`]): a number, never
    /// `MAX` ("max" is a speed asked for, not one run at).
    pub fn set_effective(&self, percent: u32) {
        debug_assert_ne!(percent, Self::MAX, "an actual speed is measured, not max");
        self.effective.store(percent.clamp(1, Self::MAX - 1), std::sync::atomic::Ordering::Relaxed);
    }

    /// The game speed as the interface sees it, in moho steps: the one
    /// asked for (`GetGameSpeed`, FAF's clock's first number) and the one
    /// the game runs at (`GetSimRate`, the second). "Max" is asked for as
    /// [`Self::MAX_STEP`] (the keys step up to it one at a time); the
    /// actual one is what the sim loop measured (below 0 when slower than real time), and until
    /// it has measured anything, the one asked for.
    pub fn interface_steps(&self) -> (i32, i32) {
        let asked = Self::step_of(self.shown());
        (asked, self.measured().map_or(asked.min(Self::MOHO_MAX_STEP), Self::step_of))
    }

    /// The session client (1-based) who changed the speed last.
    pub fn changed_by(&self) -> u32 {
        self.changed_by.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn paused(&self) -> bool {
        self.paused.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_paused(&self, on: bool) {
        self.paused.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// The lobby fixed the game speed (a networked game).
    pub fn speed_fixed(&self) -> bool {
        self.speed_fixed.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_speed_fixed(&self, on: bool) {
        self.speed_fixed.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// The player left the session (`SessionEndGame`).
    pub fn left(&self) -> bool {
        self.left.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn leave(&self) {
        self.left.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The renderer is done with the session ([`Self::close`]).
    pub fn closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Ends the session: its sim runs no more ticks and the engine thread
    /// moves on to the next launch.
    pub fn close(&self) {
        self.leave();
        self.closed.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// A new session starts on this control: the last one's state (left,
    /// closed, paused, a networked game's agreed speed) goes; the speed
    /// asked for and a hold stay.
    pub fn begin_session(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.left.store(false, Relaxed);
        self.closed.store(false, Relaxed);
        self.paused.store(false, Relaxed);
        self.agreed.store(0, Relaxed);
        self.changed_by.store(1, Relaxed);
        self.effective.store(0, Relaxed);
    }

    pub fn hold_at(&self) -> u64 {
        self.hold_at.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_hold_at(&self, tick: u64) {
        self.hold_at.store(tick, std::sync::atomic::Ordering::Relaxed);
    }

    /// One moho step faster (`up`) or slower: rate x10^(1/10), as
    /// `WLD_IncreaseSimRate` / `WLD_DecreaseSimRate`.
    pub fn step_moho(&self, up: bool) {
        let step = Self::step_of(self.speed());
        self.set_speed(Self::percent_of(if up { step + 1 } else { step - 1 }));
    }

    /// The step past which the speed is "max" (as fast as the machines
    /// go): 10^(77/10) times normal no longer fits a percent.
    pub const MAX_STEP: i32 = 77;

    /// Moho's fastest step (10x): how the interface sees "max".
    pub const MOHO_MAX_STEP: i32 = 10;

    /// Moho's game speed step (0 normal) nearest `percent`: the rate is
    /// 10^(step/10) (`RATE_GameSpeedToRate`, MohoEngine.dll 0x1014a3d0), so
    /// +10 is 10x, +20 100x. Moho stops at -10..=10; we don't: "max" is
    /// [`Self::MAX_STEP`], and 1% (-20) the slowest.
    pub fn step_of(percent: u32) -> i32 {
        if percent == Self::MAX {
            return Self::MAX_STEP;
        }
        (10.0 * (percent.max(1) as f64 / 100.0).log10()).round() as i32
    }

    /// The speed in percent for moho step `step`: at least 1%, and "max"
    /// from [`Self::MAX_STEP`] up.
    pub fn percent_of(step: i32) -> u32 {
        if step >= Self::MAX_STEP {
            return Self::MAX;
        }
        (100.0 * 10f64.powf(step as f64 / 10.0)).round().max(1.0) as u32
    }

    pub fn label(percent: u32) -> String {
        if percent == Self::MAX { "max".into() } else { format!("{}x", percent as f32 / 100.0) }
    }
}

/// The speed the sim really runs at, measured over at least
/// [`Self::WINDOW`] of ticks (wall-clock time: it paces and reports, never
/// reaches sim state).
#[derive(Debug)]
pub struct RateMeter {
    since: std::time::Instant,
    ticks: u32,
    achieved: Option<u32>,
}

impl RateMeter {
    pub const WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

    pub fn new(now: std::time::Instant) -> Self {
        Self { since: now, ticks: 0, achieved: None }
    }

    /// A pause or hold: the time stopped doesn't count (the last
    /// measurement stays).
    pub fn restart(&mut self, now: std::time::Instant) {
        (self.since, self.ticks) = (now, 0);
    }

    /// A tick ended at `now`.
    pub fn tick(&mut self, now: std::time::Instant) {
        self.ticks += 1;
        let secs = now.saturating_duration_since(self.since).as_secs_f64();
        if secs >= Self::WINDOW.as_secs_f64() {
            // 10 ticks a second is 100%.
            self.achieved = Some(((self.ticks as f64 * 10.0 / secs).round() as u32).clamp(1, SimControl::MAX - 1));
            self.restart(now);
        }
    }

    /// The last measured speed (percent).
    pub fn achieved(&self) -> Option<u32> {
        self.achieved
    }

    /// The actual speed (percent) while pacing at `speed`: the pace,
    /// unless the sim measurably falls short of it (5% slack for timer
    /// jitter), and as measured when running flat out ("max": `None`
    /// until measured, never `MAX`).
    pub fn actual(&self, speed: u32) -> Option<u32> {
        match self.achieved {
            Some(a) if speed == SimControl::MAX || (a as f64) < speed as f64 * 0.95 => Some(a),
            _ if speed == SimControl::MAX => None,
            _ => Some(speed),
        }
    }
}

/// The real-time loop's schedule: every tick has a slot on an absolute
/// timeline, one period after the last one's. A tick that ends late (a slow
/// tick, a sleep that overshot, a coarse OS timer) is owed: the next ones
/// start without waiting until the schedule is met again, so the speed asked
/// for is held on average. The debt is capped at [`Self::MAX_DEBT`], so a
/// long stall (a hitch, a debugger) is forgiven rather than caught up in a
/// burst. Wall-clock time only: it never reaches sim state.
#[derive(Debug)]
pub struct Pacer {
    /// When the next tick's slot starts.
    next: std::time::Instant,
}

impl Pacer {
    /// The most the schedule carries when behind: a quarter of a second
    /// (25 ticks at 10x, 2.5 at normal speed).
    pub const MAX_DEBT: std::time::Duration = std::time::Duration::from_millis(250);

    pub fn new(now: std::time::Instant) -> Self {
        Self { next: now }
    }

    /// Paused, held or flat out: the schedule starts again from `now` (no
    /// debt).
    pub fn restart(&mut self, now: std::time::Instant) {
        self.next = now;
    }

    /// A tick ended at `now`; the next one's slot is `period` after this
    /// one's. Returns when to start it, or `None` to start it now (behind:
    /// the debt, less `excused`, carries up to [`Self::MAX_DEBT`]).
    /// `excused` is time the tick spent not on its own work (a networked
    /// game's wait for players' turns): it isn't owed, as the lockstep paces
    /// against the other players itself.
    pub fn after_tick(&mut self, now: std::time::Instant, period: std::time::Duration, excused: std::time::Duration) -> Option<std::time::Instant> {
        self.next += period;
        let late = now.saturating_duration_since(self.next);
        if late.is_zero() {
            return Some(self.next);
        }
        let owed = late.saturating_sub(excused).min(Self::MAX_DEBT);
        self.next = now.checked_sub(owed).unwrap_or(now);
        None
    }

    /// Waits until `deadline`: sleeps most of the way, then yields for the
    /// last [`Self::SPIN`], so the OS timer's overshoot (about a millisecond
    /// on Windows' high-resolution timer) doesn't land on every tick.
    pub fn wait_until(deadline: std::time::Instant) {
        loop {
            let Some(left) = deadline.checked_duration_since(std::time::Instant::now()).filter(|d| !d.is_zero()) else { return };
            match left.checked_sub(Self::SPIN) {
                Some(sleep) if !sleep.is_zero() => std::thread::sleep(sleep),
                _ => std::thread::yield_now(),
            }
        }
    }

    /// The tail of a wait spent yielding rather than asleep.
    const SPIN: std::time::Duration = std::time::Duration::from_micros(if cfg!(windows) { 1000 } else { 200 });
}

/// What the renderer wants beyond the basics (written by the renderer,
/// read at publish time; it only shapes the snapshot, never the sim).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DebugRequest {
    /// The entity shown in the inspector.
    pub selected: Option<u32>,
    /// The player's selection (sorted): their queued orders come back in
    /// [`DebugData::orders`].
    pub selection: Vec<u32>,
    /// The unit whose build queue the construction panel shows, when it
    /// isn't in [`Self::selection`] (a mobile factory's external factory:
    /// FAF shows the selected Fatboy's `GetCreator()` queue): its details
    /// come back in [`DebugData::units`] too.
    pub queue_factory: Option<u32>,
    /// The unit under the cursor: its details, and those of what it
    /// assists (and what that assists), come back in [`DebugData::units`]
    /// too, for the interface's hover panel (moho replicates every unit's).
    pub hovered: Option<u32>,
    /// Shift is held: the command graph shows every unit's orders, not just
    /// the selection's (moho draws the whole army's queues while Shift is
    /// down). [`DebugData::orders`] then also carries every unit of
    /// [`Self::view`]'s army with orders (every army's for observers).
    pub all_orders: bool,
    pub paths: bool,
    pub weapon_ranges: bool,
    /// Nav grid layer to show: 0 land, 1 hover, 2 naval, 3 amphibious.
    pub nav_layer: Option<u8>,
    /// Show the threat map as seen by this army (Overall threat of enemies).
    pub threat_army: Option<u32>,
    /// Who the player sees and hears as: every interface driver hands over
    /// its focus army each frame ([`View::of_focus_army`]). While fog of
    /// war is on (the game's `FogOfWar` option isn't `'none'`) snapshots
    /// for an army carry only what its side knows (see [`Sighting`],
    /// [`Snapshot::fog`]) and world sounds it can't see are dropped, as
    /// moho's `FilterSound`. Left [`View::Unset`] it fails safe: fogged for
    /// the army this client plays.
    pub view: View,
    /// Debug: fog of war as this army sees it, whatever the game's option
    /// and the view army: its vision / radar coverage as the grid overlay,
    /// the snapshot filtered for it, its fake jammer blips ringed.
    pub fog_army: Option<u32>,
    /// Armies whose players' view of the other armies' units the snapshot
    /// carries ([`Snapshot::sightings`]): each army's own fog of war, kept
    /// apart from [`Self::view_army`]'s. The player bot's all-seats mode
    /// (`--player-bot-seats all`), where one interface plays every army.
    pub sightings: Vec<u32>,
    /// Build placement under the cursor (one ghost, or a drag build's line /
    /// a template's structures): may blueprint `.0` be built at `.1`?
    /// Answered in [`Snapshot::placement`], in order (a read-only query: the
    /// sim's `CanBuildStructureAt` rules). Empty: no query.
    pub placement: Vec<(String, [f32; 3])>,
    /// The interface's economy overlay is on (`RenderOverlayEconomy`): each
    /// unit's net economy comes back in [`DebugData::unit_econ`].
    pub econ_overlay: bool,
    /// The renderer's GPU side started over (its graphics device was lost
    /// and made again): the next snapshot carries what only a session's
    /// first ones do ([`Snapshot::resync`]). Taken by the sink.
    pub resync: bool,
}

pub type SharedDebugRequest = Arc<std::sync::Mutex<DebugRequest>>;

/// Who a snapshot is for ([`DebugRequest::view`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum View {
    /// No one said: the army this client plays (the sim's `SetFocusArmy`
    /// army, else its command source's), fogged like any army's view; a
    /// client with no army (a replay, an observer seat) sees everything. A
    /// driver that forgets to hand over its interface's view shows no more
    /// than the player's own army knows, never the whole world.
    #[default]
    Unset,
    /// Sees everything: an observer, or a debug view / test that asks to.
    Observer,
    /// Sees as this army (1-based).
    Army(u32),
}

impl View {
    /// The view of an interface focused on `army` (`None`: an observer).
    pub fn of_focus_army(army: Option<u32>) -> Self {
        army.map_or(View::Observer, View::Army)
    }
}

/// Details of the selected entity.
#[derive(Clone, Debug, Default)]
pub struct Selected {
    pub id: u32,
    pub blueprint: String,
    pub army: u32,
    pub health: (f32, f32),
    pub build: f32,
    pub layer: String,
    pub orders: Vec<String>,
    pub weapons: Vec<String>,
    pub focus: Option<u32>,
    /// Its remaining path; filled only with the paths overlay on.
    pub path: Vec<[f32; 3]>,
    pub speed: f32,
}

/// A grid of values over the map (nav passability 0/1, threat).
#[derive(Clone, Debug, Default)]
pub struct GridOverlay {
    pub cols: u32,
    pub rows: u32,
    /// World units per cell.
    pub cell: f32,
    pub values: Vec<f32>,
    /// Changes when the content changes (renderer re-uploads).
    pub version: u64,
}

/// Bits of a blueprint's `General.CommandCaps` the order UI needs.
pub mod caps {
    pub const MOVE: u16 = 1;
    pub const ATTACK: u16 = 2;
    pub const GUARD: u16 = 4;
    pub const PATROL: u16 = 8;
    pub const RECLAIM: u16 = 16;
    pub const REPAIR: u16 = 32;
    pub const CAPTURE: u16 = 64;
    pub const STOP: u16 = 128;
    /// Can carry others (right-clicking a unit with it selected flies out
    /// to pick it up: `TransportReverseLoadUnits`).
    pub const TRANSPORT: u16 = 256;
    /// Can board a transport (right-clicking one walks it aboard:
    /// `TransportLoadUnits`).
    pub const CALL_TRANSPORT: u16 = 512;
    /// Can dock at an air staging platform (`IssueDockCommand`).
    pub const DOCK: u16 = 1024;
    /// `RULEUCC_*` name of each bit, in bit order.
    pub const NAMES: [&str; 11] = ["Move", "Attack", "Guard", "Patrol", "Reclaim", "Repair", "Capture", "Stop", "Transport", "CallTransport", "Dock"];
}

/// A selected unit's state for the interface (FAF's unit panels).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UnitDetail {
    pub id: u32,
    /// Its queue, front first: (`CommandKind` number, blueprint, count, where).
    pub commands: Vec<(u8, Option<String>, u32, [f32; 3])>,
    /// A factory's command queue (its rally orders), front first:
    /// (`CommandKind` number, where).
    pub factory_commands: Vec<(u8, [f32; 3])>,
    pub focus: Option<u32>,
    pub fuel: f32,
    pub fire_state: i32,
    pub script_bits: u16,
    pub paused: bool,
    /// Overcharge auto-fire paused (`SetOverchargePaused`).
    pub overcharge_paused: bool,
    /// Silo missiles (`UserUnit:GetMissileInfo`): nukes being built (a
    /// count: 1 while one is in progress, as moho's integer field; the
    /// progress is `GetWorkProgress`), nuke max storage, nukes stored, then
    /// the same for tactical missiles.
    pub missiles: [f32; 6],
    /// The unit that made it (a pod's carrier, an external factory's
    /// unit): `UserUnit:GetCreator`.
    pub creator: Option<u32>,
    /// `SetAutoMode` / `SetAutoSurfaceMode`.
    pub auto_mode: bool,
    pub auto_surface: bool,
    /// Under water in the Sub layer (`GetIsSubmerged`).
    pub submerged: bool,
    /// Units carried or docked on it, id order (`GetAttachedUnitsList`).
    pub cargo: Vec<u32>,
    /// Units guarding or repairing it now, id order (`GetAssistingUnitsList`).
    pub assisters: Vec<u32>,
    /// Stunned now (`UserUnit:IsStunned`).
    pub stunned: bool,
    /// The unit its current Guard order guards (`GetGuardedEntity`).
    pub guarding: Option<u32>,
    /// Blueprints its `BuildableCategory` allows but build restrictions
    /// forbid now (sorted ids).
    pub restricted: Vec<String>,
    /// Its command and toggle caps now, when a script has changed them from
    /// the blueprint's (`AddCommandCap`, `RemoveToggleCap`, ...).
    pub caps: Option<(u32, u32)>,
    /// Unit statistics (`SetStat` / `UpdateStat`: veterancy level and
    /// experience, mass reclaimed, ...), name order, for the interface's
    /// `UserUnit:GetStat`.
    pub stats: Vec<(String, f32)>,
}

/// One queued order of a selected unit, where it leads.
#[derive(Clone, Debug, PartialEq)]
pub struct OrderMarker {
    /// `CommandKind` number.
    pub kind: u8,
    /// The command: units sharing an order share its waypoint.
    pub command: u32,
    /// Where that unit is headed: the target, plus its formation slot.
    pub at: [f32; 3],
    /// The order's waypoint (the target itself; the command graph's node).
    pub node: [f32; 3],
    /// A mobile build's site: the structure's build skirt in world XZ
    /// (x0, z0, x1, z1).
    pub site: Option<[f32; 4]>,
    /// A mobile build's structure blueprint (lowercase).
    pub blueprint: Option<String>,
    /// Seconds until the unit gets here (and, for a build, finishes it).
    pub eta: f32,
    /// The unit the order is on (attack, guard, repair...); `None` on the
    /// ground.
    pub target: Option<u32>,
    /// Its waypoint may be dragged (`SetCommandTarget`): not an order on a
    /// prop, nor a mobile build whose structure is started.
    pub movable: bool,
}

/// What a blueprint's build ghost draws ([`Snapshot::blueprint_meshes`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GhostMesh {
    /// The mesh's render index (`u32::MAX`: none, or not a buildable
    /// blueprint).
    pub mesh: u32,
    pub scale: f32,
    /// Over water it's built on the seabed, not the surface
    /// (`layer::stands_under_water`).
    pub under_water: bool,
}

impl GhostMesh {
    const NONE: Self = Self { mesh: u32::MAX, scale: 1.0, under_water: false };
}

/// A queued mobile build whose structure isn't started ([`DebugData::queued_builds`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QueuedBuild {
    /// The build command (several units may share it).
    pub command: u32,
    /// The structure's blueprint index ([`Snapshot::blueprints`]).
    pub blueprint: u32,
    /// The site (the command's target).
    pub position: [f32; 3],
}

#[derive(Clone, Debug, Default)]
pub struct DebugData {
    pub selected: Option<Selected>,
    /// Queued orders of the selected units (`DebugRequest::selection`).
    pub orders: Vec<(u32, Vec<OrderMarker>)>,
    /// Every queued mobile build of the view army's units (every army's for
    /// observers) not started yet, by command: the base game draws each as a
    /// ghost, selected or not, Shift or not.
    pub queued_builds: Vec<QueuedBuild>,
    /// The selected units' state for the interface.
    pub units: Vec<UnitDetail>,
    /// With [`DebugRequest::econ_overlay`]: (unit, net mass a second, net
    /// energy a second) of every unit whose orders the player sees (moho's
    /// economy overlay shows them), produced less consumed; units with
    /// neither left out.
    pub unit_econ: Vec<(u32, [f32; 2])>,
    /// (unit, its economy a second: [`unit_econ`]) of every unit whose
    /// orders the player sees, and of the selected ones, in id order; units
    /// with none left out. The interface's `GetEconData`.
    pub econ: Vec<(u32, [f32; 6])>,
    /// (unit, what it works on, paused) of the same units, in id order;
    /// those neither working nor paused left out. The interface's
    /// `UserUnit:GetFocus` and `GetIsPaused`.
    pub jobs: Vec<(u32, Option<u32>, bool)>,
    /// (unit, remaining waypoints from its position).
    pub paths: Vec<(u32, Vec<[f32; 3]>)>,
    /// (unit, max range) per weapon.
    pub ranges: Vec<(u32, f32)>,
    pub grid: Option<Arc<GridOverlay>>,
    /// The scripts' debug canvas this beat (`DrawLine` / `DrawCircle`).
    pub draw: crate::engine::api::debug_draw::DebugDraw,
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub tick: u64,
    /// The sim's own tick (`GetGameTick`), the clock effects are timed in.
    pub sim_tick: u64,
    /// How many of the commands the local renderer sent (`OrderSender::sent`)
    /// have had their tick run by this snapshot: applied, refused or dropped.
    /// The renderer stops drawing an order ahead of the sim from here.
    pub local_acked: u64,
    /// Wall time the sim spent on this tick, ms, up to sending this
    /// snapshot, and on the last one after sending its own (display only:
    /// measured outside sim state, never fed back into it).
    pub tick_ms: f32,
    pub entities: Vec<EntityView>,
    /// Present when the terrain changed since the last snapshot (and in the
    /// first one).
    pub terrain: Option<Arc<TerrainView>>,
    /// Blueprint ids by index; sent with the first snapshot.
    pub blueprints: Option<Arc<Vec<String>>>,
    /// Resource deposits (type 1 mass / 2 hydrocarbon, x, z, size); with
    /// the first snapshot, for the interface's `GetDepositsAroundPoint`.
    pub deposits: Option<Arc<Vec<(u8, f64, f64, f64)>>>,
    /// Each blueprint's [`caps`] bits (same index), with `blueprints`.
    pub blueprint_caps: Option<Arc<Vec<u16>>>,
    /// Each blueprint's [`order_categories`] bits (same index).
    pub blueprint_order_categories: Option<Arc<Vec<u16>>>,
    /// Each blueprint's cargo-slot classes (bit `class - 1`), cargo class
    /// and `ClassGenericUpTo`, same index: the cursor's load orders where
    /// boarding can work.
    pub blueprint_transport: Option<Arc<Vec<(u8, u8, u8)>>>,
    /// Each blueprint's drag-selection priority (`General.SelectionPriority`,
    /// 1 = highest), bit 7 set for `LOWSELECTPRIO` units (priority 6 while
    /// being built: FAF's exe patch), same index.
    pub blueprint_selection_priority: Option<Arc<Vec<u8>>>,
    /// Each blueprint's `UNSELECTABLE` category, same index: such units
    /// (FAF's Cybran build bots) aren't picked by the mouse, for a click,
    /// a drag or the rollover.
    pub blueprint_unselectable: Option<Arc<Vec<bool>>>,
    /// Each blueprint's `StrategicIconName` (empty: none), same index.
    pub blueprint_icons: Option<Arc<Vec<String>>>,
    /// The stock icon name each blueprint's radar contact takes its shape
    /// from ([`contact_icon`]; empty: no icon), same index.
    pub blueprint_contacts: Option<Arc<Vec<String>>>,
    /// Each blueprint's `Display.IconFadeInZoom`: the camera zoom from
    /// which its strategic icon shows (over the mesh, while that still
    /// draws), same index.
    pub blueprint_icon_zoom: Option<Arc<Vec<f32>>>,
    /// Each blueprint's strategic icon draw layer ([`icon_layer`]), same index.
    pub blueprint_icon_layer: Option<Arc<Vec<u8>>>,
    /// Timed splats made since the last delivered snapshot (FAF's tread
    /// marks and footprints): the renderer lays and fades them.
    pub splats: Vec<GroundSplat>,
    /// Each buildable blueprint's [`GhostMesh`] (same index).
    pub blueprint_meshes: Option<Arc<Vec<GhostMesh>>>,
    /// Each blueprint's selection bracket: `SelectionSizeX`, `SelectionSizeZ`,
    /// `SelectionThickness`, `SelectionCenterOffsetX/Y/Z` (same index; zeros
    /// without them).
    pub blueprint_selection: Option<Arc<Vec<[f32; 6]>>>,
    /// Each blueprint's pick and drag-selection box fields:
    /// `SelectionMeshUseTopAmount` (0), `SelectionYOffset` (0.5),
    /// `SelectionMeshScaleX/Y/Z` (1) (moho's defaults, REntityBlueprint ctor
    /// 0x10100840).
    pub blueprint_pick: Option<Arc<Vec<[f32; 5]>>>,
    /// Each blueprint's lifebar: `LifeBarSize` (width), `LifeBarHeight`,
    /// `LifeBarOffset` (towards the bottom of the screen), in world units,
    /// moho's defaults filled in (same index; width -1 for `LifeBarRender =
    /// false`).
    pub blueprint_lifebars: Option<Arc<Vec<[f32; 3]>>>,
    /// Each blueprint's build skirt about its position (`x0, z0, x1, z1`,
    /// world XZ offsets; same index; none for mobile units): placing a
    /// structure outlines the skirts of those around it.
    pub blueprint_skirts: Option<Arc<Vec<Option<[f32; 4]>>>>,
    /// Each blueprint's ranges for the strategic range overlays: (kind, an
    /// index into [`RANGE_KINDS`], min radius, max radius).
    pub blueprint_ranges: Option<Arc<Vec<Vec<(u8, f32, f32)>>>>,
    /// Each blueprint's assist range for its placement ghost:
    /// `AI.GuardScanRadius` when `AI.ShowAssistRangeOnSelect`, else 0.
    pub blueprint_assist_range: Option<Arc<Vec<f32>>>,
    /// Each blueprint's `Physics.Elevation` (same index; 0 when unset):
    /// how high above the surface the formation preview shows it.
    pub blueprint_elevation: Option<Arc<Vec<f32>>>,
    /// The answers to [`DebugRequest::placement`], in its order: each query,
    /// the skirt there (world XZ `x0, z0, x1, z1`, if the blueprint has one)
    /// and whether the structure may be built there.
    pub placement: Vec<(String, [f32; 3], Option<[f32; 4]>, bool)>,
    /// The sim's ground decals and splats (tarmacs, deposit markers,
    /// scorch marks) as map decals, when they changed: corner-placed, full
    /// texture paths. Decals in id order, then splats in creation order.
    pub decals: Option<Arc<Vec<crate::engine::assets::scmap::Decal>>>,
    /// Every live prop's view (id order), in the first snapshot: ~85% of a
    /// map's entities are static props, so `entities` leaves them out
    /// (except props with pose ops or hidden bones) and each side of the
    /// renderer keeps its own copy ([`apply_props`]), apart from the
    /// entities (a posed prop is in both: the snapshot's view is drawn).
    pub props: Option<Arc<Vec<EntityView>>>,
    /// Props changed since the last snapshot (id order): the new view, or
    /// `None` for one gone. Applied to the renderer's copy.
    pub prop_changes: Vec<(u32, Option<EntityView>)>,
    /// Counts this snapshot as queued until the renderer takes it (drop it
    /// on receipt): the sim skips building snapshots the channel can't take.
    pub ticket: Option<Ticket>,
    /// Bone poses of the entities, in entity order.
    pub poses: Vec<Pose>,
    /// Units with orders, ascending (the rest are idle: the interface's
    /// `+idle` selections).
    pub busy: Vec<u32>,
    /// Units carried by a transport or held by a carrier / air staging
    /// (moho's `GetTransportedBy`), with what carries them, by unit id: the
    /// interface selects the carrier instead (`SelectUnits`).
    pub carriers: Vec<(u32, u32)>,
    /// Upgrades completed since the last snapshot (old structure, new one):
    /// the interface moves its selection and control groups to the new one.
    pub upgrades: Vec<(u32, u32)>,
    /// Launches a camera following their launcher follows, since the last
    /// delivered snapshot (`Display.CameraFollowsProjectile`).
    pub camera_follows: Vec<crate::engine::sim::presentation::CameraFollow>,
    /// Projectiles launched since the last delivered snapshot and where
    /// from (id, position), in id order: the renderer lerps a projectile
    /// with no last-snapshot position from its launch point.
    pub launches: Vec<(u32, [f32; 3])>,
    /// Live particle effects, in id order.
    pub effects: Vec<EffectView>,
    pub effect_curves: Vec<EffectCurve>,
    /// Effect blueprint / texture paths first used since the last delivered
    /// snapshot, by index.
    pub new_effect_assets: Vec<(u32, String)>,
    /// The blueprint text of those with no file behind them
    /// (`Presentation::asset_sources`), by index.
    pub new_effect_sources: Vec<(u32, String)>,
    /// Animation clips (VFS paths) first played since the last delivered
    /// snapshot, by index.
    pub new_clips: Vec<(u32, String)>,
    /// Meshes first used since the last delivered snapshot, by index.
    pub new_meshes: Vec<(u32, crate::engine::api::mesh::RenderAsset)>,
    /// Projectile strategic icons first used since the last delivered
    /// snapshot, by index.
    pub new_projectile_icons: Vec<(u32, crate::engine::sim::projectile::ProjectileIcon)>,
    /// The game's file system, for the renderer to load meshes and textures
    /// from; sent with the first snapshot.
    pub vfs: Option<Arc<std::sync::RwLock<crate::engine::vfs::Vfs>>>,
    /// The first snapshot of a session's engine (it carries `vfs`): the
    /// renderer drops the last session's world (entities, meshes, terrain,
    /// effects) before taking it. Every engine numbers its meshes, clips
    /// and effect assets from 0 again.
    pub new_session: bool,
    /// Asked for by [`DebugRequest::resync`]: this snapshot carries again
    /// what the scene is otherwise sent once or as changes (the file
    /// system, every mesh, clip and effect asset so far, the terrain, the
    /// whole prop list, the decals, the whole fog texture), for a scene
    /// that starts from nothing. Not a new session: the numbering goes on.
    pub resync: bool,
    /// The sim's compiled-script cache (prewarmed), sent with `vfs`: the
    /// interface's VM shares it instead of compiling every script again.
    pub script_cache: Option<Arc<crate::engine::lua::script_cache::ScriptCache>>,
    pub debug: DebugData,
    /// Every army's economy (the UI's `GetEconomyTotals`).
    pub economy: Vec<ArmyEconomy>,
    /// The session's armies; with the first snapshot.
    pub armies: Option<Arc<Vec<ArmyInfo>>>,
    /// The army this client plays (its command source's), if any; with
    /// `armies`.
    pub local_army: Option<u32>,
    /// The session's `CheatsEnabled`; with `armies`. Without it an observer
    /// commands nothing: the sim refuses its commands (`OkayToMessWith`).
    pub cheats: bool,
    /// The army this client now views as (1-based; -1: observer) when the
    /// sim's `SetFocusArmy` changed it.
    pub focus_army: Option<i32>,
    /// How every army is shown; with the first snapshot and when it
    /// changed (`SetArmyColor`, `SetArmyShowScore`).
    pub army_display: Option<Arc<Vec<ArmyDisplay>>>,
    /// Every unit's custom name (`SetCustomName`: AI and campaign
    /// commanders), by id; with the first snapshot and when one changed.
    pub custom_names: Option<Arc<Vec<(u32, String)>>>,
    /// The explicit one-way alliances `(from, to, alliance)` (unset pairs
    /// are enemies); when they changed.
    pub alliances: Option<Arc<Vec<(u32, u32, crate::engine::sim::army::Alliance)>>>,
    /// The sim's `ScenarioInfo` (the user layer's `SessionGetScenarioInfo`),
    /// with the playable area added; with the first snapshot.
    pub scenario: Option<Arc<crate::engine::sync::SyncValue>>,
    /// `Sync` tables of the beats since the last delivered snapshot, oldest
    /// first (the user layer's `OnSync`).
    pub sync: Vec<crate::engine::sync::SyncValue>,
    /// World sounds since the last delivered snapshot, oldest first
    /// (`Entity:PlaySound`, weapons): the renderer hands them to the audio
    /// thread. Presentation only.
    pub sounds: Vec<crate::audio::WorldSound>,
    /// Every entity's looping ambient cue now (entity order), at the
    /// entity's position (`Entity:SetAmbientSound`).
    pub ambients: Vec<crate::audio::Ambient>,
    /// The fog of war texture's changes since the last delivered snapshot
    /// (`None`: unchanged).
    pub fog: Option<FogUpdate>,
    /// Fake radar contacts (enemy jammers) the view army believes in now:
    /// on its radar, not known fakes.
    pub fake_blips: Vec<FakeBlip>,
    /// For each army in [`DebugRequest::sightings`]: the other armies'
    /// units as its side knows them (fog of war, remembered structures,
    /// radar contacts, its jammer fakes), as [`Self::entities`] would carry
    /// them with that army as the view army.
    pub sightings: Vec<(u32, Arc<Vec<SeatSighting>>)>,
    /// While fog of war is on: the view army's side's vision sources, in
    /// entity order. The renderer draws the clear ground as their circles,
    /// blended between snapshots as the units are (moho's vision pass), while
    /// what shows of other armies still follows the intel grids.
    pub vision: Vec<VisionSource>,
    /// The game is over (`EndGame` in an earlier tick): the sim no longer
    /// advances. The user layer's `SessionIsGameOver`, `NoteGameOver`.
    pub game_over: bool,
    /// The sim has set `Sync.CampaignMode` (`sync::CampaignMode`): the game
    /// interface is built by it.
    pub campaign_mode: bool,
    /// The sim's counts for the interface's `__EngineStats`.
    pub engine_counts: EngineCounts,
}

/// The sim's counts for the interface's `__EngineStats` (moho's engine
/// statistics tree), this tick: live entities by kind, the whole sim, not
/// the view army's share. Display only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EngineCounts {
    pub units: u32,
    pub projectiles: u32,
    pub props: u32,
    /// Shield bubbles.
    pub shields: u32,
    /// Blueprint-less script entities (collision beams, flares, ...):
    /// moho's `Other`.
    pub other: u32,
    /// AI platoons (`CPlatoon`).
    pub platoons: u32,
    /// Live decal handles (`CreateDecal`'s `CDecalHandle`s).
    pub decals: u32,
    /// The sim's live Lua threads (`ForkThread`: moho's `CLuaTask`).
    pub lua_threads: u32,
}

impl EngineCounts {
    /// Every live entity in `world`.
    pub fn of(world: &EntityWorld) -> Self {
        let mut c = EngineCounts::default();
        for e in world.iter().filter(|e| !e.destroyed) {
            let n = match e.kind {
                EntityKind::Unit => &mut c.units,
                EntityKind::Projectile => &mut c.projectiles,
                EntityKind::Prop => &mut c.props,
                EntityKind::Shield => &mut c.shields,
                EntityKind::Script => &mut c.other,
            };
            *n += 1;
        }
        c
    }
}

/// An army as the interface describes it (sent with the first snapshot).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArmyInfo {
    pub index: u32,
    pub name: String,
    pub nickname: String,
    /// 1-based (1 UEF, 2 Aeon, 3 Cybran, 4 Seraphim).
    pub faction: u32,
    pub human: bool,
    pub civilian: bool,
}

/// How an army is shown (sim-set presentation state).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmyDisplay {
    pub army: u32,
    /// ARGB: units, strategic icons, the interface's `iconColor`.
    pub color: u32,
    /// ARGB: the interface's `color`.
    pub player_color: u32,
    /// The interface's `showScore`.
    pub show_score: bool,
    /// The Seraphim falloff ramp's band ([`crate::engine::sim::army::Armies::ramp_band`]),
    /// `None` past the lobby's colours.
    pub ramp_band: Option<u32>,
}

/// One army's resources this tick, per tick: `[stored, capacity, income,
/// requested, spent, reclaimed]` for mass and energy (`reclaimed`: the
/// game's running total; income includes it, a tick late, as moho's).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ArmyEconomy {
    pub army: u32,
    pub mass: [f32; 6],
    pub energy: [f32; 6],
    /// Overflow goes to allies (`GetResourceSharing` for the focus army).
    pub resource_sharing: bool,
}

/// Installed by the windowed app; absent in headless runs.
pub struct SnapshotSink {
    /// Snapshots sent and not yet taken by the renderer.
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
    tx: SyncSender<Snapshot>,
    tick: u64,
    /// The last tick's time after its snapshot went ([`spent_after`]).
    after: std::time::Duration,
    terrain_version: Option<u32>,
    sent_blueprints: bool,
    /// `Armies::alliance_version` last sent.
    sent_alliances: Option<u32>,
    /// The army display version the render side has.
    sent_army_display: Option<u32>,
    /// The focus army the render side has (from the first snapshot on).
    sent_focus_army: Option<i32>,
    /// `Presentation::decal_version` last sent.
    sent_decals: Option<u64>,
    /// `Presentation::custom_name_version` last sent.
    sent_custom_names: Option<u64>,
    /// The full prop list went out (later snapshots send changes).
    sent_props: bool,
    /// Prop changes taken from the world but not delivered yet.
    pending_props: Vec<u32>,
    /// Meshes the renderer has been told about (`MeshRegistry` prefix).
    sent_meshes: usize,
    sent_projectile_icons: usize,
    sent_vfs: bool,
    /// Clip paths seen so far (render-side numbering, not sim state).
    /// (Lookup only: the numbering is `clips`' order.)
    clip_ids: std::collections::HashMap<String, u32>,
    clips: Vec<String>,
    sent_clips: usize,
    sent_effect_assets: usize,
    /// Splat textures as scripts named them -> their full paths (render
    /// bookkeeping), by the name's `Arc` (a handful: one per tread
    /// texture), so ~20k tread marks a tick share a few paths.
    splat_paths: Vec<(Arc<str>, Arc<str>)>,
    /// Scratch: manipulator pose ops sorted by owner.
    pose_ops: Vec<(u32, Pose)>,
    hidden: Vec<(u32, u32)>,
    request: SharedDebugRequest,
    /// The request the last snapshot sent answered ([`request_changed`]).
    answered: DebugRequest,
    /// Last grid overlay sent (key: what it shows + source version).
    grid_key: Option<(u8, u32, u32)>,
    grid: Option<Arc<GridOverlay>>,
    /// The view army's fog of war (texture rows delivered, structures seen).
    fog: fog::FogSink,
    /// Each [`DebugRequest::sightings`] army's own fog memory.
    seat_fog: std::collections::BTreeMap<u32, fog::FogSink>,
    /// A snapshot saying the game is over was delivered.
    sent_game_over: bool,
    /// [`DebugRequest::resync`] was taken, and no snapshot has gone out
    /// since: the next is a [`Snapshot::resync`].
    resyncing: bool,
    /// Lockstep with the consumer (`--headless-with-ui`): every snapshot is
    /// delivered (none dropped), and after each tick the sim waits for the
    /// consumer to have handled all but the latest ([`await_consumer`]).
    consumer: Option<Consumer>,
}

/// A consumer in lockstep with the sim ([`SnapshotSink::lockstep`]) has
/// handled a snapshot.
pub struct Handled {
    /// The player commands it has sent so far (those in reply to this
    /// snapshot last).
    pub commands: u64,
    /// How long it took (wall time, for `--bench`).
    pub took: std::time::Duration,
    /// It has left the session (`SessionEndGame`).
    pub left: bool,
}

/// A consumer in lockstep with the sim ([`SnapshotSink::lockstep`]).
struct Consumer {
    /// One message per snapshot handled.
    rx: Receiver<Handled>,
    /// Snapshots delivered to it.
    sent: u64,
    /// Snapshots it has said it handled.
    handled: u64,
    /// The commands it had sent by the last of those: what the sim may take
    /// from it ([`consumer_commands`]).
    commands: u64,
    /// Its time on the snapshots it has handled since the last
    /// [`take_consumer_time`].
    took: std::time::Duration,
    /// It has left the session ([`consumer_left`]).
    left: bool,
}

/// A connected sink/receiver pair (capacity: a few snapshots) and the
/// renderer's debug request handle.
/// Snapshots the channel holds.
const CHANNEL_SLOTS: usize = 4;

/// A queued snapshot's place in the channel (see [`Snapshot::ticket`]).
#[derive(Debug)]
pub struct Ticket(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for Ticket {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Release);
    }
}

pub fn channel() -> (SnapshotSink, Receiver<Snapshot>, SharedDebugRequest) {
    let (tx, rx) = std::sync::mpsc::sync_channel(CHANNEL_SLOTS);
    let request = SharedDebugRequest::default();
    let sink = SnapshotSink::new(tx, Default::default(), request.clone());
    (sink, rx, request)
}

impl SnapshotSink {
    fn new(tx: SyncSender<Snapshot>, in_flight: Arc<std::sync::atomic::AtomicUsize>, request: SharedDebugRequest) -> Self {
        SnapshotSink { in_flight, tx, tick: 0, after: Default::default(), terrain_version: None, sent_blueprints: false, sent_alliances: None, sent_focus_army: None, sent_army_display: None, sent_decals: None, sent_custom_names: None, sent_props: false, pending_props: Vec::new(), sent_meshes: 0, sent_projectile_icons: 0, sent_vfs: false, clip_ids: Default::default(), clips: Vec::new(), sent_clips: 0, sent_effect_assets: 0, splat_paths: Vec::new(), pose_ops: Vec::new(), hidden: Vec::new(), request, answered: Default::default(), grid_key: None, grid: None, fog: Default::default(), seat_fog: Default::default(), sent_game_over: false, resyncing: false, consumer: None }
    }

    /// The same channel to the renderer for another session, with nothing
    /// sent yet (the next engine's assets, terrain and meshes all go again).
    pub fn renew(self) -> Self {
        Self { consumer: self.consumer, ..Self::new(self.tx, self.in_flight, self.request) }
    }

    /// Runs the sim in lockstep with the consumer: once it has handled a
    /// snapshot (and sent its player commands in reply) it says so on the
    /// returned sender. A consumer that goes away ends the lockstep.
    pub fn lockstep(&mut self) -> std::sync::mpsc::Sender<Handled> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.consumer = Some(Consumer { rx, sent: 0, handled: 0, commands: 0, took: std::time::Duration::ZERO, left: false });
        tx
    }

    /// The renderer's scene started over ([`DebugRequest::resync`]): what
    /// it was sent once, or as changes since, all goes again with the next
    /// snapshot. What the main thread keeps (blueprints, armies, the
    /// scenario) it still has. Presentation only: the sim isn't touched.
    fn resync(&mut self) {
        self.terrain_version = None;
        self.sent_props = false;
        self.pending_props.clear();
        self.sent_meshes = 0;
        self.sent_clips = 0;
        self.sent_effect_assets = 0;
        self.sent_decals = None;
        self.sent_vfs = false;
        self.grid_key = None;
        self.fog.resend();
        self.resyncing = true;
    }

    /// A snapshot went out: one more for a consumer in lockstep to handle.
    fn delivered(&mut self) {
        self.resyncing = false;
        if let Some(consumer) = self.consumer.as_mut() {
            consumer.sent += 1;
        }
    }
}

/// Between ticks, in lockstep with the consumer ([`SnapshotSink::lockstep`]):
/// waits until it has handled every snapshot but the latest. It handles the
/// latest while the sim runs the next tick, and the sim takes only the
/// commands sent in reply to the ones it waited for
/// ([`consumer_commands`]), so a reply to tick N's snapshot runs on tick
/// N + 2 whatever the wall clock does.
/// `waiting` runs every second of the wait (the stall watchdog's beat).
/// The wait is timed as the `Interface` stage.
pub fn await_consumer(lua: &mlua::Lua, waiting: impl Fn()) {
    let started = std::time::Instant::now();
    {
        let Some(mut sink) = lua.app_data_mut::<SnapshotSink>() else { return };
        let Some(consumer) = sink.consumer.as_mut() else { return };
        while consumer.handled + 1 < consumer.sent {
            match consumer.rx.recv_timeout(std::time::Duration::from_secs(1)) {
                Ok(h) => {
                    consumer.handled += 1;
                    consumer.commands = h.commands;
                    consumer.took += h.took;
                    consumer.left |= h.left;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => waiting(),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    sink.consumer = None;
                    break;
                }
            }
        }
    }
    if let Some(mut t) = lua.app_data_mut::<crate::engine::watchdog::StageTimes>() {
        t.add(crate::engine::watchdog::Phase::Interface, started.elapsed());
    }
}

/// In lockstep with a consumer: its time on the snapshots it has handled
/// since the last call (`--bench`'s interface series).
pub fn take_consumer_time(lua: &mlua::Lua) -> Option<std::time::Duration> {
    let mut sink = lua.app_data_mut::<SnapshotSink>()?;
    Some(std::mem::take(&mut sink.consumer.as_mut()?.took))
}

/// In lockstep with a consumer: how many of its player commands the sim may
/// take (those sent in reply to snapshots [`await_consumer`] waited for; the
/// rest wait for a later tick). `None`: no lockstep, take what has come.
pub fn consumer_commands(lua: &mlua::Lua) -> Option<u64> {
    lua.app_data_ref::<SnapshotSink>()?.consumer.as_ref().map(|c| c.commands)
}

/// In lockstep with a consumer: it has left the session (`SessionEndGame`).
pub fn consumer_left(lua: &mlua::Lua) -> bool {
    lua.app_data_ref::<SnapshotSink>().is_some_and(|s| s.consumer.as_ref().is_some_and(|c| c.left))
}

/// `v.to_num::<f32>()`, bit for bit, without `fixed`'s generic conversion
/// (~30 a view, ~200k views a snapshot in a big battle): the raw bits to
/// f32 is one correctly rounded step (ties to even, as `to_num`), and the
/// scale by 2^-32 is exact (no `Fx` is small enough to go subnormal).
#[inline]
pub fn fx_f32(v: crate::engine::sim::math::Fx) -> f32 {
    v.to_bits() as f32 * (1.0 / 4_294_967_296.0)
}

/// `tick`: the sim's now (a stun lasts until one).
fn view_of(e: &crate::engine::sim::entity::Entity, structure: Option<&crate::engine::sim::category::CategorySet>, tick: u64) -> EntityView {
    let kind = match e.kind {
        EntityKind::Unit if e.cold.killed => ViewKind::Dying,
        EntityKind::Unit if e.category_index.zip(structure).is_some_and(|(i, s)| s.contains(i)) => ViewKind::Structure,
        EntityKind::Unit => ViewKind::Unit,
        EntityKind::Prop => ViewKind::Prop,
        EntityKind::Projectile => ViewKind::Projectile,
        _ => ViewKind::Other,
    };
    let f = fx_f32;
    let (center, half) = match e.collision_shape() {
        CollisionShape::Box { center, half } => ([f(center.x), f(center.y), f(center.z)], [f(half.x), f(half.y), f(half.z)]),
        CollisionShape::Sphere { center, radius } => ([f(center.x), f(center.y), f(center.z)], [f(radius); 3]),
        // FAF takes an upgrade's collision away while it's built
        // (`SetCollisionShape('None')`).
        CollisionShape::None if e.fraction_complete < crate::engine::sim::math::Fx::ONE => ([0.0; 3], [0.0; 3]),
        CollisionShape::None => ([0.0, 0.25, 0.0], [0.25; 3]),
    };
    let p = e.position();
    let q = e.orientation;
    let health = if e.max_health > crate::engine::sim::math::Fx::ZERO { f(e.health / e.max_health).min(1.0) } else { 1.0 };
    EntityView {
        id: e.id,
        kind,
        army: e.army.unwrap_or(0),
        position: [f(p.x), f(p.y), f(p.z)],
        rotation: [f(q.x), f(q.y), f(q.z), f(q.w)],
        center,
        half,
        health,
        max_health: f(e.max_health),
        build_rate: e.unit.as_deref().map_or(0.0, |u| f(u.build_rate)),
        build: f(e.fraction_complete),
        work: e.unit.as_deref().map_or(0.0, |u| f(u.work_progress)),
        shield: e.unit.as_deref().filter(|u| u.has_shield).map_or(-1.0, |u| f(u.shield_ratio)),
        fuel: e.unit.as_deref().filter(|u| u.fuel_use_time > crate::engine::sim::math::Fx::ZERO).map_or(-1.0, |u| f(u.fuel_ratio)),
        blueprint: if e.kind == EntityKind::Projectile { e.cold.strategic_icon } else { e.category_index }.unwrap_or(u32::MAX),
        mesh: e.cold.render_mesh.unwrap_or(u32::MAX),
        scale: [f(e.cold.draw_scale.x), f(e.cold.draw_scale.y), f(e.cold.draw_scale.z)],
        pose_start: 0,
        pose_len: 0,
        sighting: Sighting::Seen,
        in_builder: (e.attachment.is_some() && e.kind == EntityKind::Unit && e.fraction_complete < crate::engine::sim::math::Fx::ONE)
            || e.unit.as_deref().is_some_and(|u| {
                static BEING_UPGRADED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
                u.states.any(*BEING_UPGRADED.get_or_init(|| crate::engine::sim::unit_state::UnitStates::mask(&["BeingUpgraded"])))
            }),
        attached: e.attachment.is_some() && e.kind == EntityKind::Unit && e.fraction_complete >= crate::engine::sim::math::Fx::ONE,
        scroll: e.cold.scroller.map_or([0.0; 4], |s| [f(s.previous.0), f(s.previous.1), f(s.current.0), f(s.current.1)]),
        order_flags: e.unit.as_deref().map_or(0, |u| {
            static UPGRADING: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
            let upgrading = *UPGRADING.get_or_init(|| crate::engine::sim::unit_state::UnitStates::mask(&["Upgrading"]));
            (if u.capturable { order_flags::CAPTURABLE } else { 0 })
                | (if u.states.any(upgrading) { order_flags::UPGRADING } else { 0 })
                | (if u.fire_state == 2 { order_flags::GROUND_FIRE } else { 0 })
                | (if switched_off(u) { order_flags::PAUSED } else { 0 })
                | if u.stunned_until > tick { order_flags::STUNNED } else { 0 }
        }),
    }
}

/// Packs the drawable state (live entities in id order).
pub fn build(
    world: &EntityWorld,
    structure: Option<&crate::engine::sim::category::CategorySet>,
    tick: u64,
    out: &mut Vec<EntityView>,
) {
    out.clear();
    // Each snapshot's list is new (it moves to the renderer): size it once
    // rather than regrowing through ~6k pushes every tick. (Building views
    // in parallel measured 3x slower in game: rayon's wake + unindexed
    // collect for ~150 us of work.)
    out.reserve(world.len());
    out.extend(world.iter().filter(|e| !e.destroyed && drawn(e) && !stored(e)).map(|e| view_of(e, structure, tick)));
}

/// Shield entities are drawn only while their bubble mesh is on (FAF sets
/// it when the shield is up and clears it when it drops). Entities that set
/// `SetVizTo*('Never')` for everyone aren't drawn at all.
fn drawn(e: &crate::engine::sim::entity::Entity) -> bool {
    (e.kind != EntityKind::Shield || e.cold.render_mesh.is_some()) && !e.cold.viz.hidden_from_all()
}

/// A unit inside a carrier: not drawn (only attached units are checked).
fn stored(e: &crate::engine::sim::entity::Entity) -> bool {
    e.attachment.is_some() && e.unit.as_deref().is_some_and(|u| u.stored_in.is_some())
}

/// [`build`] for the live entities `pick` selects.
pub fn build_where(
    world: &EntityWorld,
    structure: Option<&crate::engine::sim::category::CategorySet>,
    tick: u64,
    out: &mut Vec<EntityView>,
    pick: impl Fn(&crate::engine::sim::entity::Entity) -> bool + Sync,
) {
    use rayon::prelude::*;
    out.clear();
    let keep = |e: &&crate::engine::sim::entity::Entity| !e.destroyed && drawn(e) && !stored(e) && pick(e);
    let all = world.as_slice();
    if !parallel(all.len(), VIEWS_PARALLEL_MIN) {
        out.extend(all.iter().filter(keep).map(|e| view_of(e, structure, tick)));
        return;
    }
    // Chunks in parallel, appended in id order.
    let chunks: Vec<Vec<EntityView>> = all
        .par_chunks(VIEWS_CHUNK)
        .map(|chunk| {
            let _s = crate::prof_span!("snapshot entities (worker)");
            chunk.iter().filter(keep).map(|e| view_of(e, structure, tick)).collect()
        })
        .collect();
    out.reserve(chunks.iter().map(Vec::len).sum());
    for c in chunks {
        out.extend(c);
    }
}

/// Entities from which [`build_where`] splits across threads, and how
/// many each job takes. (A view is ~100 ns: a late game's ~6k entities were
/// 0.6 ms serially, well past rayon's wake-up.)
const VIEWS_PARALLEL_MIN: usize = 4096;
const VIEWS_CHUNK: usize = 1024;

/// Testing: every builder takes its serial path (`RTS_SNAPSHOT_CHECK`
/// compares the parallel output against it).
static FORCE_SERIAL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `len` items are worth splitting across threads (from `min`).
fn parallel(len: usize, min: usize) -> bool {
    len >= min && !FORCE_SERIAL.load(std::sync::atomic::Ordering::Relaxed)
}

/// Entities that have hidden a bone (`HideBone`), so snapshots visit only
/// those rather than every entity's cold half. Render bookkeeping: stale
/// ids (bones shown again, entity gone) drop out when next visited.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct HiddenBoneOwners(std::collections::BTreeSet<u32>);

impl FromIterator<u32> for HiddenBoneOwners {
    fn from_iter<I: IntoIterator<Item = u32>>(ids: I) -> Self {
        Self(ids.into_iter().collect())
    }
}

pub fn note_hidden_bones(lua: &mlua::Lua, id: u32) {
    if lua.app_data_ref::<HiddenBoneOwners>().is_none() {
        lua.set_app_data(HiddenBoneOwners::default());
    }
    if let Some(mut h) = lua.app_data_mut::<HiddenBoneOwners>() {
        h.0.insert(id);
    }
}

/// `(entity, bone)` for every hidden bone, in entity order; and, into
/// `placed`, a `Place` op for every bone in a copied pose or following another entity
/// (`AttachBoneToEntityBone`; hidden once that entity is gone).
pub fn hidden_bones(world: &EntityWorld, owners: &mut HiddenBoneOwners, out: &mut Vec<(u32, u32)>, placed: &mut Vec<(u32, Pose)>) {
    out.clear();
    placed.clear();
    let f = fx_f32;
    owners.0.retain(|&id| match world.get(id) {
        Some(e) if !e.destroyed && (!e.cold.hidden_bones.is_empty() || !e.cold.bone_links.is_empty() || !e.cold.copied_pose.is_empty()) => {
            out.extend(e.cold.hidden_bones.iter().map(|&b| (id, b)));
            // A copied pose (`TryCopyPose`: a wreck in its unit's death pose).
            for &(bone, (p, r)) in &e.cold.copied_pose {
                let op = PoseOp::Place { bone, position: [f(p.x), f(p.y), f(p.z)], rotation: [f(r.x), f(r.y), f(r.z), f(r.w)] };
                placed.push((id, Pose { source: u32::MAX - 1, op }));
            }
            let inverse = e.orientation.conjugate();
            let scale = if e.cold.scale > crate::engine::sim::math::Fx::ZERO { e.cold.scale } else { crate::engine::sim::math::Fx::ONE };
            for &(bone, other, other_bone) in &e.cold.bone_links {
                match world.get(other).filter(|o| !o.destroyed) {
                    Some(o) => {
                        let local = inverse.rotate(o.bone_world_position(other_bone) - e.position());
                        let r = inverse.mul(o.bone_world_rotation(other_bone));
                        let op = PoseOp::Place { bone, position: [f(local.x / scale), f(local.y / scale), f(local.z / scale)], rotation: [f(r.x), f(r.y), f(r.z), f(r.w)] };
                        placed.push((id, Pose { source: u32::MAX - 1, op }));
                    }
                    None => out.push((id, bone)),
                }
            }
            true
        }
        _ => false,
    });
    out.sort_unstable();
}

/// The pose ops of every manipulator, by owner (manipulator order within
/// one owner): `sim::pose::ops_of`, the ops the sim poses bones with, in
/// floats. `clip` numbers clip paths.
pub fn manipulator_poses<'m>(
    manips: &'m crate::engine::sim::manipulator::Manipulators,
    weapons: Option<&crate::engine::sim::weapon::Weapons>,
    world: &EntityWorld,
    mut clip: impl FnMut(&str) -> u32,
    out: &mut Vec<(u32, Pose)>,
) {
    use crate::engine::sim::pose::Op;
    use rayon::prelude::*;
    let f = fx_f32;
    let v3 = |v: crate::engine::sim::math::FxVec3| [f(v.x), f(v.y), f(v.z)];
    out.clear();
    // Owner order straight from the (owner, id) index (what sorting the
    // id-ordered list by owner gave, without the sort).
    // (owner, id) pairs, then each fetched in the parallel pass below: a
    // serial lookup per manipulator was most of this step.
    let list_span = crate::prof_span!("snapshot manip list");
    let ids: Vec<crate::engine::sim::manipulator::ManipulatorId> = manips.owner_order().collect();
    drop(list_span);
    crate::prof_plot!("snapshot manipulators", ids.len());
    // An op with its clip still a path (interned serially below).
    enum Pending<'a> {
        Ready(PoseOp),
        Clip { path: &'a str, time: f32, duration: f32, looping: bool },
        /// A slave (`CreateSlaver`): its owner's turns of `src` copied
        /// onto `dest`, once the owner's other ops are known (below).
        Slave { dest: u32, src: u32 },
    }
    // Each manipulator's ops straight onto its chunk's list (no list per
    // manipulator: ~120k of them in a big battle, every snapshot).
    // `owned`: the owner's manipulators when the caller has them all (an
    // aim or builder arm then needn't look them up again).
    let ops_for = |m: &'m crate::engine::sim::manipulator::Manipulator, owned: Option<&[&'m crate::engine::sim::manipulator::Manipulator]>, v: &mut Vec<(u32, u32, Pending<'m>)>| {
        let hidden = match owned {
            Some(owned) => crate::engine::sim::manipulator::Manipulators::aim_hidden_among(m, owned.iter().copied()),
            None => manips.aim_hidden(m),
        };
        if hidden {
            return;
        }
        if let crate::engine::sim::manipulator::ManipulatorKind::Slave { dest: Some(dest), src: Some(src) } = m.kind {
            v.push((m.owner, m.id, Pending::Slave { dest, src }));
            return;
        }
        // (Only a slider reads its owner's scale: no entity lookup for the rest.)
        let scale = match m.kind {
            crate::engine::sim::manipulator::ManipulatorKind::Slider(_) => world.get(m.owner).map_or(crate::engine::sim::math::Fx::ONE, |e| e.cold.scale),
            _ => crate::engine::sim::math::Fx::ONE,
        };
        crate::engine::sim::pose::ops_of(&m.kind, m.owner, scale, weapons, None, |op| {
            let p = match op {
                Op::Clip { clip: path, time, duration, looping, .. } => Pending::Clip { path, time: f(time), duration: f(duration), looping },
                Op::Rotate { bone, axis, radians } => Pending::Ready(PoseOp::Rotate { bone, axis: v3(axis), radians: f(radians) }),
                Op::Translate { bone, offset } => Pending::Ready(PoseOp::Translate { bone, offset: v3(offset) }),
            };
            v.push((m.owner, m.id, p));
        });
    };
    // A run of ids in owner order: each fetched once, then taken owner by
    // owner. An owner cut by the run's ends may have more manipulators
    // outside it, so those look theirs up (unless `complete`: every id).
    let ops_of_all = |ids: &[crate::engine::sim::manipulator::ManipulatorId], complete: bool| {
        let mut v = Vec::with_capacity(ids.len() * 2);
        let all: Vec<&'m crate::engine::sim::manipulator::Manipulator> = ids.iter().filter_map(|&id| manips.get(id)).collect();
        let mut start = 0;
        while start < all.len() {
            let owner = all[start].owner;
            let end = start + all[start..].iter().take_while(|m| m.owner == owner).count();
            let whole = complete || (start > 0 && end < all.len());
            let run = &all[start..end];
            for &m in run.iter().filter(|m| crate::engine::sim::manipulator::Manipulators::poses(m)) {
                ops_for(m, whole.then_some(run), &mut v);
            }
            start = end;
        }
        v
    };
    // (Thousands of units each with a few pods / rotators / clips: one
    // thread per chunk, merged in order.)
    let ops_span = crate::prof_span!("snapshot manip ops");
    let pending: Vec<Vec<(u32, u32, Pending<'m>)>> = if parallel(ids.len(), POSES_PARALLEL_MIN) {
        ids.par_chunks(256)
            .map(|chunk| {
                let _s = crate::prof_span!("snapshot poses (worker)");
                ops_of_all(chunk, false)
            })
            .collect()
    } else {
        vec![ops_of_all(&ids, true)]
    };
    drop(ops_span);
    let _merge = crate::prof_span!("snapshot manip merge");
    out.reserve(pending.iter().map(Vec::len).sum());
    // Slaves of the owner being merged: (index in `out` it goes at, slave
    // id, dest, src). Resolved when the owner's run ends, from its other
    // ops (what `pose::ops_of` does per slave in the sim, without a
    // manipulator lookup per slave).
    let mut slaves: Vec<(usize, u32, u32, u32)> = Vec::new();
    let mut run = (u32::MAX, 0usize);
    let resolve = |out: &mut Vec<(u32, Pose)>, slaves: &mut Vec<(usize, u32, u32, u32)>, (owner, start): (u32, usize)| {
        if slaves.is_empty() {
            return;
        }
        let ops = out.split_off(start);
        let mut next = slaves.iter().peekable();
        for i in 0..=ops.len() {
            while let Some(&(_, source, dest, src)) = next.next_if(|s| s.0 == start + i) {
                for (_, p) in &ops {
                    if let PoseOp::Rotate { bone, axis, radians } = p.op
                        && bone == src {
                        out.push((owner, Pose { source, op: PoseOp::Rotate { bone: dest, axis, radians } }));
                    }
                }
            }
            if let Some(&o) = ops.get(i) {
                out.push(o);
            }
        }
        slaves.clear();
    };
    for (owner, source, p) in pending.into_iter().flatten() {
        if owner != run.0 {
            resolve(out, &mut slaves, run);
            run = (owner, out.len());
        }
        let op = match p {
            Pending::Ready(op) => op,
            Pending::Clip { path, time, duration, looping } => PoseOp::Clip { clip: clip(path), time, duration, looping },
            Pending::Slave { dest, src } => {
                slaves.push((out.len(), source, dest, src));
                continue;
            }
        };
        out.push((owner, Pose { source, op }));
    }
    resolve(out, &mut slaves, run);
}

/// The most placement spots answered a snapshot (a drag build's longest
/// line, `render::player::DRAG_BUILD_MAX`, with room for a template; and
/// the player bot's all-seats mode, where every seat's build ghosts are
/// asked at once: up to 16 a seat, a few seats at a time).
const PLACEMENT_QUERIES_MAX: usize = 512;

/// Manipulators from which [`manipulator_poses`] splits across threads.
const POSES_PARALLEL_MIN: usize = 1024;

/// Gives each view its slice of `poses`: its manipulator ops (`ops`, sorted
/// by owner) then its hidden bones (`hidden`, sorted by entity).
pub fn attach_poses(views: &mut [EntityView], ops: &[(u32, Pose)], hidden: &[(u32, u32)], poses: &mut Vec<Pose>) {
    poses.clear();
    let (mut i, mut j) = (0, 0);
    for v in views.iter_mut() {
        while i < ops.len() && ops[i].0 < v.id {
            i += 1;
        }
        while j < hidden.len() && hidden[j].0 < v.id {
            j += 1;
        }
        let start = poses.len();
        while i < ops.len() && ops[i].0 == v.id {
            poses.push(ops[i].1);
            i += 1;
        }
        while j < hidden.len() && hidden[j].0 == v.id {
            poses.push(Pose { source: u32::MAX, op: PoseOp::Hide { bone: hidden[j].1 } });
            j += 1;
        }
        v.pose_start = start as u32;
        v.pose_len = (poses.len() - start) as u32;
    }
}

/// Where `(entity, bone)` is now and which way it faces (rest pose).
fn anchor(world: &EntityWorld, entity: u32, bone: Option<u32>) -> Option<(crate::engine::sim::math::FxVec3, crate::engine::sim::math::FxQuat)> {
    world.get(entity).filter(|e| !e.destroyed)?;
    last_anchor(world, entity, bone)
}

/// As [`anchor`], for a destroyed entity too (its final transform, kept
/// until compaction).
pub(crate) fn last_anchor(world: &EntityWorld, entity: u32, bone: Option<u32>) -> Option<(crate::engine::sim::math::FxVec3, crate::engine::sim::math::FxQuat)> {
    let e = world.get(entity)?;
    let rotation = match (bone, &e.cold.skeleton) {
        (Some(b), Some(sk)) => sk.model.get(b as usize).map_or(e.orientation, |&(_, r)| e.orientation.mul(r)),
        _ => e.orientation,
    };
    Some((e.bone_world_position(bone), rotation))
}

/// The live effects as views (id order).
///
/// Views are built in parallel (each reads only the world, the effect and
/// the beams; nothing borrows Lua), then their asset names are interned
/// and curves gathered serially in id order, so the output doesn't depend
/// on the thread count. 63 armies of 1000 aircraft carry ~200k emitters:
/// serially this was 18 ms a tick.
#[cfg(test)]
fn effect_views(
    lua: &mlua::Lua,
    world: &EntityWorld,
    p: &crate::engine::sim::presentation::Presentation,
    out: &mut Vec<EffectView>,
    curves: &mut Vec<EffectCurve>,
) {
    let beams = lua.app_data_ref::<crate::engine::api::beam::Beams>();
    effect_views_with(world, p, beams.as_deref(), out, curves);
}

/// [`effect_views`] with the beams in hand (no Lua: runs beside the
/// entity views on another thread).
fn effect_views_with(
    world: &EntityWorld,
    p: &crate::engine::sim::presentation::Presentation,
    beams: Option<&crate::engine::api::beam::Beams>,
    out: &mut Vec<EffectView>,
    curves: &mut Vec<EffectCurve>,
) {
    use crate::engine::assets::effect_bp::CurveId;
    use crate::engine::sim::math::{Fx, FxQuat, FxVec3};
    use crate::engine::sim::presentation::EffectKind;
    use rayon::prelude::*;
    out.clear();
    curves.clear();
    let f3 = |v: FxVec3| [fx_f32(v.x), fx_f32(v.y), fx_f32(v.z)];
    let view_at = |id: u32, e: &crate::engine::sim::presentation::Effect, pos: FxVec3, rot: FxQuat, ended: bool| -> (EffectView, Vec<EffectCurve>) {
        let r = [fx_f32(rot.x), fx_f32(rot.y), fx_f32(rot.z), fx_f32(rot.w)];
        let q = glam::Quat::from_array(r).normalize();
        let position = glam::Vec3::from_array(f3(pos)) + q * glam::Vec3::new(e.offset[0] as f32, e.offset[1] as f32, e.offset[2] as f32);
        let param = |k: &str| e.params.get(k).map_or(f32::NAN, |v| *v as f32);
        // Beam ends: the far entity, a collision beam's hit point, else
        // `LENGTH` along the anchor's facing.
        let end = match (e.kind, e.beam_to) {
            (EffectKind::Beam, Some((to, bone))) => anchor(world, to, bone).map(|(p, _)| f3(p)),
            (EffectKind::Beam, None) => e.attached.and_then(|(entity, _)| beams.and_then(|b| b.end(entity))).map(f3),
            _ => None,
        }
        .unwrap_or_else(|| match e.params.get("LENGTH") {
            Some(len) => (position + q * glam::Vec3::Z * (*len as f32)).to_array(),
            // No end known here: the renderer uses the blueprint's `Length`
            // along the bone (`CreateBeamEmitterOnEntity` exhausts, lasers).
            None => [f32::NAN; 3],
        });
        let own_curves: Vec<EffectCurve> = e
            .curves
            .iter()
            .filter_map(|(name, &(value, range))| CurveId::ALL.iter().find(|c| c.param() == name).map(|c| EffectCurve { curve: *c as u8, value: value as f32, range: range as f32 }))
            .collect();
        let view = EffectView {
            id,
            kind: match e.kind {
                EffectKind::Emitter => EffectViewKind::Emitter,
                EffectKind::Light { .. } => EffectViewKind::Light,
                EffectKind::Trail => EffectViewKind::Trail,
                EffectKind::Beam => EffectViewKind::Beam,
            },
            // Filled in below (interned when the effect was made).
            asset: u32::MAX,
            ramp: u32::MAX,
            army: e.army.unwrap_or(0),
            entity: e.source.map_or(u32::MAX, |(id, _)| id),
            bone: e.source.and_then(|(_, b)| b).unwrap_or(u32::MAX),
            attached: e.attached.is_some(),
            offset: [e.offset[0] as f32, e.offset[1] as f32, e.offset[2] as f32],
            position: position.to_array(),
            rotation: q.to_array(),
            end,
            scale: e.scale as f32,
            created: e.created,
            params: [param("LIFETIME"), param("REPEATTIME"), param("LENGTH"), param("THICKNESS"), param("SIZE")],
            curves_start: 0,
            curves_len: 0,
            ended,
        };
        (view, own_curves)
    };
    let view = |(&id, e): (&u32, &crate::engine::sim::presentation::Effect)| -> Option<(EffectView, Vec<EffectCurve>)> {
        let (pos, rot) = match e.attached {
            Some((entity, bone)) => {
                let (p, r) = anchor(world, entity, bone)?;
                match beams.and_then(|b| b.end(entity)) {
                    // A collision beam's frame runs along the beam (its +Z
                    // start to end; bone 1 is the far end), not its launcher's
                    // facing: the CZAR's beam fires straight down.
                    Some(end) => {
                        let start = world.get(entity).map_or(p, |e| e.position());
                        let r = match (end - start).normalized() {
                            Some(dir) => FxQuat::between(r.rotate(FxVec3 { x: Fx::ZERO, y: Fx::ZERO, z: Fx::ONE }), dir).mul(r).normalized(),
                            None => r,
                        };
                        (if bone == Some(1) { end } else { p }, r)
                    }
                    None => (p, r),
                }
            }
            None => (FxVec3::from_f64(e.position[0], e.position[1], e.position[2]), FxQuat::IDENTITY),
        };
        Some(view_at(id, e, pos, rot, false))
    };
    // Each chunk builds its finished views and curves (curve offsets local
    // to the chunk); the merge just appends, shifting the offsets.
    let chunk = |items: &[(&u32, &crate::engine::sim::presentation::Effect)]| -> (Vec<EffectView>, Vec<EffectCurve>) {
        let (mut views, mut own_curves) = (Vec::with_capacity(items.len()), Vec::new());
        for &(id, e) in items {
            let Some((mut v, own)) = view((id, e)) else { continue };
            v.asset = e.asset;
            v.ramp = e.ramp_asset;
            v.curves_start = own_curves.len() as u32;
            v.curves_len = own.len() as u32;
            own_curves.extend(own);
            views.push(v);
        }
        (views, own_curves)
    };
    let collect_span = crate::prof_span!("snapshot effects collect");
    let all: Vec<(&u32, &crate::engine::sim::presentation::Effect)> = p.effects().iter().map(|(k, e)| (k, &**e)).collect();
    drop(collect_span);
    let build_span = crate::prof_span!("snapshot effects build");
    let parts: Vec<(Vec<EffectView>, Vec<EffectCurve>)> = if parallel(all.len(), EFFECTS_PARALLEL_MIN) {
        all.par_chunks(512)
            .map(|c| {
                let _s = crate::prof_span!("snapshot effects (worker)");
                chunk(c)
            })
            .collect()
    } else {
        vec![chunk(&all)]
    };
    drop(build_span);
    let _merge = crate::prof_span!("snapshot effects merge");
    out.reserve(parts.iter().map(|(v, _)| v.len()).sum());
    for (views, own_curves) in parts {
        let base = curves.len() as u32;
        out.extend(views.into_iter().map(|mut v| {
            v.curves_start += base;
            v
        }));
        curves.extend(own_curves);
    }
    // Trails whose entity died this tick: one last view each, at the
    // final transform, merged in id order (ids never repeat).
    if !p.ended_trails.is_empty() {
        let mut extra = Vec::with_capacity(p.ended_trails.len());
        for t in &p.ended_trails {
            let (mut v, own) = view_at(t.id, &t.effect, t.position, t.rotation, true);
            v.asset = t.effect.asset;
            v.ramp = t.effect.ramp_asset;
            v.curves_start = curves.len() as u32;
            v.curves_len = own.len() as u32;
            curves.extend(own);
            extra.push(v);
        }
        extra.sort_by_key(|v| v.id);
        let live = std::mem::take(out);
        out.reserve(live.len() + extra.len());
        let (mut i, mut j) = (0, 0);
        while i < live.len() || j < extra.len() {
            if j >= extra.len() || (i < live.len() && live[i].id < extra[j].id) {
                out.push(live[i]);
                i += 1;
            } else {
                out.push(extra[j]);
                j += 1;
            }
        }
    }
}

/// Effects from which [`effect_views`] splits the work across threads
/// (rayon's wake-up is ~100 µs; a view is ~90 ns).
const EFFECTS_PARALLEL_MIN: usize = 1024;

/// `General.CommandCaps` of each blueprint as [`caps`] bits (read once,
/// with the first snapshot).
fn blueprint_caps(lua: &mlua::Lua, ids: &[String]) -> Vec<u16> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            let general = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten()).and_then(|bp| bp.raw_get::<Option<LuaTable>>("General").ok().flatten());
            use crate::engine::sim::unit_state::{bitfield_bits, cap_bit, COMMAND_CAPS};
            let Some(c) = general.and_then(|g| g.raw_get::<LuaValue>("CommandCaps").ok()) else { return 0 };
            let bits = bitfield_bits(&COMMAND_CAPS, "", &c).unwrap_or(0);
            caps::NAMES
                .iter()
                .enumerate()
                .filter(|(_, n)| cap_bit(&COMMAND_CAPS, &format!("RULEUCC_{n}")).is_some_and(|b| bits & b != 0))
                .fold(0u16, |acc, (i, _)| acc | 1 << i)
        })
        .collect()
}

/// Each blueprint's [`order_categories`] bits, in domain order.
fn blueprint_order_categories(lua: &mlua::Lua, d: &crate::engine::sim::category::CategoryDomain) -> Vec<u16> {
    use mlua::prelude::*;
    use order_categories as oc;
    let named = [
        ("RECLAIMABLE", oc::RECLAIMABLE),
        ("RECLAIMFRIENDLY", oc::RECLAIMFRIENDLY),
        ("FACTORY", oc::FACTORY),
        ("CAMPAIGNGATE", oc::CAMPAIGNGATE),
        ("COMMAND", oc::COMMAND),
        ("CANTRANSPORTCOMMANDER", oc::CANTRANSPORTCOMMANDER),
        ("AIRSTAGINGPLATFORM", oc::AIRSTAGINGPLATFORM),
        ("TRANSPORTATION", oc::TRANSPORTATION),
        ("TELEPORTATION", oc::TELEPORTATION),
        ("FERRYBEACON", oc::FERRYBEACON),
        ("TRANSPORTFOCUS", oc::TRANSPORTFOCUS),
        ("EXPERIMENTAL", oc::EXPERIMENTAL),
    ];
    let sets: Vec<(Option<&crate::engine::sim::category::CategorySet>, u16)> = named.iter().map(|&(n, b)| (d.named.get(n), b)).collect();
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    let air = |id: &str| -> bool {
        let physics = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id).ok().flatten()).and_then(|bp| bp.raw_get::<Option<LuaTable>>("Physics").ok().flatten());
        physics.and_then(|p| p.raw_get::<Option<String>>("MotionType").ok().flatten()).is_some_and(|m| m == "RULEUMT_Air")
    };
    (0..d.entries.len() as u32)
        .map(|i| {
            let cats = sets.iter().filter(|(s, _)| s.is_some_and(|s| s.contains(i))).fold(0, |acc, (_, b)| acc | b);
            cats | if air(&d.entries[i as usize].0) { oc::AIR } else { 0 }
        })
        .collect()
}

/// Each blueprint's `General.SelectionPriority` (moho's default 1, the
/// `RUnitBlueprintGeneral` constructor, MohoEngine.dll 0x1010d8bc; at least
/// 1, at most 127), with bit 7 for the `LOWSELECTPRIO` category.
fn blueprint_selection_priority(lua: &mlua::Lua, ids: &[String]) -> Vec<u8> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            let bp = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten());
            let priority = bp
                .as_ref()
                .and_then(|bp| bp.raw_get::<Option<LuaTable>>("General").ok().flatten())
                .and_then(|g| g.raw_get::<Option<f64>>("SelectionPriority").ok().flatten())
                .unwrap_or(1.0)
                .clamp(1.0, 127.0) as u8;
            let low = bp
                .and_then(|bp| bp.raw_get::<Option<LuaTable>>("CategoriesHash").ok().flatten())
                .and_then(|c| c.raw_get::<Option<bool>>("LOWSELECTPRIO").ok().flatten())
                .unwrap_or(false);
            priority | if low { 0x80 } else { 0 }
        })
        .collect()
}

/// Each blueprint's `UNSELECTABLE` category (see [`Snapshot::blueprint_unselectable`]).
fn blueprint_unselectable(lua: &mlua::Lua, ids: &[String]) -> Vec<bool> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            bps.as_ref()
                .and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten())
                .and_then(|bp| bp.raw_get::<Option<LuaTable>>("CategoriesHash").ok().flatten())
                .and_then(|c| c.raw_get::<Option<bool>>("UNSELECTABLE").ok().flatten())
                .unwrap_or(false)
        })
        .collect()
}

/// Per blueprint, its cargo-slot classes, its cargo class and its
/// `Transport.ClassGenericUpTo`, same index as [`blueprint_caps`]. The slot
/// classes are bits (bit `class - 1`, classes 1..4) from the model's
/// `attachpoint` bones — the same ones
/// [`crate::engine::api::transport::assign_slot`] boards into, so the cursor
/// offers loads only where boarding can actually work (a docking pad's
/// `attachpoint` bones are class 1 only: an air-staging dock takes the
/// gunships that land on it, not the engineers classed 2 and 3). Class is
/// `Transport.TransportClass` as the blueprint has it, 1 when unset.
fn blueprint_transport(lua: &mlua::Lua, ids: &[String]) -> Vec<(u8, u8, u8)> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            let Some(bp) = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten()) else { return (0, 1, 0) };
            let slots = crate::engine::api::mesh::skeleton_for(lua, &bp).ok().flatten().map_or(0u8, |s| {
                s.bones.iter().fold(0u8, |m, b| crate::engine::api::transport::slot_class(&b.name).map_or(m, |c| m | 1 << (c - 1)))
            });
            let transport = bp.raw_get::<Option<LuaTable>>("Transport").ok().flatten();
            let field = |name: &str| transport.as_ref().and_then(|t| t.raw_get::<Option<f64>>(name).ok().flatten());
            let class = field("TransportClass").map_or(1, |c| c.clamp(0.0, 255.0) as u8);
            let generic_up_to = field("ClassGenericUpTo").map_or(0, |c| c.clamp(0.0, 255.0) as u8);
            (slots, class, generic_up_to)
        })
        .collect()
}

/// The sim's `ScenarioInfo` as the user layer sees it: plus
/// `PlayableAreaWidth` / `PlayableAreaHeight` (the map size: playable rects
/// aren't implemented yet), which moho adds for the interface.
fn scenario_info(lua: &mlua::Lua) -> Option<crate::engine::sync::SyncValue> {
    use crate::engine::sync::SyncValue as V;
    let info: mlua::Value = lua.globals().raw_get("ScenarioInfo").ok()?;
    let mut v = V::from_lua(&info, 0);
    if let (V::Table(pairs), Some(t)) = (&mut v, lua.app_data_ref::<Terrain>()) {
        pairs.push((V::Str("PlayableAreaWidth".into()), V::Num(t.width as f64)));
        pairs.push((V::Str("PlayableAreaHeight".into()), V::Num(t.height as f64)));
    }
    Some(v)
}

impl SnapshotSink {
    /// Sends the file system and the compiled-script cache at once, before
    /// the game starts up, so the renderer can start the interface (its
    /// blueprint load and `userInit.lua`) while the sim is still loading.
    pub fn send_assets(&mut self, lua: &mlua::Lua) {
        let snap = Snapshot {
            vfs: lua.app_data_ref::<Arc<std::sync::RwLock<crate::engine::vfs::Vfs>>>().map(|v| v.clone()),
            script_cache: lua.app_data_ref::<Arc<crate::engine::lua::script_cache::ScriptCache>>().map(|c| c.clone()),
            new_session: true,
            ..Default::default()
        };
        if snap.vfs.is_none() {
            return;
        }
        if let Some(mut w) = lua.app_data_mut::<EntityWorld>() {
            w.track_props();
        }
        self.in_flight.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let snap = Snapshot { ticket: Some(Ticket(self.in_flight.clone())), ..snap };
        if self.tx.try_send(snap).is_ok() {
            self.delivered();
            self.sent_vfs = true;
        }
    }

    /// Sends the terrain as soon as the map is loaded, before the session's
    /// scripts run (`BeginSession`: FAF's navigation mesh takes seconds), so
    /// the renderer reads the map's textures, bakes its shadow and builds
    /// its mesh meanwhile instead of after the first tick.
    pub fn send_terrain(&mut self, lua: &mlua::Lua) {
        let Some(t) = lua.app_data_ref::<Terrain>() else { return };
        let snap = Snapshot {
            terrain: Some(Arc::new(TerrainView {
                width: t.width,
                height: t.height,
                heights: t.heights_f32(),
                water: t.water_surface.map(|w| w.to_num::<f32>()),
                map: lua.app_data_ref::<MapPath>().map(|p| p.0.clone()),
            })),
            ..Default::default()
        };
        self.in_flight.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let snap = Snapshot { ticket: Some(Ticket(self.in_flight.clone())), ..snap };
        if self.tx.try_send(snap).is_ok() {
            self.delivered();
            self.terrain_version = Some(t.version);
        }
    }
}

/// A `CreateDecal` / `CreateSplat` texture name as a VFS path: absolute
/// names as given, relative ones (FAF's tarmacs: `Tarmacs/Tar6x_01_albedo`)
/// under `/env/common/decals/`, `.dds` added when missing.
fn decal_texture(name: &str) -> String {
    if name.is_empty() {
        return String::new();
    }
    let path = if name.starts_with('/') { name.to_lowercase() } else { format!("/env/common/decals/{}", name.to_lowercase()) };
    if path.ends_with(".dds") { path } else { format!("{path}.dds") }
}

/// The sim's decals and splats as map decals (see [`Snapshot::decals`]).
fn ground_decals(p: &crate::engine::sim::presentation::Presentation) -> Vec<crate::engine::assets::scmap::Decal> {
    use crate::engine::assets::scmap::{decal_kind, Decal};
    // Script positions are centres; map decals are placed by their corner,
    // u along (cos, sin) of the heading and v along (-sin, cos) (moho's
    // `CWldTerrainDecal::ComputeCorner`; `terrain::decal_corner`).
    // `lodParam` is the decal's `LODCutoff` as given; without one (<= 0)
    // moho's `ComputeCutoffLOD(-1)` sizes it from the diagonal:
    // `ren_DecalAlbedoLodCutoff` (15) for albedo / water albedo / glow mask,
    // `ren_DecalNormalLodCutoff` (6) for the rest.
    let decal = |kind: i32, textures: Vec<String>, centre: [f64; 3], heading: f64, size: [f64; 2], lod: f64, army: Option<u32>| {
        let lod = if lod > 0.0 {
            lod
        } else {
            let per_unit = if matches!(kind, decal_kind::ALBEDO | decal_kind::WATER_ALBEDO | decal_kind::GLOW_MASK) { 15.0 } else { 6.0 };
            size[0].hypot(size[1]) * per_unit
        };
        let (s, c) = (heading as f32).sin_cos();
        let (hx, hz) = (size[0] as f32 / 2.0, size[1] as f32 / 2.0);
        let corner = [centre[0] as f32 - (hx * c - hz * s), centre[1] as f32, centre[2] as f32 - (hx * s + hz * c)];
        Decal { kind, textures, scale: [size[0] as f32, 1.0, size[1] as f32], position: corner, rotation: [0.0, heading as f32, 0.0], cutoff: lod as f32, cutoff_min: 0.0, army: army.map_or(-1, |a| a as i32) }
    };
    let mut out = Vec::with_capacity(p.decals.len() + p.splats.len());
    for d in p.decals.values() {
        let kind = match d.kind.as_str() {
            "Albedo" => decal_kind::ALBEDO,
            "Normals" => decal_kind::NORMALS,
            "Alpha Normals" => decal_kind::NORMALS_ALPHA,
            "Glow" => decal_kind::GLOW,
            "Glow Mask" => decal_kind::GLOW_MASK,
            "Water Albedo" => decal_kind::WATER_ALBEDO,
            "Water Normals" => decal_kind::WATER_NORMALS,
            "Water Mask" => decal_kind::WATER_MASK,
            _ => continue,
        };
        let textures = d.textures.iter().filter(|t| !t.is_empty()).map(|t| decal_texture(t)).collect();
        out.push(decal(kind, textures, d.position, d.heading, d.size, d.lod, d.army));
    }
    for sp in &p.splats {
        out.push(decal(decal_kind::ALBEDO, vec![splat_texture(&sp.texture)], sp.position, sp.heading, sp.size, sp.lod, sp.army));
    }
    out
}

/// The range overlays' kinds, by their `OVERLAY<kind>` category (FAF adds
/// them to unit blueprints in `blueprints-units.lua`).
pub const RANGE_KINDS: [&str; 11] = ["ANTIAIR", "ANTINAVY", "DIRECTFIRE", "INDIRECTFIRE", "COUNTERMEASURE", "DEFENSE", "MISC", "RADAR", "SONAR", "OMNI", "COUNTERINTEL"];

/// Each blueprint's placement ghost assist ring (MohoEngine.dll 0x103b5fd0:
/// `AI.ShowAssistRangeOnSelect` ? `AI.GuardScanRadius` (if above 0) : 0;
/// read only by the placement ghost's rings, 0x103b7e50).
fn blueprint_assist_range(lua: &mlua::Lua, ids: &[String]) -> Vec<f32> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            let ai = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten()).and_then(|bp| bp.raw_get::<Option<LuaTable>>("AI").ok().flatten());
            match ai {
                Some(ai) if ai.raw_get::<Option<bool>>("ShowAssistRangeOnSelect").ok().flatten() == Some(true) => (ai.raw_get::<Option<f64>>("GuardScanRadius").ok().flatten().unwrap_or(0.0) as f32).max(0.0),
                _ => 0.0,
            }
        })
        .collect()
}

/// Each blueprint's `Physics.Elevation` (see [`Snapshot::blueprint_elevation`]).
fn blueprint_elevation(lua: &mlua::Lua, ids: &[String]) -> Vec<f32> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            let physics = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten()).and_then(|bp| bp.raw_get::<Option<LuaTable>>("Physics").ok().flatten());
            physics.and_then(|p| p.raw_get::<Option<f64>>("Elevation").ok().flatten()).unwrap_or(0.0) as f32
        })
        .collect()
}

/// Each blueprint's overlay ranges (see [`Snapshot::blueprint_ranges`]):
/// weapons by `RangeCategory` (`UWRC_<kind>`, min and max radius; a weapon
/// shows its `EffectiveRadius` when it has one, as moho's unit sync and range
/// overlay do, MohoEngine.dll 0x1028b6fa, 0x104814a0), the
/// shield's radius (defense), `AI.StagingPlatformScanRadius` (misc: FAF puts
/// engineers' build range there), radar / sonar / omni radii, and the
/// largest stealth or cloak field (counter-intel).
fn blueprint_ranges(lua: &mlua::Lua, ids: &[String]) -> Vec<Vec<(u8, f32, f32)>> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    let kind = |name: &str| RANGE_KINDS.iter().position(|k| *k == name).map(|k| k as u8);
    let num = |t: &LuaTable, k: &str| t.raw_get::<Option<f64>>(k).ok().flatten().unwrap_or(0.0) as f32;
    let sub = |t: &LuaTable, k: &str| t.raw_get::<Option<LuaTable>>(k).ok().flatten();
    ids.iter()
        .map(|id| {
            let mut out = Vec::new();
            let Some(bp) = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten()) else { return out };
            if let Some(weapons) = sub(&bp, "Weapon") {
                for w in weapons.sequence_values::<LuaTable>().flatten() {
                    let category: Option<String> = w.raw_get("RangeCategory").ok().flatten();
                    let Some(k) = category.as_deref().and_then(|c| c.strip_prefix("UWRC_")).and_then(|c| kind(&c.to_uppercase())) else { continue };
                    // `EffectiveRadius` defaults to -1: unset.
                    let effective = w.raw_get::<Option<f64>>("EffectiveRadius").ok().flatten().filter(|&e| e >= 0.0).map(|e| e as f32);
                    let max = effective.unwrap_or_else(|| num(&w, "MaxRadius"));
                    // A minimum beyond the effective range doesn't show.
                    let min = num(&w, "MinRadius");
                    let min = if effective.is_some_and(|e| min > e) { 0.0 } else { min };
                    if max > 0.0 {
                        out.push((k, min, max));
                    }
                }
            }
            let shield = sub(&bp, "Defense").and_then(|d| sub(&d, "Shield")).map_or(0.0, |s| num(&s, "ShieldSize") * 0.5);
            let staging = sub(&bp, "AI").map_or(0.0, |a| num(&a, "StagingPlatformScanRadius"));
            let intel = sub(&bp, "Intel");
            let intel_num = |k: &str| intel.as_ref().map_or(0.0, |i| num(i, k));
            let counter = intel_num("RadarStealthFieldRadius").max(intel_num("SonarStealthFieldRadius")).max(intel_num("CloakFieldRadius"));
            for (name, r) in [("DEFENSE", shield), ("MISC", staging), ("RADAR", intel_num("RadarRadius")), ("SONAR", intel_num("SonarRadius")), ("OMNI", intel_num("OmniRadius")), ("COUNTERINTEL", counter)] {
                if r > 0.0 {
                    out.extend(kind(name).map(|k| (k, 0.0, r)));
                }
            }
            out
        })
        .collect()
}

/// `StrategicIconName` of each blueprint (empty when it has none).
/// Each blueprint's selection box (see [`Snapshot::blueprint_selection`]).
fn blueprint_selection(lua: &mlua::Lua, ids: &[String]) -> Vec<[f32; 6]> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            let Some(bp) = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten()) else { return [0.0; 6] };
            let get = |k: &str| bp.raw_get::<Option<f64>>(k).ok().flatten().unwrap_or(0.0) as f32;
            [get("SelectionSizeX"), get("SelectionSizeZ"), get("SelectionThickness"), get("SelectionCenterOffsetX"), get("SelectionCenterOffsetY"), get("SelectionCenterOffsetZ")]
        })
        .collect()
}

/// Each blueprint's pick box fields (see [`Snapshot::blueprint_pick`]).
fn blueprint_pick(lua: &mlua::Lua, ids: &[String]) -> Vec<[f32; 5]> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            let Some(bp) = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten()) else { return [0.0, 0.5, 1.0, 1.0, 1.0] };
            let get = |k: &str, d: f64| bp.raw_get::<Option<f64>>(k).ok().flatten().unwrap_or(d) as f32;
            [get("SelectionMeshUseTopAmount", 0.0), get("SelectionYOffset", 0.5), get("SelectionMeshScaleX", 1.0), get("SelectionMeshScaleY", 1.0), get("SelectionMeshScaleZ", 1.0)]
        })
        .collect()
}

/// A blueprint's lifebar from its `LifeBarSize`, `LifeBarHeight` and
/// `LifeBarOffset` (`None`: not given), with moho's defaults: one not
/// given is the `REntityBlueprint` constructor's (MohoEngine.dll
/// 0x10100840: size 1 at +0x100, height 0.1 at +0x104, offset 0 at
/// +0xfc); a size or height of 0 or less is the lifebar's own fallback
/// (0x104213f0 reads 1.5 and 0.125 from .data 0x10898ddc / 0x10898dd8). A
/// probe of FAF (`probe_gfx_lifebars`) measured the size: a blueprint
/// without `LifeBarSize` draws 1 world unit wide whatever its `SizeX`, and
/// without `LifeBarOffset` sits at its position.
fn lifebar([size, height, offset]: [Option<f32>; 3]) -> [f32; 3] {
    let or = |v: Option<f32>, unset: f32, zero: f32| v.map_or(unset, |v| if v > 0.0 { v } else { zero });
    [or(size, 1.0, 1.5), or(height, 0.1, 0.125), offset.unwrap_or(0.0)]
}

/// Each blueprint's lifebar (see [`Snapshot::blueprint_lifebars`]).
fn blueprint_lifebars(lua: &mlua::Lua, ids: &[String]) -> Vec<[f32; 3]> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            let Some(bp) = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten()) else { return lifebar([None; 3]) };
            if bp.raw_get::<Option<bool>>("LifeBarRender").ok().flatten() == Some(false) {
                return [-1.0, 0.0, 0.0];
            }
            lifebar(["LifeBarSize", "LifeBarHeight", "LifeBarOffset"].map(|k| bp.raw_get::<Option<f64>>(k).ok().flatten().map(|v| v as f32)))
        })
        .collect()
}

/// The mesh render index and scale of each unit a player can build (a
/// `BUILTBY*` category; `u32::MAX`: other blueprints, or no mesh), for the
/// placement ghost. Mobile units too, not just structures: the cheat menu's
/// spawn mode (FAF's `createunit.lua`) shows the unit, a ship or an
/// aircraft, as the ghost. Civilian and campaign units are left out (several
/// name meshes the game data lacks). Registers the meshes (render-side
/// numbering, not sim state); the renderer loads one only when it draws it.
fn blueprint_meshes(lua: &mlua::Lua, ids: &[String]) -> Vec<GhostMesh> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    let domain = crate::engine::api::categories::domain(lua).ok();
    let built: Vec<_> = domain.iter().flat_map(|d| d.named.iter().filter(|(n, _)| n.starts_with("BUILTBY")).map(|(_, s)| s.clone())).collect();
    ids.iter()
        .enumerate()
        .map(|(i, id)| {
            if !built.iter().any(|s| s.contains(i as u32)) {
                return GhostMesh::NONE;
            }
            bps.as_ref()
                .and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten())
                .and_then(|bp| {
                    let mesh = crate::engine::api::mesh::render_index_for(lua, &bp).ok().flatten()?;
                    let scale = crate::engine::api::entity::blueprint_scale(&bp).map_or(1.0, |s| s.to_num::<f32>());
                    let under_water = crate::engine::sim::layer::stands_under_water(&bp).unwrap_or(false);
                    Some(GhostMesh { mesh, scale, under_water })
                })
                .unwrap_or(GhostMesh::NONE)
        })
        .collect()
}

fn blueprint_icons(lua: &mlua::Lua, ids: &[String]) -> Vec<String> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            bps.as_ref()
                .and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten())
                .and_then(|bp| bp.raw_get::<Option<String>>("StrategicIconName").ok().flatten())
                .unwrap_or_default()
        })
        .collect()
}

/// The icon name a radar contact's shape is read from: a stock name
/// (`icon_<class>...`) says its class itself; a mod's own icon
/// (`<mod>/<icon>`) doesn't, so the unit's `Physics.MotionType` does.
fn contact_icon(icon: &str, motion: Option<&str>) -> String {
    if icon.is_empty() || icon.starts_with("icon_") {
        return icon.to_owned();
    }
    match motion {
        Some("RULEUMT_None") => "icon_structure",
        Some("RULEUMT_Water" | "RULEUMT_SurfacingSub") => "icon_ship",
        Some("RULEUMT_Air") => "icon_fighter",
        _ => "icon_land",
    }
    .to_owned()
}

fn blueprint_contacts(lua: &mlua::Lua, ids: &[String], icons: &[String]) -> Vec<String> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .zip(icons)
        .map(|(id, icon)| {
            let motion = bps
                .as_ref()
                .and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten())
                .and_then(|bp| bp.raw_get::<Option<LuaTable>>("Physics").ok().flatten())
                .and_then(|p| p.raw_get::<Option<String>>("MotionType").ok().flatten());
            contact_icon(icon, motion.as_deref())
        })
        .collect()
}

/// `Display.IconFadeInZoom` of each blueprint: the camera zoom its
/// strategic icon shows from. 130 (nearly every unit's) when unset.
fn blueprint_icon_zoom(lua: &mlua::Lua, ids: &[String]) -> Vec<f32> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            bps.as_ref()
                .and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten())
                .and_then(|bp| bp.raw_get::<Option<LuaTable>>("Display").ok().flatten())
                .and_then(|d| d.raw_get::<Option<f64>>("IconFadeInZoom").ok().flatten())
                .map_or(130.0, |z| z as f32)
        })
        .collect()
}

/// Which layer a blueprint's strategic icon draws in, under a selected
/// unit's (3) and the hovered one: 2 when `StrategicIconSortPriority` is
/// under 65 (commanders, experimentals, T3 aircraft, mass extractors, intel structures), 1 for aircraft
/// (`Air.CanFly`), else 0. FA's icon pass (SupremeCommander.exe 0x8616a2,
/// the priority test at 0x861eb0) keeps four lists and draws them in that
/// order, each in entity order; it doesn't sort by the priority itself.
pub fn icon_layer(priority: Option<f64>, can_fly: bool) -> u8 {
    if priority.unwrap_or(0.0) < 65.0 {
        2
    } else if can_fly {
        1
    } else {
        0
    }
}

fn blueprint_icon_layer(lua: &mlua::Lua, ids: &[String]) -> Vec<u8> {
    use mlua::prelude::*;
    let bps: Option<LuaTable> = lua.globals().raw_get("__blueprints").ok().flatten();
    ids.iter()
        .map(|id| {
            let bp = bps.as_ref().and_then(|b| b.raw_get::<Option<LuaTable>>(id.as_str()).ok().flatten());
            let priority = bp.as_ref().and_then(|bp| bp.raw_get::<Option<f64>>("StrategicIconSortPriority").ok().flatten());
            let can_fly = bp
                .as_ref()
                .and_then(|bp| bp.raw_get::<Option<LuaTable>>("Air").ok().flatten())
                .and_then(|a| a.raw_get::<Option<bool>>("CanFly").ok().flatten())
                .unwrap_or(false);
            icon_layer(priority, can_fly)
        })
        .collect()
}

/// [`splat_texture`] of `name`, shared through `paths` (keyed by the
/// name's `Arc`; started over past a few dozen).
fn splat_path(paths: &mut Vec<(Arc<str>, Arc<str>)>, name: &Arc<str>) -> Arc<str> {
    if let Some((_, path)) = paths.iter().find(|(n, _)| Arc::ptr_eq(n, name)) {
        return path.clone();
    }
    if paths.len() >= 64 {
        paths.clear();
    }
    let path: Arc<str> = splat_texture(name).into();
    paths.push((name.clone(), path.clone()));
    path
}

/// A splat texture's path: bare names live in `/env/common/splats/`.
fn splat_texture(name: &str) -> String {
    let path = if name.starts_with('/') { name.to_lowercase() } else { format!("/env/common/splats/{}", name.to_lowercase()) };
    if path.ends_with(".dds") { path } else { format!("{path}.dds") }
}

/// Where each queued order of `unit` leads (formation orders: its slot),
/// then a factory's command queue (its rally orders: the command graph
/// draws them from the factory, as moho's does for a factory's
/// `GetFactoryCommandQueue`). Their ETAs are [`order_etas`]'s, over every
/// unit's markers at once.
fn order_markers(
    world: &EntityWorld,
    commands: &crate::engine::sim::command::Commands,
    unit: u32,
    started: &std::collections::BTreeSet<crate::engine::sim::command::CommandId>,
    skirt: &dyn Fn(&str) -> Option<[f32; 4]>,
) -> Vec<OrderMarker> {
    use crate::engine::sim::command::{CommandKind, CommandTarget};
    if world.get(unit).is_none() {
        return Vec::new();
    }
    commands
        .queue(unit)
        .chain(commands.factory_queue(unit))
        .filter_map(|c| {
            let (at, node, target, movable) = match c.target {
                CommandTarget::Ground(p) => {
                    let movable = !(c.kind == CommandKind::BuildMobile && started.contains(&c.id));
                    match c.slot(unit) {
                        Some(s) => (crate::engine::sim::math::FxVec3 { x: p.x + s.dx, y: p.y, z: p.z + s.dz }, p, None, movable),
                        None => (p, p, None, movable),
                    }
                }
                CommandTarget::Entity(id) => {
                    let t = world.get(id).filter(|e| !e.destroyed)?;
                    let p = t.position();
                    (p, p, Some(id), t.kind == crate::engine::sim::entity::EntityKind::Unit)
                }
                CommandTarget::None => return None,
            };
            let blueprint = match (c.kind, &c.blueprint) {
                (CommandKind::BuildMobile, Some(bp)) => Some(bp.to_lowercase()),
                _ => None,
            };
            let site = blueprint.as_deref().and_then(skirt).map(|[x0, z0, x1, z1]| {
                let (x, z) = (node.x.to_num::<f32>(), node.z.to_num::<f32>());
                [x + x0, z + z0, x + x1, z + z1]
            });
            Some(OrderMarker { kind: c.kind as u8, command: c.id, at: f3(at), node: f3(node), site, blueprint, eta: 0.0, target, movable })
        })
        .collect()
}

/// What [`order_etas`] reads about the sim.
struct EtaInputs<'a> {
    world: &'a EntityWorld,
    commands: &'a crate::engine::sim::command::Commands,
    /// The structure each started build command is on.
    build_targets: &'a std::collections::BTreeMap<crate::engine::sim::command::CommandId, u32>,
    /// Blueprint `Economy.BuildTime`.
    build_time: &'a dyn Fn(&str) -> Option<f32>,
    /// The unit is an ENGINEER or a FACTORY (whose build rate counts).
    builds: &'a dyn Fn(u32) -> bool,
}

/// The waypoints' ETAs, as moho's command graph works them out
/// (`UICommandGraph.cpp`, MohoEngine.dll 0x103ef7c0, in ticks): a waypoint is
/// reached at the latest of its incoming lines (from a unit: now; from the
/// waypoint before: that one's ETA) plus the line's travel,
/// `ceil(distance x 10 / speed)` with the slowest `MaxSpeed` of the
/// order's units (0x103ef170); then a build order (BuildMobile /
/// BuildFactory) adds its work, `remaining x 10 / sum(1 / (BuildTime /
/// BuildRate))` over the order's ENGINEER / FACTORY units, remaining being
/// `1 - FractionComplete` of the structure they're on (0x103ef430, through
/// `/lua/game.lua` `GetConstructEconomyModel`). The economy doesn't come
/// into it: a stalled build's ETA holds still while it waits.
///
/// Ours also gathers everything working on one structure: the build
/// order's waypoint and the repair orders on the structure (helping build
/// it) share one ETA, the work done at the summed rate of every unit on it,
/// so the structure carries one label rather than one per order; and a
/// unit already at work on it has arrived (moho still counts its line to
/// the structure's centre, a few seconds for a builder standing in range).
fn order_etas(inputs: &EtaInputs, orders: &mut [(u32, Vec<OrderMarker>)]) {
    use crate::engine::sim::command::CommandKind as K;
    use std::collections::{BTreeMap, BTreeSet};
    let f = |v: crate::engine::sim::math::Fx| v.to_num::<f32>();
    let unit_of = |id: u32| inputs.world.get(id).filter(|e| !e.destroyed).and_then(|e| e.unit.as_deref().map(|u| (e, u)));
    // The structure (unfinished) each waypoint works on: a started build's,
    // or a repair order's target while it's being built.
    let job_of = |m: &OrderMarker| -> Option<u32> {
        let t = match K::from_u8(m.kind)? {
            K::BuildMobile | K::BuildFactory => *inputs.build_targets.get(&m.command)?,
            K::Repair => m.target?,
            _ => return None,
        };
        inputs.world.get(t).filter(|e| !e.destroyed && e.fraction_complete < crate::engine::sim::math::Fx::ONE).map(|_| t)
    };
    // Incoming lines by waypoint: (from: a unit or a waypoint, from point, to point).
    #[derive(Clone, Copy)]
    enum From {
        /// A unit; `true` when it's already at work on the waypoint's
        /// structure (it has arrived).
        Unit(bool),
        Node(u32),
    }
    let mut incoming: BTreeMap<u32, Vec<(From, [f32; 3], [f32; 3])>> = BTreeMap::new();
    let mut kinds: BTreeMap<u32, (u8, Option<String>, Option<u32>)> = BTreeMap::new();
    for (unit, marks) in orders.iter() {
        let Some((e, _)) = unit_of(*unit) else { continue };
        let focus = e.unit.as_deref().and_then(|u| u.focus);
        let mut from = (From::Unit(false), f3(e.position()));
        for (k, m) in marks.iter().enumerate() {
            if k == 0 {
                from.0 = From::Unit(focus.is_some() && focus == job_of(m));
            }
            incoming.entry(m.command).or_default().push((from.0, from.1, m.at));
            kinds.entry(m.command).or_insert_with(|| (m.kind, inputs.commands.get(m.command).and_then(|c| c.blueprint.as_ref()).map(|b| b.to_lowercase()), job_of(m)));
            from = (From::Node(m.command), m.at);
        }
    }
    // Each job's builders: every unit on it, and the units of every order
    // on it (those still on their way).
    let mut job_builders: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    for (&command, (_, _, job)) in &kinds {
        if let (Some(t), Some(c)) = (job, inputs.commands.get(command)) {
            job_builders.entry(*t).or_default().extend(c.units.iter().copied());
        }
    }
    if !job_builders.is_empty() {
        for e in inputs.world.iter().filter(|e| !e.destroyed) {
            if let Some(t) = e.unit.as_deref().and_then(|u| u.focus).filter(|t| job_builders.contains_key(t)) {
                job_builders.entry(t).or_default().insert(e.id);
            }
        }
    }
    // Rate (work per second, 1 = the whole structure) of a set of builders.
    let rate = |units: &mut dyn Iterator<Item = u32>, bp: &str| -> f32 {
        let Some(time) = (inputs.build_time)(bp).filter(|&t| t > 0.0) else { return 0.0 };
        units.filter(|&u| (inputs.builds)(u)).filter_map(|u| unit_of(u).map(|(_, d)| f(d.build_rate))).filter(|&r| r > 0.0).map(|r| r / time).sum()
    };
    // Work ticks by job: what's left of it at its builders' summed rate.
    let mut job_work: BTreeMap<u32, i64> = BTreeMap::new();
    for (&t, builders) in &job_builders {
        let Some(bp) = inputs.world.get(t).map(|e| e.cold.blueprint_id.to_lowercase()) else { continue };
        let left = 1.0 - inputs.world.get(t).map_or(0.0, |e| f(e.fraction_complete));
        let r = rate(&mut builders.iter().copied(), &bp);
        job_work.insert(t, if r > 0.0 { (left.max(0.0) * 10.0 / r) as i64 } else { 0 });
    }
    // Waypoints by job, so a job's waypoints finish together.
    let mut job_nodes: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (&command, (_, _, job)) in &kinds {
        if let Some(t) = job {
            job_nodes.entry(*t).or_default().push(command);
        }
    }
    // Slowest top speed of an order's units.
    let speed_of = |command: u32| -> f32 {
        inputs.commands.get(command).map_or(0.0, |c| {
            c.units.iter().filter_map(|&u| unit_of(u).map(|(_, d)| f(d.motion_params.max_speed))).filter(|&s| s > 0.0).fold(f32::INFINITY, f32::min)
        })
    };
    let speed_of = |command: u32| Some(speed_of(command)).filter(|s| s.is_finite()).unwrap_or(0.0);
    struct State<'s> {
        eta: BTreeMap<u32, i64>,
        busy: BTreeSet<u32>,
        incoming: &'s BTreeMap<u32, Vec<(From, [f32; 3], [f32; 3])>>,
        kinds: &'s BTreeMap<u32, (u8, Option<String>, Option<u32>)>,
        job_nodes: &'s BTreeMap<u32, Vec<u32>>,
        job_work: &'s BTreeMap<u32, i64>,
        /// A build not started yet: all of it, at its own units' rate.
        own_work: &'s BTreeMap<u32, i64>,
    }
    // When the units on `command`'s lines get there (ticks from now).
    fn arrival(s: &mut State, command: u32, speed_of: &dyn Fn(u32) -> f32) -> i64 {
        let speed = speed_of(command);
        let lines = s.incoming.get(&command).cloned().unwrap_or_default();
        let mut at = 0i64;
        for (from, a, b) in lines {
            // A unit's own node is a tick behind now (moho's, at 0x103ef869).
            let (start, there) = match from {
                From::Unit(there) => (-1, there),
                From::Node(n) => (node_eta(s, n, speed_of), false),
            };
            let d = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2) + (b[2] - a[2]).powi(2)).sqrt();
            let travel = if speed > 0.0 && !there { (d * 10.0 / speed).ceil() as i64 } else { 0 };
            at = at.max(start + travel);
        }
        at
    }
    fn node_eta(s: &mut State, command: u32, speed_of: &dyn Fn(u32) -> f32) -> i64 {
        if let Some(&e) = s.eta.get(&command) {
            return e;
        }
        // A loop back (patrols): as moho, the waypoint counts as now.
        if !s.busy.insert(command) {
            return 0;
        }
        let (_, _, job) = s.kinds.get(&command).cloned().unwrap_or((0, None, None));
        let eta = match job {
            Some(t) => {
                let nodes = s.job_nodes.get(&t).cloned().unwrap_or_default();
                let at = nodes.iter().map(|&n| arrival(s, n, speed_of)).max().unwrap_or(0);
                let eta = at + s.job_work.get(&t).copied().unwrap_or(0);
                for n in nodes {
                    s.eta.insert(n, eta);
                }
                eta
            }
            None => arrival(s, command, speed_of) + s.own_work.get(&command).copied().unwrap_or(0),
        };
        s.eta.insert(command, eta);
        eta
    }
    let mut own_work: BTreeMap<u32, i64> = BTreeMap::new();
    for (&command, (kind, bp, job)) in &kinds {
        if let (Some(K::BuildMobile | K::BuildFactory), Some(bp), None, Some(c)) = (K::from_u8(*kind), bp, job, inputs.commands.get(command)) {
            let r = rate(&mut c.units.iter().copied(), bp);
            own_work.insert(command, if r > 0.0 { (10.0 / r) as i64 } else { 0 });
        }
    }
    let mut s = State { eta: BTreeMap::new(), busy: BTreeSet::new(), incoming: &incoming, kinds: &kinds, job_nodes: &job_nodes, job_work: &job_work, own_work: &own_work };
    let commands: Vec<u32> = kinds.keys().copied().collect();
    for &command in &commands {
        node_eta(&mut s, command, &speed_of);
    }
    for (_, marks) in orders.iter_mut() {
        for m in marks {
            // Seconds; a waypoint with no time to it isn't labelled (moho's
            // ETA a tick before now, skipped at 0x103f0b96).
            m.eta = s.eta.get(&m.command).map_or(-1.0, |&t| if t > 0 { t as f32 / 10.0 } else { -1.0 });
        }
    }
}

/// Every mobile build queued by `view_army`'s units (every army's when
/// `None`: observers) whose structure isn't started, once per command, in
/// unit then queue order. The base game ghosts each one whether its builder
/// is selected or not (real game, `probe_rf_visual2` `eng-unsel`); another
/// army's, allies' included, aren't drawn, as Shift shows only the army's own.
fn queued_builds(
    world: &EntityWorld,
    commands: &crate::engine::sim::command::Commands,
    domain: &crate::engine::sim::category::CategoryDomain,
    view_army: Option<u32>,
    started: &std::collections::BTreeSet<crate::engine::sim::command::CommandId>,
) -> Vec<QueuedBuild> {
    use crate::engine::sim::command::{CommandKind, CommandTarget};
    let mut out: Vec<QueuedBuild> = Vec::new();
    for unit in commands.busy_units() {
        if !world.get(unit).is_some_and(|e| !e.destroyed && !e.cold.killed && (view_army.is_none() || e.army == view_army)) {
            continue;
        }
        for c in commands.queue(unit) {
            let (CommandKind::BuildMobile, CommandTarget::Ground(p), Some(bp)) = (c.kind, c.target, c.blueprint.as_deref()) else { continue };
            if started.contains(&c.id) || out.iter().any(|q| q.command == c.id) {
                continue;
            }
            let Some(blueprint) = domain.index_of(bp) else { continue };
            out.push(QueuedBuild { command: c.id, blueprint, position: f3(p) });
        }
    }
    out
}

/// Most selected units whose orders a snapshot carries.
const MAX_ORDER_UNITS: usize = 2000;

fn f3(v: crate::engine::sim::math::FxVec3) -> [f32; 3] {
    let (x, y, z) = v.to_f64();
    [x as f32, y as f32, z as f32]
}

/// A unit's economy a second as the interface reads it (`GetEconData`):
/// mass consumed, energy consumed, mass produced, energy produced, mass
/// requested, energy requested. Consumption is as served. A missile in
/// progress (its fractional economy event) shows as the unit's drain, as
/// moho's silo build sets the unit's maintenance cost (`probe_ui_units` A: a
/// tactical launcher reads 120 energy, 8.33 mass a second). `silo` is the
/// `SiloBuildingAmmo` state's index.
fn unit_econ(id: u32, u: &crate::engine::sim::entity::UnitData, silo: u32, events: Option<&crate::engine::sim::economy::EconomyEvents>) -> [f32; 6] {
    let f = |v: crate::engine::sim::math::Fx| v.to_num::<f32>();
    let served = f(u.resource_consumed);
    let (mut cm, mut ce) = if u.consumption_active { (f(u.consumption_mass), f(u.consumption_energy)) } else { (0.0, 0.0) };
    if u.states.contains(silo)
        && let Some(ev) = events
    {
        for e in ev.map.values().filter(|e| e.unit == id && !e.whole_steps && !e.held && !e.done()) {
            cm += f(e.mass) * 10.0;
            ce += f(e.energy) * 10.0;
        }
    }
    let (pm, pe) = if u.production_active { (f(u.production_mass), f(u.production_energy)) } else { (0.0, 0.0) };
    [cm * served, ce * served, pm, pe, cm, ce]
}

/// Whether the viewer (`view_army`) may see `owner`'s orders and unit
/// details: its own side's (allies included); observers (no view army)
/// see everyone's.
fn orders_visible(armies: Option<&crate::engine::sim::army::Armies>, view_army: Option<u32>, owner: Option<u32>) -> bool {
    match (view_army, owner) {
        (None, _) => true,
        (Some(v), Some(o)) => o == v || armies.is_some_and(|a| a.alliance(v, o) == crate::engine::sim::army::Alliance::Ally),
        (Some(_), None) => false,
    }
}

/// Debug extras the renderer asked for (read-only over the sim).
fn debug_data(lua: &mlua::Lua, req: &DebugRequest, view_army: Option<u32>, sink: &mut SnapshotSink) -> DebugData {
    use crate::engine::sim::command::{CommandTarget, Commands};
    use crate::engine::sim::weapon::{WeaponTarget, Weapons};
    let mut out = DebugData::default();
    let Some(world) = lua.app_data_ref::<EntityWorld>() else { return out };
    let commands = lua.app_data_ref::<Commands>();
    let weapons = lua.app_data_ref::<Weapons>();
    // Whose orders the player may see: its own side's (allies included);
    // observers (no view army) see everyone's. A selected enemy shows no
    // command graph, path or orders, and the interface gets no queue for it.
    let armies = lua.app_data_ref::<crate::engine::sim::army::Armies>();
    let orders_visible = |owner: Option<u32>| orders_visible(armies.as_deref(), view_army, owner);
    if let Some(e) = req.selected.and_then(|id| world.get(id)).filter(|e| !e.destroyed) {
        let f = |v: crate::engine::sim::math::Fx| v.to_num::<f32>();
        let mut sel = Selected {
            id: e.id,
            blueprint: e.cold.blueprint_id.clone(),
            army: e.army.unwrap_or(0),
            health: (f(e.health), f(e.max_health)),
            build: f(e.fraction_complete),
            ..Default::default()
        };
        if let Some(u) = e.unit.as_deref() {
            sel.layer = u.layer.as_str().to_string();
            sel.focus = u.focus;
            sel.speed = f(u.motion_state.speed);
            // The path line is a debug overlay (`--overlay paths`, the "unit paths" box): players don't see it.
            if let Some(p) = u.path.as_ref().filter(|_| req.paths && orders_visible(e.army)) {
                sel.path = p.waypoints[p.next.min(p.waypoints.len())..].iter().map(|w| f3(*w)).collect();
            }
        }
        if let Some(c) = &commands {
            sel.orders = c
                .queue(e.id)
                .filter(|_| orders_visible(e.army))
                .map(|cmd| {
                    let target = match cmd.target {
                        CommandTarget::Entity(t) => format!(" -> entity {t}"),
                        CommandTarget::Ground(p) => format!(" -> ({:.0}, {:.0})", p.x.to_num::<f32>(), p.z.to_num::<f32>()),
                        CommandTarget::None => String::new(),
                    };
                    let bp = cmd.blueprint.as_deref().map(|b| format!(" {b}")).unwrap_or_default();
                    format!("{:?}{bp}{target}", cmd.kind)
                })
                .collect();
        }
        if let Some(w) = &weapons {
            sel.weapons = w
                .iter()
                .filter(|s| s.unit == e.id)
                .map(|s| {
                    let target = match s.target {
                        Some(WeaponTarget::Entity(t)) => format!("target {t}"),
                        Some(WeaponTarget::Ground(_)) => "ground".to_string(),
                        None => "no target".to_string(),
                    };
                    format!("#{} range {:.0}, {target}, {}, reload {}", s.index, f(s.max_radius), if s.on_target { "on target" } else { "aiming" }, s.fire_clock)
                })
                .collect();
        }
        out.selected = Some(sel);
    }
    // Blueprint `Economy.BuildTime`, read once per blueprint per snapshot.
    let build_times = std::cell::RefCell::new(std::collections::BTreeMap::<String, Option<f32>>::new());
    let build_time = |bp: &str| -> Option<f32> {
        *build_times.borrow_mut().entry(bp.to_owned()).or_insert_with(|| {
            let bp = crate::engine::api::entity::blueprint_table(lua, crate::engine::api::blueprints::BlueprintKind::Unit, bp).ok()?;
            bp.get::<Option<mlua::Table>>("Economy").ok()??.get::<Option<f64>>("BuildTime").ok()?.map(|v| v as f32)
        })
    };
    if let Some(c) = &commands {
        // Shift held: the view army's busy units join the selection (both
        // sorted by id, so the merge stays in id order).
        let mut units = req.selection.clone();
        if req.all_orders {
            // Factories' rally orders too.
            units.extend(c.busy_units().chain(c.factories_with_orders()).filter(|&id| view_army.is_none() || world.get(id).is_some_and(|e| e.army == view_army)));
            units.sort_unstable();
            units.dedup();
        }
        let (started, build_targets) = lua
            .app_data_ref::<crate::engine::api::construction::Builds>()
            .map(|b| (b.started_commands(), b.targets()))
            .unwrap_or_default();
        out.orders = units
            .iter()
            .filter(|&&id| world.get(id).is_some_and(|e| !e.destroyed && !e.cold.killed && orders_visible(e.army)))
            .take(MAX_ORDER_UNITS)
            .map(|&id| (id, order_markers(&world, c, id, &started, &|bp| crate::engine::api::build::skirt_of(lua, bp).ok().flatten())))
            .filter(|(_, m)| !m.is_empty())
            .collect();
        if !out.orders.is_empty() {
            // (The world is borrowed here: categories by hand.)
            let domain = crate::engine::api::categories::domain(lua).ok();
            let sets: Vec<_> = ["ENGINEER", "FACTORY"].iter().filter_map(|n| domain.as_ref()?.named.get(*n).cloned()).collect();
            let builds = |u: u32| world.get(u).and_then(|e| e.category_index).is_some_and(|c| sets.iter().any(|s| s.contains(c)));
            order_etas(&EtaInputs { world: &world, commands: c, build_targets: &build_targets, build_time: &build_time, builds: &builds }, &mut out.orders);
        }
        if let Ok(domain) = crate::engine::api::categories::domain(lua) {
            out.queued_builds = queued_builds(&world, c, &domain, view_army, &started);
        }
    }
    if let Some(c) = &commands {
        let f = |v: crate::engine::sim::math::Fx| v.to_num::<f32>();
        // Who assists whom (current Guard / Repair orders), for the details.
        let mut assisting: std::collections::BTreeMap<u32, Vec<u32>> = Default::default();
        // And what each carries: one pass over the world, not one per unit.
        let mut cargo: std::collections::BTreeMap<u32, Vec<u32>> = Default::default();
        if !req.selection.is_empty() || req.hovered.is_some() {
            for e in world.iter().filter(|e| !e.destroyed && e.unit.is_some()) {
                if let Some(a) = e.attachment {
                    cargo.entry(a.parent).or_default().push(e.id);
                }
            }
            use crate::engine::sim::command::CommandKind as K;
            for u in c.busy_units() {
                if let Some(CommandTarget::Entity(t)) = c.current(u).filter(|cmd| matches!(cmd.kind, K::Guard | K::Repair)).map(|cmd| cmd.target) {
                    assisting.entry(t).or_default().push(u);
                }
            }
        }
        // Every unit's economy the interface may read (`GetEconData`): its
        // own side's (moho's FAF reads it for unselected units, e.g. the
        // assist-to-upgrade check of a mass extractor's adjacency) and the
        // selected ones'. Units with none are left out (the getter's zeros).
        {
            let silo = crate::engine::sim::unit_state::UnitStates::index("SiloBuildingAmmo").expect("unit state");
            let events = lua.app_data_ref::<crate::engine::sim::economy::EconomyEvents>();
            for e in world.units().filter(|e| !e.destroyed && !e.cold.killed) {
                let visible = orders_visible(e.army);
                let Some(u) = e.unit.as_deref().filter(|_| visible || req.selection.binary_search(&e.id).is_ok()) else { continue };
                if u.focus.is_some() || u.paused {
                    out.jobs.push((e.id, u.focus, u.paused));
                }
                let econ = unit_econ(e.id, u, silo, events.as_deref());
                if econ == [0.0; 6] {
                    continue;
                }
                out.econ.push((e.id, econ));
                if req.econ_overlay && visible {
                    let net = [econ[2] - econ[0], econ[3] - econ[1]];
                    if net != [0.0, 0.0] {
                        out.unit_econ.push((e.id, net));
                    }
                }
            }
        }
        // Units beyond the selection: the shown factory, and the hovered
        // unit with the chain it assists (FAF shows the queue of the factory
        // at its end), as far as the player sees their orders.
        let mut others: Vec<u32> = Vec::new();
        let mut hovered = req.hovered;
        while let Some(id) = hovered.filter(|id| !others.contains(id)) {
            others.push(id);
            hovered = c.current(id).filter(|cmd| cmd.kind == crate::engine::sim::command::CommandKind::Guard).and_then(|cmd| match cmd.target {
                CommandTarget::Entity(t) if world.get(id).is_some_and(|e| orders_visible(e.army)) => Some(t),
                _ => None,
            });
        }
        if let Some(f) = req.queue_factory.filter(|f| !others.contains(f)) {
            others.push(f);
        }
        others.retain(|id| req.selection.binary_search(id).is_err());
        out.units = req
            .selection
            .iter()
            .take(MAX_ORDER_UNITS)
            .chain(others.iter())
            .filter_map(|&id| {
                let e = world.get(id).filter(|e| !e.destroyed && !e.cold.killed)?;
                let u = e.unit.as_deref()?;
                // `BTreeMap` iterates in name order (deterministic).
                let stats = u.stats.iter().map(|(k, v)| (k.clone(), *v as f32)).collect();
                let fuel = if u.fuel_use_time > crate::engine::sim::math::Fx::ZERO { f(u.fuel_ratio) } else { -1.0 };
                // An enemy only hovered: what the panel shows of it, not
                // its orders, missiles or cargo.
                if !orders_visible(e.army) && req.selection.binary_search(&id).is_err() {
                    return Some(UnitDetail { id, stats, fuel, ..Default::default() });
                }
                let commands = c
                    .queue(id)
                    .filter(|_| orders_visible(e.army))
                    .map(|cmd| {
                        let at = match cmd.target {
                            CommandTarget::Ground(p) => f3(p),
                            CommandTarget::Entity(t) => world.get(t).map_or([0.0; 3], |t| f3(t.position())),
                            CommandTarget::None => f3(e.position()),
                        };
                        (cmd.kind as u8, cmd.blueprint.clone(), cmd.count, at)
                    })
                    .collect();
                let factory_commands = c
                    .factory_queue(id)
                    .filter(|_| orders_visible(e.army))
                    .map(|cmd| {
                        let at = match cmd.target {
                            CommandTarget::Ground(p) => f3(p),
                            CommandTarget::Entity(t) => world.get(t).map_or([0.0; 3], |t| f3(t.position())),
                            CommandTarget::None => f3(e.position()),
                        };
                        (cmd.kind as u8, at)
                    })
                    .collect();
                let building_silo = u.states.contains(crate::engine::sim::unit_state::UnitStates::index("SiloBuildingAmmo").expect("unit state"));
                Some(UnitDetail {
                    id,
                    commands,
                    factory_commands,
                    focus: u.focus,
                    fuel,
                    fire_state: u.fire_state,
                    script_bits: u.script_bits,
                    paused: u.paused,
                    overcharge_paused: u.overcharge_paused,
                    missiles: {
                        use crate::engine::sim::weapon::SiloKind;
                        let weapons = lua.app_data_ref::<crate::engine::sim::weapon::Weapons>();
                        let max = |kind: SiloKind| weapons.as_ref().map_or(0, |w| w.of(id).iter().filter(|s| s.silo == Some(kind)).map(|s| s.max_storage).max().unwrap_or(0)) as f32;
                        let (nuke_max, tac_max) = (max(SiloKind::Nuke), max(SiloKind::Tactical));
                        let building = if building_silo { 1.0 } else { 0.0 };
                        let nuke_building = if nuke_max > 0.0 && (u.nuke_ammo as f32) < nuke_max { building } else { 0.0 };
                        let tac_building = if nuke_max == 0.0 && tac_max > 0.0 { building } else { 0.0 };
                        [nuke_building, nuke_max, u.nuke_ammo as f32, tac_building, tac_max, u.tactical_ammo as f32]
                    },
                    creator: u.creator,
                    auto_mode: u.auto_mode,
                    auto_surface: u.auto_surface,
                    submerged: u.layer == crate::engine::sim::layer::Layer::Sub,
                    cargo: cargo.get(&id).cloned().unwrap_or_default(),
                    assisters: assisting.get(&id).cloned().unwrap_or_default(),
                    stunned: u.stunned_until > crate::engine::api::sim_time::current_tick(lua),
                    guarding: c.current(id).filter(|cmd| cmd.kind == crate::engine::sim::command::CommandKind::Guard).and_then(|cmd| match cmd.target {
                        CommandTarget::Entity(t) => Some(t),
                        _ => None,
                    }),
                    restricted: {
                        // Its own, and those of the upgrades it has queued
                        // (the interface offers what they will build).
                        let mut r = crate::engine::api::build::restricted_buildable(lua, &e.cold.blueprint_id, e.army, u.build_restrictions.clone()).unwrap_or_default();
                        for bp in c.queue(id).filter(|cmd| cmd.kind == crate::engine::sim::command::CommandKind::Upgrade).filter_map(|cmd| cmd.blueprint.as_deref()) {
                            r.extend(crate::engine::api::build::restricted_buildable(lua, bp, e.army, None).unwrap_or_default());
                        }
                        r.sort_unstable();
                        r.dedup();
                        r
                    },
                    caps: ((u.command_caps, u.toggle_caps) != (u.blueprint_command_caps, u.blueprint_toggle_caps)).then_some((u.command_caps, u.toggle_caps)),
                    stats,
                })
            })
            .collect();
    }
    if req.paths {
        out.paths = world
            .iter()
            .filter(|e| !e.destroyed)
            .filter_map(|e| {
                let p = e.unit.as_deref()?.path.as_deref()?;
                let mut pts = vec![f3(e.position())];
                pts.extend(p.waypoints[p.next.min(p.waypoints.len())..].iter().map(|w| f3(*w)));
                Some((e.id, pts))
            })
            .collect();
    }
    if req.weapon_ranges
        && let Some(w) = &weapons {
        out.ranges = w.iter().filter(|s| world.get(s.unit).is_some_and(|e| !e.destroyed)).map(|s| (s.unit, s.max_radius.to_num::<f32>())).collect();
    }
    // Grid overlay: rebuilt only when what it shows changed.
    let key = if let Some(layer) = req.nav_layer {
        lua.app_data_ref::<crate::engine::sim::nav::NavGrid>().map(|g| (layer, 0, g.version))
    } else if let Some(army) = req.threat_army {
        // Threat changes every tick: refresh about once a second.
        Some((10, army, (sink.tick / 10) as u32))
    } else {
        None
    };
    if key != sink.grid_key {
        sink.grid_key = key;
        sink.grid = match key {
            Some((layer, _, version)) if layer < 4 => lua.app_data_ref::<crate::engine::sim::nav::NavGrid>().map(|g| {
                // The 1x1 class of each overlay layer.
                let name = ["Vehicle1x1", "WaterLand1x1", "Water1x1", "Amphibious1x1"][layer as usize];
                let values = match g.class_named(name) {
                    Some(l) => (0..g.height).flat_map(|z| (0..g.width).map(move |x| (x, z))).map(|(x, z)| g.passable(l, x, z) as u8 as f32).collect(),
                    None => vec![0.0; (g.width * g.height) as usize],
                };
                Arc::new(GridOverlay { cols: g.width, rows: g.height, cell: 1.0, values, version: (layer as u64) << 32 | version as u64 })
            }),
            Some((_, army, version)) => {
                let armies = lua.app_data_ref::<crate::engine::sim::army::Armies>();
                lua.app_data_mut::<crate::engine::sim::threat::ThreatMap>().and_then(|mut m| {
                    crate::engine::api::threat::refresh(lua, &mut m);
                    let armies = armies?;
                    let enemy = |a: u32| armies.alliance(army, a) == crate::engine::sim::army::Alliance::Enemy;
                    let (cols, rows, cell, values) = m.grid_values(crate::engine::sim::threat::ThreatType::Overall, army, &enemy);
                    Some(Arc::new(GridOverlay { cols, rows, cell: cell as f32, values, version: 1 << 40 | (army as u64) << 32 | version as u64 }))
                })
            }
            None => None,
        };
    }
    out.grid = sink.grid.clone();
    out
}

/// What [`world_views`] builds: the pose ops by owner and hidden bones
/// (scratch kept by the sink), the entity views and their pose slices.
struct WorldViews {
    ops: Vec<(u32, Pose)>,
    hidden: Vec<(u32, u32)>,
    entities: Vec<EntityView>,
    poses: Vec<Pose>,
}

/// Numbers clip paths for the renderer: the sink's ids and paths. Exact
/// path first (no allocation), then lowercased.
fn intern_clip(clip_ids: &mut std::collections::HashMap<String, u32>, clips: &mut Vec<String>, path: &str) -> u32 {
    if let Some(&i) = clip_ids.get(path) {
        return i;
    }
    let lower = path.to_lowercase();
    let i = match clip_ids.get(&lower) {
        Some(&i) => i,
        None => {
            let i = clips.len() as u32;
            clips.push(lower.clone());
            clip_ids.insert(lower, i);
            i
        }
    };
    clip_ids.insert(path.to_owned(), i);
    i
}

/// A snapshot's entity side: hidden and placed bones, manipulator pose
/// ops (`clips` numbers clip paths), the views (props only when posed; the
/// rest come in `props` when they change) and their poses. Reads no Lua,
/// so it runs beside [`effect_views_with`]; within it the hidden bones,
/// the manipulator ops and the views are built side by side too (the
/// views of all props, then those not posed dropped: what picking only
/// the posed ones gives, without waiting for the ops).
fn world_views(
    world: &EntityWorld,
    owners: Option<&mut HiddenBoneOwners>,
    manips: Option<&crate::engine::sim::manipulator::Manipulators>,
    weapons: Option<&crate::engine::sim::weapon::Weapons>,
    clips: (&mut std::collections::HashMap<String, u32>, &mut Vec<String>),
    structure: Option<&crate::engine::sim::category::CategorySet>,
    tick: u64,
    out: &mut WorldViews,
) {
    let WorldViews { ops, hidden, entities, poses } = out;
    let mut placed = Vec::new();
    let (clip_ids, clips) = clips;
    rayon::join(
        || {
            rayon::join(
                || match owners {
                    Some(owners) => {
                        let _s = crate::prof_span!("snapshot hidden bones");
                        hidden_bones(world, owners, hidden, &mut placed);
                        crate::prof_plot!("snapshot hidden owners", owners.0.len());
                    }
                    None => hidden.clear(),
                },
                || match manips {
                    Some(m) => {
                        let _s = crate::prof_span!("snapshot poses");
                        manipulator_poses(m, weapons, world, |path| intern_clip(clip_ids, clips, path), ops);
                    }
                    None => ops.clear(),
                },
            )
        },
        || {
            let _s = crate::prof_span!("snapshot entities");
            build_where(world, structure, tick, entities, |_| true);
        },
    );
    crate::prof_plot!("snapshot hidden bones", hidden.len());
    crate::prof_plot!("snapshot placed ops", placed.len());
    let _s = crate::prof_span!("snapshot attach poses");
    if !placed.is_empty() {
        // After each owner's manipulator ops: both lists are by owner, so
        // one merge (what a stable sort of the two gave).
        let manip = std::mem::take(ops);
        ops.reserve(manip.len() + placed.len());
        let mut placed = placed.into_iter().peekable();
        for op in manip {
            while let Some(p) = placed.next_if(|p| p.0 < op.0) {
                ops.push(p);
            }
            ops.push(op);
        }
        ops.extend(placed);
    }
    crate::prof_plot!("snapshot pose ops", ops.len());
    // Props only when posed (their ops must attach to a view here).
    let posed = |id: u32| ops.binary_search_by_key(&id, |(o, _)| *o).is_ok() || hidden.binary_search_by_key(&id, |(o, _)| *o).is_ok();
    entities.retain(|v| v.kind != ViewKind::Prop || posed(v.id));
    crate::prof_plot!("snapshot world slots", world.as_slice().len());
    crate::prof_plot!("snapshot entity views", entities.len());
    attach_poses(entities, ops, hidden, poses);
    crate::prof_plot!("snapshot poses", poses.len());
}

/// [`world_views`] as it was built before it ran in parallel: one step
/// after another, the props picked as the views are built
/// (`RTS_SNAPSHOT_CHECK`'s reference).
fn world_views_serial(
    world: &EntityWorld,
    owners: Option<&mut HiddenBoneOwners>,
    manips: Option<&crate::engine::sim::manipulator::Manipulators>,
    weapons: Option<&crate::engine::sim::weapon::Weapons>,
    clips: (&mut std::collections::HashMap<String, u32>, &mut Vec<String>),
    structure: Option<&crate::engine::sim::category::CategorySet>,
    tick: u64,
    out: &mut WorldViews,
) {
    let WorldViews { ops, hidden, entities, poses } = out;
    let mut placed = Vec::new();
    match owners {
        Some(owners) => hidden_bones(world, owners, hidden, &mut placed),
        None => hidden.clear(),
    }
    let (clip_ids, clips) = clips;
    match manips {
        Some(m) => manipulator_poses(m, weapons, world, |path| intern_clip(clip_ids, clips, path), ops),
        None => ops.clear(),
    }
    if !placed.is_empty() {
        ops.extend(placed);
        ops.sort_by_key(|(owner, _)| *owner);
    }
    let posed = |id: u32| ops.binary_search_by_key(&id, |(o, _)| *o).is_ok() || hidden.binary_search_by_key(&id, |(o, _)| *o).is_ok();
    build_where(world, structure, tick, entities, |e| e.kind != EntityKind::Prop || posed(e.id));
    attach_poses(entities, ops, hidden, poses);
}

/// `RTS_SNAPSHOT_CHECK=1`: every snapshot's entity side and effects are
/// built again serially and must match field for field (testing the
/// parallel builders against the plain path).
fn check_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RTS_SNAPSHOT_CHECK").is_ok_and(|v| v != "0"))
}

#[allow(clippy::too_many_arguments)]
fn check_against_serial(
    world: &EntityWorld,
    owners: Option<&mut HiddenBoneOwners>,
    manips: Option<&crate::engine::sim::manipulator::Manipulators>,
    weapons: Option<&crate::engine::sim::weapon::Weapons>,
    clips: (&mut std::collections::HashMap<String, u32>, &mut Vec<String>),
    structure: Option<&crate::engine::sim::category::CategorySet>,
    tick: u64,
    presentation: Option<&crate::engine::sim::presentation::Presentation>,
    beams: Option<&crate::engine::api::beam::Beams>,
    built: &WorldViews,
    effects: &[EffectView],
    curves: &[EffectCurve],
) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CHECKED: AtomicU64 = AtomicU64::new(0);
    FORCE_SERIAL.store(true, Ordering::Relaxed);
    let mut serial = WorldViews { ops: Vec::new(), hidden: Vec::new(), entities: Vec::new(), poses: Vec::new() };
    world_views_serial(world, owners, manips, weapons, clips, structure, tick, &mut serial);
    let (mut serial_effects, mut serial_curves) = (Vec::new(), Vec::new());
    if let Some(p) = presentation {
        effect_views_with(world, p, beams, &mut serial_effects, &mut serial_curves);
    }
    FORCE_SERIAL.store(false, Ordering::Relaxed);
    let same = |what: &str, a: String, b: String| assert!(a == b, "snapshot check: {what} differ from the serial build");
    same("pose ops", format!("{:?}", built.ops), format!("{:?}", serial.ops));
    same("hidden bones", format!("{:?}", built.hidden), format!("{:?}", serial.hidden));
    same("entity views", format!("{:?}", built.entities), format!("{:?}", serial.entities));
    same("poses", format!("{:?}", built.poses), format!("{:?}", serial.poses));
    same("effects", format!("{:?}", effects), format!("{:?}", serial_effects));
    same("effect curves", format!("{:?}", curves), format!("{:?}", serial_curves));
    let n = CHECKED.fetch_add(1, Ordering::Relaxed) + 1;
    if n % 1000 == 0 {
        tracing::info!(snapshots = n, entities = built.entities.len(), effects = effects.len(), "snapshot check: parallel build matches the serial one");
    }
}

/// End of tick: offer a snapshot if a renderer is attached. `started` is
/// when the tick began: the snapshot's `tick_ms` (the renderer's status bar)
/// is taken as the last thing before it is sent, so it covers the whole
/// tick, this build included, but for what comes after ([`spent_after`]).
pub fn publish(lua: &mlua::Lua, started: std::time::Instant) {
    // Renderer-only work: it must not move the gcid counter (a run with a
    // window and one without are the same game; `docs/architecture/replays.md`).
    let _frozen = has_sink(lua).then(|| crate::engine::lua::heap_snapshot::FrozenGcids::new(lua));
    offer(lua, Some(started), true);
}

/// The tick just published went on for `time` (the Lua garbage collection):
/// counted in the next snapshot's `tick_ms`. Display only.
pub fn spent_after(lua: &mlua::Lua, time: std::time::Duration) {
    if let Some(mut sink) = lua.app_data_mut::<SnapshotSink>() {
        sink.after = time;
    }
}

/// Offers the current tick's snapshot again (no tick advance): while the sim
/// is held (`--screenshot-tick`), so a snapshot dropped on a full channel
/// still reaches the renderer, and while it is paused, when the renderer
/// wants more of it ([`request_changed`]).
pub fn republish(lua: &mlua::Lua) {
    let _frozen = has_sink(lua).then(|| crate::engine::lua::heap_snapshot::FrozenGcids::new(lua));
    offer(lua, None, false);
}

/// The renderer asked for everything again ([`DebugRequest::resync`]) and
/// hasn't had it: a sim that isn't ticking (paused, over) offers its
/// snapshot again for that.
pub fn resync_wanted(lua: &mlua::Lua) -> bool {
    lua.app_data_ref::<SnapshotSink>().is_some_and(|s| s.resyncing || s.request.lock().is_ok_and(|r| r.resync))
}

/// The renderer wants something else than the last snapshot answered
/// ([`DebugRequest`]: units selected, Shift held, a build ghost moved): a
/// paused sim offers its tick again with the answer, as moho's paused
/// interface reads its units directly. Not in lockstep with a consumer,
/// which gets one snapshot a tick.
pub fn request_changed(lua: &mlua::Lua) -> bool {
    lua.app_data_ref::<SnapshotSink>().is_some_and(|s| s.consumer.is_none() && s.request.lock().is_ok_and(|r| *r != s.answered))
}

/// A renderer is attached.
fn has_sink(lua: &mlua::Lua) -> bool {
    lua.app_data_ref::<SnapshotSink>().is_some()
}

pub fn game_over_delivered(lua: &mlua::Lua) -> bool {
    lua.app_data_ref::<SnapshotSink>().is_none_or(|s| s.sent_game_over)
}

fn offer(lua: &mlua::Lua, started: Option<std::time::Instant>, advance: bool) {
    let Some(mut sink) = lua.app_data_mut::<SnapshotSink>() else {
        // No renderer to hear them.
        if let Some(mut p) = lua.app_data_mut::<crate::engine::sim::presentation::Presentation>() {
            p.sounds.clear();
            p.camera_shakes.clear();
            p.upgrades.clear();
            p.camera_follows.clear();
            p.launches.clear();
        }
        return;
    };
    if advance {
        sink.tick += 1;
    }
    // The renderer is behind (game speed above its frame rate): this
    // snapshot couldn't be sent, so don't build it. One-off data and Sync
    // tables go with the next one; sounds too, the latest few.
    if sink.consumer.is_none() && sink.in_flight.load(std::sync::atomic::Ordering::Acquire) >= CHANNEL_SLOTS {
        if let Some(mut p) = lua.app_data_mut::<crate::engine::sim::presentation::Presentation>() {
            let excess = p.sounds.len().saturating_sub(crate::engine::sim::presentation::MAX_PENDING_SOUNDS);
            p.sounds.drain(..excess);
            // Skipped snapshots: the next one's previous lacks these shots
            // by more than a tick; drawing them where they are is fine.
            p.launches.clear();
        }
        return;
    }
    let head_span = crate::prof_span!("snapshot head");
    let request = sink.request.lock().map(|mut r| DebugRequest { resync: std::mem::take(&mut r.resync), ..r.clone() }).unwrap_or_default();
    if request.resync {
        sink.resync();
    }
    // Who the snapshot shows the world to (`None`: everything), and in
    // which fog mode, if any.
    let view_army = fog::view_army(lua, request.view);
    let view = fog::view(lua, &request, view_army);
    let domain = crate::engine::api::categories::domain(lua).ok();
    let structure = domain.as_ref().and_then(|d| d.named.get("STRUCTURE"));
    // (Input numbering, as `player_input::tick`'s `now`: the commands
    // stamped up to it have run this tick.)
    let done = crate::engine::api::sim_time::current_tick(lua).saturating_sub(1);
    let local_acked = lua.app_data_mut::<crate::engine::sim::input::InputLink>().map_or(0, |mut l| l.acked(done));
    let mut snap = Snapshot { tick: sink.tick, local_acked, sim_tick: crate::engine::api::sim_time::current_tick(lua), game_over: crate::engine::api::sim_time::has_ended(lua), campaign_mode: crate::engine::sync::campaign_mode(lua), ..Default::default() };
    // Props changed since the last delivered snapshot.
    drop(head_span);
    let mut prop_ids = std::mem::take(&mut sink.pending_props);
    if let Some(mut w) = lua.app_data_mut::<EntityWorld>() {
        prop_ids.extend(w.take_prop_changes());
        prop_ids.sort_unstable();
        prop_ids.dedup();
    }
    if let Some(world) = lua.app_data_ref::<EntityWorld>() {
        let world: &EntityWorld = &world;
        let mut owners = lua.app_data_mut::<HiddenBoneOwners>();
        let manips = lua.app_data_ref::<crate::engine::sim::manipulator::Manipulators>();
        let weapons = lua.app_data_ref::<crate::engine::sim::weapon::Weapons>();
        let presentation = lua.app_data_ref::<crate::engine::sim::presentation::Presentation>();
        let beams = lua.app_data_ref::<crate::engine::api::beam::Beams>();
        let tick_now = snap.sim_tick;
        let mut out = WorldViews { ops: std::mem::take(&mut sink.pose_ops), hidden: std::mem::take(&mut sink.hidden), entities: Vec::new(), poses: Vec::new() };
        let (mut effects, mut curves) = (Vec::new(), Vec::new());
        {
            let SnapshotSink { clip_ids, clips, .. } = &mut *sink;
            let (manips, weapons, presentation, beams) = (manips.as_deref(), weapons.as_deref(), presentation.as_deref(), beams.as_deref());
            let mut owners = owners.as_deref_mut();
            // The entity side and the effects read nothing of each other:
            // built side by side (each splits further when large), so the
            // sim thread doesn't wait for one after the other.
            rayon::join(
                || world_views(world, owners.as_deref_mut(), manips, weapons, (&mut *clip_ids, &mut *clips), structure, tick_now, &mut out),
                || {
                    if let Some(p) = presentation {
                        let _s = crate::prof_span!("snapshot effects");
                        effect_views_with(world, p, beams, &mut effects, &mut curves);
                    }
                },
            );
            if check_enabled() {
                check_against_serial(world, owners, manips, weapons, (clip_ids, clips), structure, tick_now, presentation, beams, &out, &effects, &curves);
            }
        }
        crate::prof_plot!("snapshot effects", effects.len());
        crate::prof_plot!("snapshot effect curves", curves.len());
        if let Some(p) = presentation.as_deref() {
            snap.new_effect_assets = p.assets.iter().enumerate().skip(sink.sent_effect_assets).map(|(i, a)| (i as u32, a.clone())).collect();
            snap.new_effect_sources = p.asset_sources.range(sink.sent_effect_assets as u32..).map(|(i, s)| (*i, s.clone())).collect();
        }
        snap.effects = effects;
        snap.effect_curves = curves;
        snap.entities = std::mem::take(&mut out.entities);
        snap.poses = std::mem::take(&mut out.poses);
        sink.pose_ops = out.ops;
        snap.engine_counts = EngineCounts::of(world);
        sink.hidden = out.hidden;
        {
            let _b = crate::prof_span!("snapshot busy + props");
            if let Some(c) = lua.app_data_ref::<crate::engine::sim::command::Commands>() {
                snap.busy.extend(c.busy_units());
                snap.busy.sort_unstable();
                snap.busy.dedup();
            }
            let mut attached = Vec::new();
            world.attached_into(&mut attached);
            // Only the viewer's side's cargo (as its units' details).
            let armies = lua.app_data_ref::<crate::engine::sim::army::Armies>();
            snap.carriers.extend(
                attached
                    .into_iter()
                    .filter(|&id| world.get(id).is_some_and(|e| orders_visible(armies.as_deref(), view_army, e.army)))
                    .filter_map(|id| crate::engine::api::transport::transported_by(world, id).map(|t| (id, t))),
            );
            if !sink.sent_props {
                let mut props = Vec::new();
                build_where(world, structure, snap.sim_tick, &mut props, |e| e.kind == EntityKind::Prop);
                snap.props = Some(Arc::new(props));
            } else {
                snap.prop_changes = prop_ids
                    .iter()
                    .map(|&id| (id, world.get(id).filter(|e| !e.destroyed && e.kind == EntityKind::Prop).map(|e| view_of(e, structure, tick_now))))
                    .collect();
            }
        }
    }
    let mid_span = crate::prof_span!("snapshot assets + armies");
    snap.new_clips = sink.clips.iter().enumerate().skip(sink.sent_clips).map(|(i, c)| (i as u32, c.clone())).collect();
    if let Some(t) = lua.app_data_ref::<Terrain>()
        && sink.terrain_version != Some(t.version) {
        snap.terrain = Some(Arc::new(TerrainView {
            width: t.width,
            height: t.height,
            heights: t.heights_f32(),
            water: t.water_surface.map(|w| w.to_num::<f32>()),
            map: lua.app_data_ref::<MapPath>().map(|p| p.0.clone()),
        }));
    }
    if !sink.sent_blueprints {
        if let Some(d) = &domain {
            let ids: Vec<String> = d.entries.iter().map(|(id, _)| id.clone()).collect();
            snap.blueprint_caps = Some(Arc::new(blueprint_caps(lua, &ids)));
            snap.blueprint_order_categories = Some(Arc::new(blueprint_order_categories(lua, d)));
            snap.blueprint_transport = Some(Arc::new(blueprint_transport(lua, &ids)));
            snap.blueprint_selection_priority = Some(Arc::new(blueprint_selection_priority(lua, &ids)));
            snap.blueprint_unselectable = Some(Arc::new(blueprint_unselectable(lua, &ids)));
            let icons = blueprint_icons(lua, &ids);
            snap.blueprint_contacts = Some(Arc::new(blueprint_contacts(lua, &ids, &icons)));
            snap.blueprint_icons = Some(Arc::new(icons));
            snap.blueprint_icon_zoom = Some(Arc::new(blueprint_icon_zoom(lua, &ids)));
            snap.blueprint_icon_layer = Some(Arc::new(blueprint_icon_layer(lua, &ids)));
            snap.blueprint_meshes = Some(Arc::new(blueprint_meshes(lua, &ids)));
            snap.blueprint_selection = Some(Arc::new(blueprint_selection(lua, &ids)));
            snap.blueprint_pick = Some(Arc::new(blueprint_pick(lua, &ids)));
            snap.blueprint_lifebars = Some(Arc::new(blueprint_lifebars(lua, &ids)));
            snap.blueprint_skirts = Some(Arc::new(ids.iter().map(|id| crate::engine::api::build::skirt_of(lua, id).ok().flatten()).collect()));
            snap.blueprint_ranges = Some(Arc::new(blueprint_ranges(lua, &ids)));
            snap.blueprint_assist_range = Some(Arc::new(blueprint_assist_range(lua, &ids)));
            snap.blueprint_elevation = Some(Arc::new(blueprint_elevation(lua, &ids)));
            snap.blueprints = Some(Arc::new(ids));
        }
        snap.deposits = lua.app_data_ref::<crate::engine::sim::deposit::Deposits>().map(|d| Arc::new(crate::engine::api::deposits::list(&d)));
    }
    if let Some(r) = lua.app_data_ref::<crate::engine::api::mesh::MeshRegistry>() {
        snap.new_meshes = r.assets.iter().enumerate().skip(sink.sent_meshes).map(|(i, a)| (i as u32, a.clone())).collect();
    }
    if let Some(icons) = lua.app_data_ref::<crate::engine::sim::projectile::ProjectileIcons>() {
        snap.new_projectile_icons = icons.0.iter().enumerate().skip(sink.sent_projectile_icons).map(|(i, icon)| (i as u32, icon.clone())).collect();
    }
    if !sink.sent_vfs {
        snap.vfs = lua.app_data_ref::<Arc<std::sync::RwLock<crate::engine::vfs::Vfs>>>().map(|v| v.clone());
        snap.script_cache = lua.app_data_ref::<Arc<crate::engine::lua::script_cache::ScriptCache>>().map(|c| c.clone());
    }
    if let Some(armies) = lua.app_data_ref::<crate::engine::sim::army::Armies>() {
        let r = |x: &crate::engine::sim::economy::ResourceState| [x.stored, x.capacity, x.income, x.requested, x.expense, x.reclaimed].map(|v| v.to_num::<f32>());
        snap.economy = armies.list.iter().map(|a| ArmyEconomy { army: a.index, mass: r(&a.economy.mass), energy: r(&a.economy.energy), resource_sharing: a.resource_sharing }).collect();
        if !sink.sent_blueprints {
            snap.scenario = scenario_info(lua).map(Arc::new);
            let source = crate::engine::api::command_source::local_source(lua);
            snap.local_army = armies.list.iter().find(|a| a.command_sources.contains(&source)).map(|a| a.index);
            snap.cheats = lua.app_data_ref::<crate::engine::api::command_source::Cheats>().is_some_and(|c| c.enabled);
            snap.armies = Some(Arc::new(armies.list.iter().map(|a| ArmyInfo { index: a.index, name: a.name.clone(), nickname: a.nickname.clone(), faction: a.faction, human: a.human, civilian: a.civilian }).collect()));
        }
        // The first snapshot's `local_army` covers the start (the player
        // may override it); later `SetFocusArmy` changes are sent.
        let focus = lua.app_data_ref::<crate::engine::api::army::FocusArmy>().map_or(-1, |f| f.0);
        if sink.sent_focus_army.is_some_and(|f| f != focus) {
            snap.focus_army = Some(focus);
        }
        sink.sent_focus_army = Some(focus);
        if sink.sent_army_display != Some(armies.display_version()) {
            snap.army_display = Some(Arc::new(armies.list.iter().map(|a| ArmyDisplay { army: a.index, color: a.color, player_color: a.player_color, show_score: a.show_score, ramp_band: armies.ramp_band(a.color) }).collect()));
            sink.sent_army_display = Some(armies.display_version());
        }
        if sink.sent_alliances != Some(armies.alliance_version()) {
            snap.alliances = Some(Arc::new(armies.alliances().collect()));
            sink.sent_alliances = Some(armies.alliance_version());
        }
    }
    drop(mid_span);
    let pres_span = crate::prof_span!("snapshot splats + decals");
    if let Some(mut p) = lua.app_data_mut::<crate::engine::sim::presentation::Presentation>() {
        let paths = &mut sink.splat_paths;
        snap.splats = std::mem::take(&mut p.fresh_splats)
            .into_iter()
            .map(|sp| GroundSplat {
                texture: splat_path(paths, &sp.texture),
                centre: sp.position.map(|v| v as f32),
                heading: sp.heading as f32,
                size: sp.size.map(|v| v as f32),
                created: sp.created,
                duration: sp.duration as f32,
                lod: sp.lod as f32,
                army: sp.army,
            })
            .collect();
        if sink.sent_decals != Some(p.decal_version) {
            snap.decals = Some(Arc::new(ground_decals(&p)));
            sink.sent_decals = Some(p.decal_version);
        }
        if sink.sent_custom_names != Some(p.custom_name_version)
            && let Some(world) = lua.app_data_ref::<EntityWorld>()
        {
            snap.custom_names = Some(Arc::new(world.iter().filter(|e| !e.destroyed).filter_map(|e| Some((e.id, e.unit.as_deref()?.custom_name.clone()?))).collect()));
            sink.sent_custom_names = Some(p.custom_name_version);
        }
        drop(pres_span);
        let _s = crate::prof_span!("snapshot sounds");
        // Nothing reads the shakes yet; don't let them pile up.
        p.camera_shakes.clear();
        snap.upgrades = std::mem::take(&mut p.upgrades);
        snap.camera_follows = std::mem::take(&mut p.camera_follows);
        snap.launches = std::mem::take(&mut p.launches);
        let sight = fog::SoundSight::new(lua, view);
        snap.sounds = p
            .sounds
            .drain(..)
            .filter(|e| e.position.is_none_or(|at| sight.hears(e.entity, at)))
            .map(|e| crate::audio::WorldSound { bank: e.bank, cue: e.cue, position: e.position, lod_cutoff: e.lod_cutoff })
            .collect();
        if !p.ambient.is_empty()
            && let Some(world) = lua.app_data_ref::<EntityWorld>() {
            // Loops of entities gone are dropped here (the sim never
            // reads this map).
            p.ambient.retain(|&id, _| world.get(id).is_some_and(|e| !e.destroyed));
            snap.ambients = p
                .ambient
                .iter()
                .filter_map(|(&entity, a)| {
                    let at = f3(world.get(entity)?.position());
                    sight.hears(Some(entity), at).then(|| crate::audio::Ambient { entity, bank: a.bank.clone(), cue: a.cue.clone(), position: at })
                })
                .collect();
        }
    }
    let tail_span = crate::prof_span!("snapshot placement");
    snap.placement = request
        .placement
        .iter()
        .take(PLACEMENT_QUERIES_MAX)
        .map(|(bp, at)| {
            use crate::engine::sim::math::{Fx, FxVec3};
            let pos = FxVec3 { x: Fx::from_num(at[0]), y: Fx::from_num(at[1]), z: Fx::from_num(at[2]) };
            let ok = crate::engine::api::build::can_build_at(lua, bp, pos).unwrap_or(false);
            let site = crate::engine::api::build::skirt_of(lua, bp).ok().flatten().map(|[x0, z0, x1, z1]| [at[0] + x0, at[2] + z0, at[0] + x1, at[2] + z1]);
            (bp.clone(), *at, site, ok)
        })
        .collect();
    drop(tail_span);
    snap.debug = {
        let _s = crate::prof_span!("snapshot debug + unit details");
        debug_data(lua, &request, view_army, &mut sink)
    };
    snap.debug.draw = crate::engine::api::debug_draw::current(lua);
    // (Before `fog::apply` cuts the entities down to the view army's.)
    snap.sightings = fog::sightings(lua, &mut sink.seat_fog, &request.sightings, &snap.entities);
    fog::apply(lua, &mut sink.fog, view, &mut snap);
    let tail_span = crate::prof_span!("snapshot sync");
    let (terrain_version, blueprints) = (lua.app_data_ref::<Terrain>().map(|t| t.version), snap.blueprints.is_some());
    let full_props = snap.props.is_some();
    let (meshes, vfs) = (snap.new_meshes.last().map(|(i, _)| *i as usize + 1), snap.vfs.is_some());
    let clips = snap.new_clips.last().map(|(i, _)| *i as usize + 1);
    let projectile_icons = snap.new_projectile_icons.last().map(|(i, _)| *i as usize + 1);
    let effect_assets = snap.new_effect_assets.last().map(|(i, _)| *i as usize + 1);
    let game_over = snap.game_over;
    snap.sync = lua.app_data_mut::<crate::engine::sync::PendingSync>().map(|mut p| std::mem::take(&mut p.0)).unwrap_or_default();
    drop(tail_span);
    let _send = crate::prof_span!("snapshot send");
    sink.in_flight.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    snap.engine_counts.platoons = lua.app_data_ref::<crate::engine::sim::platoon::Platoons>().map_or(0, |p| p.len() as u32);
    snap.engine_counts.decals = lua.app_data_ref::<crate::engine::sim::presentation::Presentation>().map_or(0, |p| p.decals.len() as u32);
    snap.engine_counts.lua_threads = lua.app_data_ref::<crate::engine::sim::scheduler::Scheduler>().map_or(0, |s| s.task_count() as u32);
    snap.ticket = Some(Ticket(sink.in_flight.clone()));
    snap.resync = sink.resyncing;
    // The whole tick, up to here (a held tick's repeats: none).
    if let Some(started) = started {
        snap.tick_ms = (started.elapsed() + std::mem::take(&mut sink.after)).as_secs_f32() * 1000.0;
    }
    // In lockstep with the consumer every snapshot goes (it waits for room).
    let sent = match &sink.consumer {
        Some(_) => sink.tx.send(snap).map_err(|e| TrySendError::Disconnected(e.0)),
        None => sink.tx.try_send(snap),
    };
    match sent {
        Ok(()) => {
            sink.delivered();
            sink.answered = request;
            // Only mark one-off data as delivered once it actually went out.
            if terrain_version.is_some() {
                sink.terrain_version = terrain_version;
            }
            sink.sent_blueprints |= blueprints;
            sink.sent_props |= full_props;
            sink.sent_vfs |= vfs;
            sink.sent_game_over |= game_over;
            sink.fog.delivered();
            if let Some(n) = meshes {
                sink.sent_meshes = n;
            }
            if let Some(n) = clips {
                sink.sent_clips = n;
            }
            if let Some(n) = projectile_icons {
                sink.sent_projectile_icons = n;
            }
            if let Some(n) = effect_assets {
                sink.sent_effect_assets = n;
            }
        }
        // Not delivered: keep its syncs, splats and prop changes for the next one.
        Err(TrySendError::Full(mut snap)) | Err(TrySendError::Disconnected(mut snap)) => {
            sink.pending_props = prop_ids;
            sink.fog.dropped();
            if let Some(mut p) = lua.app_data_mut::<crate::engine::sim::presentation::Presentation>() {
                let later = std::mem::take(&mut p.fresh_splats);
                p.fresh_splats = snap
                    .splats
                    .iter()
                    .map(|g| crate::engine::sim::presentation::Splat {
                        position: g.centre.map(f64::from),
                        heading: g.heading as f64,
                        texture: g.texture.clone(),
                        size: g.size.map(f64::from),
                        lod: g.lod as f64,
                        duration: g.duration as f64,
                        army: g.army,
                        created: g.created,
                    })
                    .collect();
                p.fresh_splats.extend(later);
            }
            if !snap.camera_follows.is_empty()
                && let Some(mut p) = lua.app_data_mut::<crate::engine::sim::presentation::Presentation>() {
                let later = std::mem::take(&mut p.camera_follows);
                p.camera_follows = snap.camera_follows.clone();
                p.camera_follows.extend(later);
            }
            if !snap.launches.is_empty()
                && let Some(mut p) = lua.app_data_mut::<crate::engine::sim::presentation::Presentation>() {
                let later = std::mem::take(&mut p.launches);
                p.launches = std::mem::take(&mut snap.launches);
                p.launches.extend(later);
            }
            if !snap.sounds.is_empty()
                && let Some(mut p) = lua.app_data_mut::<crate::engine::sim::presentation::Presentation>() {
                let later = std::mem::take(&mut p.sounds);
                p.sounds = snap
                    .sounds
                    .into_iter()
                    .map(|w| crate::engine::sim::presentation::SoundEvent { entity: None, bank: w.bank, cue: w.cue, lod_cutoff: w.lod_cutoff, position: w.position })
                    .collect();
                p.sounds.extend(later);
            }
            if !snap.sync.is_empty()
                && let Some(mut p) = lua.app_data_mut::<crate::engine::sync::PendingSync>() {
                let later = std::mem::take(&mut p.0);
                p.0 = snap.sync;
                p.0.extend(later);
            }
        }
    }
}

#[cfg(test)]
mod speed_tests {
    use super::SimControl;

    #[test]
    fn moho_speed_steps() {
        assert_eq!(SimControl::percent_of(0), 100);
        assert_eq!(SimControl::percent_of(10), 1000);
        assert_eq!(SimControl::percent_of(-10), 10);
        assert_eq!(SimControl::percent_of(3), 200);
        assert_eq!(SimControl::step_of(200), 3);
        assert_eq!(SimControl::step_of(50), -3);
        // No limit at +10 (moho's): +20 is 100x, +30 1000x, then "max".
        assert_eq!(SimControl::percent_of(20), 10_000);
        assert_eq!(SimControl::percent_of(30), 100_000);
        assert_eq!(SimControl::percent_of(SimControl::MAX_STEP), SimControl::MAX);
        assert_eq!(SimControl::percent_of(500), SimControl::MAX);
        assert_eq!(SimControl::step_of(SimControl::MAX), SimControl::MAX_STEP);
        assert_eq!(SimControl::percent_of(-40), 1);
        // +/- move exactly one step each way.
        let c = SimControl::new(100);
        for want in [1, 2, 3, 2, 1, 0, -1] {
            c.step_moho(want > SimControl::step_of(c.speed()));
            assert_eq!(SimControl::step_of(c.speed()), want);
        }
        // Whole percents tell steps apart from -15 (3%) up.
        for step in -15..=SimControl::MAX_STEP {
            assert_eq!(SimControl::step_of(SimControl::percent_of(step)), step);
        }
    }

    /// The interface's two numbers (`GetGameSpeed` / `GetSimRate`, FAF's
    /// clock "+asked / +actual"): the actual one is the measured speed, so
    /// below 0 when the sim can't keep real time, and "max" (77 inside)
    /// never reaches the interface.
    #[test]
    fn interface_steps_show_the_measured_speed_and_never_max() {
        let c = SimControl::new(100);
        assert_eq!(c.interface_steps(), (0, 0), "nothing measured yet: as asked");
        // A heavy scene at a quarter of real time.
        c.set_effective(25);
        assert_eq!(c.interface_steps(), (0, -6));
        // Max asked: its own step, and the measured rate as actual.
        c.set_speed(SimControl::MAX);
        assert_eq!(c.interface_steps(), (SimControl::MAX_STEP, -6));
        c.set_effective(2000);
        assert_eq!(c.interface_steps(), (SimControl::MAX_STEP, 13));
        // Max before anything was measured (a new session).
        c.begin_session();
        assert_eq!(c.interface_steps(), (SimControl::MAX_STEP, SimControl::MOHO_MAX_STEP));
        assert_eq!(c.measured(), None);
    }

    /// The real-time loop's measured speed: ticks over at least half a
    /// second, the pace while it keeps up, the measured speed when it falls
    /// short or runs flat out, and never "max".
    #[test]
    fn rate_meter_measures_what_the_sim_achieves() {
        use super::RateMeter;
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let mut m = RateMeter::new(t0);
        assert_eq!(m.actual(100), Some(100), "unmeasured: the pace");
        assert_eq!(m.actual(SimControl::MAX), None, "unmeasured flat out: unknown, not max");
        // 2.5 ticks a second (400 ms ticks): a quarter of normal speed.
        for i in 1..=5 {
            m.tick(t0 + Duration::from_millis(400 * i));
        }
        assert_eq!(m.achieved(), Some(25));
        assert_eq!(m.actual(100), Some(25), "short of normal speed: measured");
        assert_eq!(m.actual(SimControl::MAX), Some(25), "flat out: measured");
        assert_eq!(m.actual(20), Some(20), "keeps up with a fifth: the pace");
        // Keeping up within the timer slack shows the pace.
        let mut m = RateMeter::new(t0);
        for i in 1..=6 {
            m.tick(t0 + Duration::from_millis(103 * i));
        }
        assert_eq!(m.achieved(), Some(97));
        assert_eq!(m.actual(100), Some(100));
        // A pause doesn't count as slow.
        let mut m = RateMeter::new(t0);
        m.restart(t0 + Duration::from_secs(60));
        for i in 1..=5 {
            m.tick(t0 + Duration::from_secs(60) + Duration::from_millis(100 * i));
        }
        assert_eq!(m.achieved(), Some(100));
        let c = SimControl::new(100);
        c.set_effective(m.actual(SimControl::MAX).unwrap());
        assert_ne!(SimControl::step_of(c.effective()), SimControl::MAX_STEP);
    }

    /// Runs `ticks` ticks through a pacer on a simulated clock: tick `i`
    /// costs `cost(i)`, and every sleep ends on the timer's next `granule`
    /// plus `overshoot` (as an OS timer does). Returns the wall time taken.
    fn paced(ticks: u32, period_us: u64, cost: impl Fn(u32) -> u64, granule_us: u64, overshoot_us: u64) -> std::time::Duration {
        use super::Pacer;
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let mut t = 0u64;
        let mut p = Pacer::new(t0);
        for i in 0..ticks {
            t += cost(i);
            if let Some(d) = p.after_tick(t0 + Duration::from_micros(t), Duration::from_micros(period_us), Duration::ZERO) {
                let wake = d.duration_since(t0).as_micros() as u64;
                t = wake.div_ceil(granule_us) * granule_us + overshoot_us;
            }
        }
        Duration::from_micros(t)
    }

    /// The speed asked for is held whenever the machine can: ticks that run
    /// late, sleeps that overshoot and coarse timers are made up, within 1%.
    #[test]
    fn pacer_holds_the_asked_rate() {
        let period = 10_000; // 10x: 100 ticks a second
        let target = std::time::Duration::from_micros(period * 1000);
        let close = |d: std::time::Duration| (d.as_secs_f64() / target.as_secs_f64() - 1.0).abs() < 0.01;
        // Light ticks, a fine timer that overshoots 80 us.
        assert!(close(paced(1000, period, |_| 1_000, 1, 80)));
        // An AI game: 4 ms ticks, every 7th taking 25 ms (well within what
        // the machine can do on average), a 1.5 ms overshoot.
        let spiky = |i: u32| if i % 7 == 0 { 25_000 } else { 4_000 };
        assert!(close(paced(1000, period, spiky, 1, 1_500)), "{:?}", paced(1000, period, spiky, 1, 1_500));
        // Windows' default 15.6 ms timer: every sleep overshoots past the
        // next slot, which then starts at once.
        assert!(close(paced(1000, period, |_| 2_000, 15_625, 0)), "{:?}", paced(1000, period, |_| 2_000, 15_625, 0));
        // Normal speed, too.
        assert!(close(paced(100, 100_000, spiky, 1, 1_500)));
    }

    /// A long stall is forgiven beyond a quarter of a second: no burst of
    /// hundreds of ticks after it.
    #[test]
    fn pacer_caps_the_debt() {
        use super::Pacer;
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let period = Duration::from_millis(10);
        let mut p = Pacer::new(t0);
        // A 5 s stall on the first tick.
        let mut now = t0 + Duration::from_secs(5);
        assert_eq!(p.after_tick(now, period, Duration::ZERO), None);
        // 1 ms ticks: they run back to back until the 250 ms debt is paid
        // (about 250 / 9 ticks), then wait again.
        let mut burst = 0;
        while p.after_tick(now + Duration::from_millis(1), period, Duration::ZERO).is_none() {
            now += Duration::from_millis(1);
            burst += 1;
            assert!(burst < 40, "caught up in a burst");
        }
        assert!((25..=29).contains(&burst), "{burst}");
        // Time excused (waiting for players) isn't owed.
        let mut p = Pacer::new(t0);
        assert_eq!(p.after_tick(t0 + Duration::from_millis(50), period, Duration::from_millis(40)), None);
        assert_eq!(p.after_tick(t0 + Duration::from_millis(51), period, Duration::ZERO), Some(t0 + Duration::from_millis(60)));
    }
}

#[cfg(test)]
mod viz_tests {
    use crate::engine::api::blueprints::BlueprintKind;
    use crate::engine::sim::entity::{EntityKind, EntityWorld, VisionMode};
    use crate::engine::sim::math::{FxQuat, FxVec3};

    /// FAF's shield collider (`ShieldCollider_proj.bp`, a box mesh that
    /// falls with every dying plane) sets `SetVizTo*('Never')` for all;
    /// it must not be drawn (bright boxes on dying planes).
    #[test]
    fn hidden_from_all_is_not_drawn() {
        let mut world = EntityWorld::default();
        let shown = world.spawn(EntityKind::Projectile, BlueprintKind::Projectile, String::new(), Some(1), FxVec3::default(), FxQuat::IDENTITY);
        let hidden = world.spawn(EntityKind::Projectile, BlueprintKind::Projectile, String::new(), Some(1), FxVec3::default(), FxQuat::IDENTITY);
        let partly = world.spawn(EntityKind::Projectile, BlueprintKind::Projectile, String::new(), Some(1), FxVec3::default(), FxQuat::IDENTITY);
        let v = &mut world.get_mut(hidden).unwrap().cold.viz;
        (v.focus, v.allies, v.enemies, v.neutrals) = (VisionMode::Never, VisionMode::Never, VisionMode::Never, VisionMode::Never);
        world.get_mut(partly).unwrap().cold.viz.enemies = VisionMode::Never;
        let mut out = Vec::new();
        super::build(&world, None, 0, &mut out);
        let ids: Vec<u32> = out.iter().map(|v| v.id).collect();
        assert_eq!(ids, vec![shown, partly]);
        out.clear();
        super::build_where(&world, None, 0, &mut out, |_| true);
        assert_eq!(out.iter().map(|v| v.id).collect::<Vec<_>>(), vec![shown, partly]);
    }

    /// A killed unit still falling or sinking is drawn, but as `Dying`: the
    /// interface's unit checks (icons, picking, selection) skip it.
    #[test]
    fn killed_unit_is_drawn_as_dying() {
        use super::ViewKind;
        let mut world = EntityWorld::default();
        let alive = world.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), Some(1), FxVec3::default(), FxQuat::IDENTITY);
        let killed = world.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), Some(1), FxVec3::default(), FxQuat::IDENTITY);
        world.get_mut(killed).unwrap().cold.killed = true;
        let mut out = Vec::new();
        super::build(&world, None, 0, &mut out);
        let kinds: Vec<(u32, ViewKind)> = out.iter().map(|v| (v.id, v.kind)).collect();
        assert_eq!(kinds, vec![(alive, ViewKind::Unit), (killed, ViewKind::Dying)]);
        // Only the live one reaches the interface.
        assert_eq!(out.iter().map(|v| v.is_interface_unit()).collect::<Vec<_>>(), vec![true, false]);
    }
}

#[cfg(test)]
mod ended_trail_tests {
    use crate::engine::api::blueprints::BlueprintKind;
    use crate::engine::sim::entity::{EntityKind, EntityWorld};
    use crate::engine::sim::math::{FxQuat, FxVec3};
    use crate::engine::sim::presentation::{Effect, EffectKind, Presentation};

    fn trail_on(entity: u32) -> Effect {
        Effect {
            kind: EffectKind::Trail,
            blueprint: "/effects/emitters/riot_gun_polytrail_01_emit.bp".into(),
            army: Some(1),
            position: [0.0; 3],
            attached: Some((entity, None)),
            source: Some((entity, None)),
            scale: 1.0,
            offset: [0.0; 3],
            params: Default::default(),
            curves: Default::default(),
            curve_lengths: Default::default(),
            ramp: None,
            asset: 0,
            ramp_asset: u32::MAX,
            beam_to: None,
            created: 1,
            lifetime: None,
        }
    }

    /// A shell destroyed on the tick it hits: its trail is shown once more
    /// at the impact point (flagged `ended`), then not at all, so the
    /// renderer lays the last segment instead of stopping a tick short.
    #[test]
    fn trail_of_a_destroyed_entity_ends_at_its_final_position() {
        let lua = mlua::Lua::new();
        let mut world = EntityWorld::default();
        let shell = world.spawn(EntityKind::Projectile, BlueprintKind::Projectile, String::new(), Some(1), FxVec3::from_f64(8.0, 5.0, 0.0), FxQuat::IDENTITY);
        let mut p = Presentation::default();
        let trail = p.add_effect(trail_on(shell));
        // The impact tick: moved to the target, then destroyed there.
        world.set_position(shell, FxVec3::from_f64(16.0, 5.0, 0.0));
        assert!(world.destroy(shell));
        lua.set_app_data(world);
        lua.set_app_data(p);
        crate::engine::api::effect::expire(&lua);
        let world = lua.remove_app_data::<EntityWorld>().unwrap();
        let p = lua.remove_app_data::<Presentation>().unwrap();
        assert!(p.effects().is_empty(), "the orphaned trail is dropped");
        let (mut views, mut curves) = (Vec::new(), Vec::new());
        super::effect_views(&lua, &world, &p, &mut views, &mut curves);
        assert_eq!(views.len(), 1);
        assert_eq!((views[0].id, views[0].ended), (trail, true));
        assert_eq!(views[0].position, [16.0, 5.0, 0.0]);
        // Next tick: gone.
        lua.set_app_data(world);
        lua.set_app_data(p);
        crate::engine::api::effect::expire(&lua);
        let world = lua.remove_app_data::<EntityWorld>().unwrap();
        let p = lua.remove_app_data::<Presentation>().unwrap();
        super::effect_views(&lua, &world, &p, &mut views, &mut curves);
        assert!(views.is_empty());
    }
}

#[cfg(test)]
mod decal_tests {
    use super::*;
    use crate::engine::sim::presentation::{Decal, Presentation, Splat};

    /// `CreateDecal` / `CreateSplat`'s `lodParam` reaches the renderer as the
    /// decal's `LODCutoff` (FAF's scorches: 200).
    #[test]
    fn script_decals_carry_their_lod_cutoff() {
        let mut p = Presentation::default();
        let decal = Decal { position: [10.0, 0.0, 10.0], heading: 0.0, textures: ["Scorch_generic_002_albedo".into(), String::new()], kind: "Albedo".into(), size: [7.0, 7.0], lod: 200.0, duration: 0.0, army: None, created: 0 };
        p.add_decal(decal);
        p.add_splat(Splat { position: [0.0; 3], heading: 0.0, texture: "tread".into(), size: [1.0, 1.0], lod: 80.0, duration: 0.0, army: None, created: 0 });
        let out = ground_decals(&p);
        assert_eq!(out.iter().map(|d| d.cutoff).collect::<Vec<_>>(), [200.0, 80.0]);
    }

    /// Without a `lodParam` the cutoff is the diagonal times 15 (albedo) or
    /// 6 (normals), as moho's `ComputeCutoffLOD(-1)`.
    #[test]
    fn script_decals_without_lod_size_their_cutoff() {
        let mut p = Presentation::default();
        let decal = |kind: &str| Decal { position: [0.0; 3], heading: 0.0, textures: ["crater01".into(), String::new()], kind: kind.into(), size: [3.0, 4.0], lod: 0.0, duration: 0.0, army: None, created: 0 };
        p.add_decal(decal("Albedo"));
        p.add_decal(decal("Normals"));
        let out = ground_decals(&p);
        assert_eq!(out.iter().map(|d| d.cutoff).collect::<Vec<_>>(), [75.0, 30.0]);
    }
}

#[cfg(test)]
mod parallel_build_tests {
    use super::*;
    use crate::engine::api::blueprints::BlueprintKind;
    use crate::engine::sim::manipulator::{ManipulatorKind, Manipulators, Rotator};
    use crate::engine::sim::math::{Fx, FxQuat, FxVec3};

    /// Moho's pause badge: paused, its shield toggled off (bit clear), or
    /// another toggle's bit set; only with the toggle's cap, and never the
    /// weapon or special toggle's.
    #[test]
    fn switched_off_reads_the_toggles_as_moho() {
        let unit = |paused, toggle_caps, script_bits| super::switched_off(&crate::engine::sim::entity::UnitData { paused, toggle_caps, script_bits, ..Default::default() });
        assert!(!unit(false, 0, 0) && unit(true, 0, 0), "paused");
        assert!(unit(false, 1, 0) && !unit(false, 1, 1), "the shield: on while its bit is set");
        for bit in [2, 3, 4, 5, 6, 8] {
            assert!(unit(false, 1 << bit, 1 << bit) && !unit(false, 1 << bit, 0), "toggle {bit}: off while its bit is set");
            assert!(!unit(false, 0, 1 << bit), "toggle {bit} without its cap");
        }
        for bit in [1, 7] {
            assert!(!unit(false, 1 << bit, 1 << bit), "the weapon and special toggles");
        }
    }

    /// The entity side built in parallel (hidden bones, pose ops and views
    /// side by side, props dropped after) is the serial build, field for
    /// field: units, props posed and not, wrecks in a copied pose, bones
    /// following other entities, past every parallel threshold.
    #[test]
    fn parallel_world_views_match_the_serial_build() {
        let mut world = EntityWorld::default();
        let mut ids = Vec::new();
        for i in 0..6000u32 {
            let (kind, bk) = if i % 3 == 0 { (EntityKind::Prop, BlueprintKind::Prop) } else { (EntityKind::Unit, BlueprintKind::Unit) };
            let at = FxVec3 { x: Fx::from_num(i % 97), y: Fx::ZERO, z: Fx::from_num(i / 97) };
            ids.push(world.spawn(kind, bk, String::new(), Some(1 + i % 4), at, FxQuat::IDENTITY));
        }
        let mut manips = Manipulators::default();
        for (n, &id) in ids.iter().enumerate().filter(|(n, _)| n % 2 == 0) {
            for k in 0..(1 + n as u32 % 3) {
                let r = Rotator { bone: Some(k), axis: "y".into(), angle: Fx::from_num(k * 10 + n as u32 % 7), goal: None, speed: Fx::ZERO, accel: Fx::ZERO, target_speed: Fx::ZERO, spin: Fx::ZERO };
                manips.add(id, ManipulatorKind::Rotator(r));
            }
        }
        let mut owners = Vec::new();
        for (n, &id) in ids.iter().enumerate().filter(|(n, _)| n % 7 == 1 || n % 11 == 3) {
            let e = world.get_mut(id).unwrap();
            if n % 7 == 1 {
                e.cold.hidden_bones.insert(2);
                e.cold.copied_pose = (0..3).map(|b| (b, (FxVec3 { x: Fx::from_num(b), y: Fx::ONE, z: Fx::ZERO }, FxQuat::IDENTITY))).collect();
            } else {
                // Following the next entity's origin, or a gone one's.
                e.cold.bone_links.push((1, ids[(n + 1) % ids.len()], None));
                e.cold.bone_links.push((4, u32::MAX - 5, None));
            }
            owners.push(id);
        }
        let build = |parallel: bool| {
            let mut owners: HiddenBoneOwners = owners.iter().copied().collect();
            let (mut clip_ids, mut clips) = (Default::default(), Vec::new());
            let mut out = WorldViews { ops: Vec::new(), hidden: Vec::new(), entities: Vec::new(), poses: Vec::new() };
            if parallel {
                world_views(&world, Some(&mut owners), Some(&manips), None, (&mut clip_ids, &mut clips), None, 0, &mut out);
            } else {
                FORCE_SERIAL.store(true, std::sync::atomic::Ordering::Relaxed);
                world_views_serial(&world, Some(&mut owners), Some(&manips), None, (&mut clip_ids, &mut clips), None, 0, &mut out);
                FORCE_SERIAL.store(false, std::sync::atomic::Ordering::Relaxed);
            }
            format!("{:?}\n{:?}\n{:?}\n{:?}", out.ops, out.hidden, out.entities, out.poses)
        };
        let (a, b) = (build(true), build(false));
        assert!(a.len() > 100_000, "a real build");
        assert!(a == b, "parallel entity side differs from the serial build");
    }
}

#[cfg(test)]
mod lifebar_tests {
    /// Moho's lifebar defaults: a field not given is the blueprint
    /// constructor's (size 1, height 0.1, offset 0), one of 0 or less the
    /// lifebar's own fallback (1.5, 0.125); a given one as it is.
    #[test]
    fn lifebar_defaults_are_mohos() {
        assert_eq!(super::lifebar([None; 3]), [1.0, 0.1, 0.0], "none given (FAF's OPC1001: SizeX 5, still 1 wide)");
        assert_eq!(super::lifebar([Some(0.65), Some(0.075), Some(0.35)]), [0.65, 0.075, 0.35]);
        assert_eq!(super::lifebar([Some(0.0), Some(0.0), Some(0.0)]), [1.5, 0.125, 0.0], "zeros");
    }
}

#[cfg(test)]
mod prop_list_tests {
    use super::*;

    fn view(id: u32, kind: ViewKind, x: f32) -> EntityView {
        EntityView { id, kind, army: 0, position: [x, 0.0, 0.0], rotation: [0.0, 0.0, 0.0, 1.0], center: [0.0; 3], half: [0.5; 3], health: 1.0, max_health: 1.0, build_rate: 0.0, build: 1.0, work: 0.0, shield: -1.0, fuel: -1.0, blueprint: 0, mesh: 0, scale: [1.0; 3], pose_start: 0, pose_len: 0, sighting: Sighting::Seen, in_builder: false, attached: false, scroll: [0.0; 4], order_flags: 0 }
    }

    fn ids(v: &[EntityView]) -> Vec<u32> {
        v.iter().map(|e| e.id).collect()
    }

    /// The first snapshot's props, then changes: views changed, props gone
    /// and new ones.
    #[test]
    fn prop_changes_keep_the_copy_in_id_order() {
        let mut props = Props::new();
        let first = Snapshot { props: Some(Arc::new([2, 4, 6, 8, 10].map(|id| view(id, ViewKind::Prop, 0.0)).to_vec())), ..Default::default() };
        apply_props(&mut props, &first);
        let list = |p: &Props| p.values().copied().collect::<Vec<_>>();
        assert_eq!(ids(&list(&props)), [2, 4, 6, 8, 10]);
        let changes = Snapshot {
            prop_changes: vec![(1, Some(view(1, ViewKind::Prop, 0.0))), (4, None), (6, Some(view(6, ViewKind::Prop, 9.0))), (7, Some(view(7, ViewKind::Prop, 0.0))), (10, None), (11, None), (12, Some(view(12, ViewKind::Prop, 0.0)))],
            ..Default::default()
        };
        apply_props(&mut props, &changes);
        assert_eq!(ids(&list(&props)), [1, 2, 6, 7, 8, 12]);
        assert_eq!(props[&6].position[0], 9.0);
    }

    /// Each view with its last-tick self, blended as a frame draws it; a
    /// projectile fired since from its muzzle.
    #[test]
    fn views_pair_and_blend() {
        let previous = [view(2, ViewKind::Unit, 0.0), view(4, ViewKind::Unit, 10.0)];
        let latest = [view(1, ViewKind::Unit, 5.0), view(4, ViewKind::Unit, 20.0), view(6, ViewKind::Projectile, 8.0)];
        let pairs: Vec<(u32, Option<u32>)> = paired(&latest, &previous).map(|(e, p)| (e.id, p.map(|p| p.id))).collect();
        assert_eq!(pairs, [(1, None), (4, Some(4)), (6, None)]);
        assert_eq!(latest[1].blended(Some(&previous[1]), None, 0.25).position[0], 12.5);
        assert_eq!(latest[2].blended(None, Some([4.0, 0.0, 0.0]), 0.5).position[0], 6.0);
        assert_eq!(latest[0].blended(None, None, 0.5).position[0], 5.0);
    }
}

#[cfg(test)]
mod fx_f32_tests {
    use super::fx_f32;
    use crate::engine::sim::math::Fx;

    /// The fast conversion is `to_num::<f32>()` bit for bit: edges, ties
    /// (both ways), and a sweep of every bit width.
    #[test]
    fn matches_to_num() {
        let mut bits: Vec<i64> = vec![0, 1, -1, 2, -2, i64::MIN, i64::MAX, i64::MIN + 1, i64::MAX - 1, 1 << 32, -(1 << 32), 3 << 31];
        for shift in 0..63 {
            for d in [-3i64, -1, 0, 1, 3] {
                bits.push((1i64 << shift).wrapping_add(d));
                bits.push((-(1i64 << shift)).wrapping_add(d));
                // Exactly half an f32 step past 2^shift (ties) and either side.
                if shift > 24 {
                    let half = 1i64 << (shift - 24);
                    for k in [1i64, 2, 3] {
                        bits.push((1i64 << shift) + k * half + d);
                        bits.push(-((1i64 << shift) + k * half) + d);
                    }
                }
            }
        }
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            bits.push(x as i64);
            bits.push((x as i64) >> (x % 63));
        }
        for b in bits {
            let v = Fx::from_bits(b);
            assert_eq!(fx_f32(v).to_bits(), v.to_num::<f32>().to_bits(), "bits {b:#x}");
        }
    }
}

#[cfg(test)]
mod pose_tests {
    use super::{PoseOp, fx_f32, manipulator_poses};
    use crate::engine::sim::entity::EntityWorld;
    use crate::engine::sim::manipulator::{Aim, BuilderArm, ManipulatorKind, Manipulators, Rotator};
    use crate::engine::sim::math::Fx;
    use crate::engine::sim::pose::{Op, ops_of};

    /// Weapon aims and builder arms on the same bones, over enough owners
    /// that the ops are built in parallel chunks that cut owners in two:
    /// each manipulator shows or hides exactly as `aim_hidden` says, in
    /// owner order.
    #[test]
    fn aims_under_builder_arms_across_chunks() {
        let mut manips = Manipulators::default();
        let owners: Vec<u32> = (1..=1500).collect();
        // (Added round by round: ids aren't in owner order.)
        for k in 0..3u32 {
            for &owner in &owners {
                let kind = match k {
                    0 => ManipulatorKind::Aim(Aim {
                        weapon_index: 0,
                        label: String::new(),
                        yaw_bone: Some(1),
                        pitch_bone: Some(2),
                        muzzle_bone: None,
                        arc: Default::default(),
                        reset_pose_time: Fx::ZERO,
                        heading: Fx::from_num(owner) / 1000,
                        pitch: Fx::from_num(0.25),
                        heading_offset: Fx::ZERO,
                        under_yaw_aim: false,
                        active: owner % 5 != 0,
                        straight_on_disable: false,
                    }),
                    1 => ManipulatorKind::BuilderArm(BuilderArm { yaw_bone: Some(1), pitch_bone: Some(2), aim_bone: None, arc: Default::default(), heading: Fx::from_num(0.5), pitch: Fx::ZERO, active: owner % 2 == 0 }),
                    _ => ManipulatorKind::Rotator(Rotator { bone: Some(3), axis: "y".into(), angle: Fx::from_num(owner), goal: None, speed: Fx::ZERO, accel: Fx::ZERO, target_speed: Fx::ZERO, spin: Fx::ZERO }),
                };
                manips.add(owner, kind);
            }
        }
        let mut want = Vec::new();
        for m in manips.by_owner().filter(|m| Manipulators::poses(m) && !manips.aim_hidden(m)) {
            ops_of(&m.kind, m.owner, Fx::ONE, None, None, |op| {
                if let Op::Rotate { bone, radians, .. } = op {
                    want.push((m.owner, m.id, bone, fx_f32(radians)));
                }
            });
        }
        let mut got = Vec::new();
        manipulator_poses(&manips, None, &EntityWorld::default(), |_| 0, &mut got);
        let got: Vec<_> = got
            .iter()
            .map(|(owner, p)| match p.op {
                PoseOp::Rotate { bone, radians, .. } => (*owner, p.source, bone, radians),
                other => panic!("unexpected op {other:?}"),
            })
            .collect();
        // Some aims hidden and some shown, or the test proves nothing.
        assert!(want.len() > owners.len() * 2 && want.len() < owners.len() * 5, "{}", want.len());
        assert_eq!(got, want);
    }
}

#[cfg(test)]
mod contact_icon_tests {
    /// A mod's own icon says nothing of the unit's class: its contact takes
    /// the class from how the unit moves. A stock name keeps its own.
    #[test]
    fn a_mods_own_icon_takes_its_contact_from_the_unit() {
        use super::contact_icon as of;
        assert_eq!(of("mod/kernel", Some("RULEUMT_None")), "icon_structure");
        assert_eq!(of("mod/boat", Some("RULEUMT_Water")), "icon_ship");
        assert_eq!(of("mod/sub", Some("RULEUMT_SurfacingSub")), "icon_ship");
        assert_eq!(of("mod/drone", Some("RULEUMT_Air")), "icon_fighter");
        assert_eq!(of("mod/mote", Some("RULEUMT_Hover")), "icon_land");
        assert_eq!(of("icon_ship1_directfire", Some("RULEUMT_Hover")), "icon_ship1_directfire");
        assert_eq!(of("", Some("RULEUMT_None")), "");
    }
}
