//! Weapon sim: targeting, turret aim and the fire clock.
//!
//! Each tick (`step`, before Lua) every weapon on a live, finished unit:
//! drops a target that died, left `MaxRadius * TrackingRadius` or its target
//! layers; looks for a new one every `TargetCheckInterval`; slews its aim
//! toward the target; and, when aimed within `FiringTolerance` and the fire
//! clock (`1 / RateOfFire`) has run out, asks to fire. The results are events
//! (`OnLostTarget`, `OnGotTarget`, `OnFire`) the caller dispatches to the
//! weapon's script in (unit, weapon) order; FAF's Lua state machine does the
//! rest (`CreateProjectile` etc).
//!
//! Weapons are stored in a `Vec` sorted by (unit id, weapon index). The
//! per-weapon work reads only the entity world and its own state, so it runs
//! in parallel (above [`PARALLEL_MIN`]); events are collected in order.

use crate::engine::sim::army::{Alliance, Armies};
use crate::engine::sim::category::CategorySet;
use crate::engine::sim::terrain::{FireArc, Terrain};
use crate::engine::sim::vision::IntelGrids;
use crate::engine::sim::entity::{EntityId, EntityKind, EntityWorld};
use crate::engine::sim::layer::LayerMask;
use crate::engine::sim::math::{atan2, sqrt, Fx, FxQuat, FxVec3};

/// "Is this heading inside the arc" without `atan2`: the arc as its centre
/// direction and the cosine of its half-width (all headings when the arc is
/// a full turn or more).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HeadingTest {
    All,
    Within { sin_centre: Fx, cos_centre: Fx, cos_half: Fx },
}

impl HeadingTest {
    pub fn new(min_heading: Fx, max_heading: Fx) -> Self {
        let half = (max_heading - min_heading) / 2;
        if half >= Fx::PI {
            return HeadingTest::All;
        }
        let (sin_centre, cos_centre) = crate::engine::sim::math::sin_cos((min_heading + max_heading) / 2);
        let (_, cos_half) = crate::engine::sim::math::sin_cos(half.max(Fx::ZERO));
        HeadingTest::Within { sin_centre, cos_centre, cos_half }
    }

    /// Whether the heading of (x, z) (`atan2(x, z)`, the sim's convention)
    /// lies in the arc: cos(angle to centre) >= cos(half-width), compared
    /// squared in integers (exact; no sqrt, no overflow).
    pub fn contains(self, x: Fx, z: Fx) -> bool {
        let HeadingTest::Within { sin_centre, cos_centre, cos_half } = self else { return true };
        let d = x.saturating_mul(sin_centre).saturating_add(z.saturating_mul(cos_centre));
        let sq = |v: Fx| (v.to_bits() as i128 * v.to_bits() as i128) >> 32;
        let dd = sq(d);
        let kk_l2 = (sq(cos_half) * (sq(x) + sq(z))) >> 32;
        if cos_half >= Fx::ZERO {
            d >= Fx::ZERO && dd >= kk_l2
        } else {
            d >= Fx::ZERO || dd <= kk_l2
        }
    }
}

/// What the weapon's fire-control aim does this tick (moho's aim update,
/// MohoEngine.dll 0x1021a820).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AimActivity {
    /// Turns toward the solution and sets the weapon's on-target state.
    #[default]
    Active,
    /// Disabled (the manipulator's `Disable`, or the aim's `SetEnabled`
    /// without `AimsStraightOnDisable`): its angles and the weapon's
    /// on-target state stay as they were; its bones show their rest pose.
    Frozen,
    /// Disabled by the aim's `SetEnabled` with `AimsStraightOnDisable`:
    /// turns back to straight ahead after its reset time, not on target.
    Straightening,
}

/// Firing arc of the weapon's fire-control aim controller, radians
/// (relative to the unit's facing); slews in radians per second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AimArc {
    pub min_heading: Fx,
    pub max_heading: Fx,
    pub heading_slew: Fx,
    pub min_pitch: Fx,
    pub max_pitch: Fx,
    pub pitch_slew: Fx,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WeaponTarget {
    Entity(EntityId),
    /// Ground point: an attack-ground order's (kept while the order lasts),
    /// or a script's `SetTargetGround` (dropped at the next target scan).
    Ground(FxVec3),
}

/// How the weapon solves for pitch: straight at the target, or the low/high
/// ballistic arc for projectiles under gravity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Trajectory {
    #[default]
    Direct,
    LowArc,
    HighArc,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct WeaponState {
    pub unit: EntityId,
    /// 1-based, blueprint order.
    pub index: u32,
    /// Disabled weapons don't acquire targets or fire (`SetEnabled`).
    pub enabled: bool,
    /// Layers this weapon may fire at (`SetFireTargetLayerCaps`).
    pub fire_target_layers: LayerMask,
    /// Target categories in priority order (`SetTargetingPriorities`).
    pub priorities: Vec<CategorySet>,
    /// The most recent target (kept after it's lost, for a salvo's later
    /// shots).
    pub last_target: Option<WeaponTarget>,
    /// `TargetType = RULEWTT_Projectile`: shoots projectiles (anti-missile,
    /// anti-torpedo), never units.
    pub targets_projectiles: bool,
    /// `TargetRestrictOnlyAllow` / `TargetRestrictDisallow` as category
    /// sets (comma = union, space = intersection).
    pub only_allow: Option<CategorySet>,
    pub disallow: Option<CategorySet>,
    /// Engagement range (`ChangeMaxRadius` / `ChangeMinRadius`).
    pub max_radius: Fx,
    pub min_radius: Fx,
    /// Keeps a target out to `max_radius * tracking_radius` (a radius below
    /// 1, e.g. a blueprint 0, never shrinks the weapon's own reach).
    pub tracking_radius: Fx,
    /// Label of the aim controller whose on-target state triggers `OnFire`
    /// (`SetFireControl`); `None` = the first one created for the weapon.
    pub fire_control: Option<String>,
    /// Label of the first aim controller created for the weapon.
    pub first_aim: Option<String>,
    /// Fire-control arc; `None` = no turret (aims instantly).
    pub arc: Option<AimArc>,
    /// `SlavedToBody`: the unit turns to face the target (a mobile unit
    /// engages targets outside the turret's arc and swings round to them;
    /// see `movement::Env::face`). It doesn't hold the weapon's fire.
    pub slaved_to_body: bool,
    /// `SlavedToBodyArcRange` (radians; moho's default 1 degree): within
    /// this of the target the body counts as facing it.
    pub slaved_arc: Fx,
    /// [`HeadingTest`] for `arc`'s headings, keyed by them (recomputed if
    /// the arc changes).
    heading_test: Option<((Fx, Fx), HeadingTest)>,
    /// [`HeadingTest`] for the blueprint heading arc as the body faces now,
    /// keyed by the body's heading (recomputed as it turns).
    heading_arc_test: Option<(Fx, HeadingTest)>,
    /// Bone the aim is measured from (`TurretBoneYaw`, else unit origin).
    pub aim_bone: Option<u32>,
    /// The fire-control aim's muzzle bone (`TurretBoneMuzzle`).
    pub muzzle_bone: Option<u32>,
    /// Radians up: the pitch bone's rest pitch in the aim bone's rest frame
    /// (the Salvation's barrel is modelled raised 65 degrees). Moho measures
    /// the pitch goal in the pitch bone's own frame (`CAimManipulator`'s goal
    /// step, MohoEngine.dll 0x1021a420: the firing direction into the bone's
    /// composite transform, its elevation there, clamped about `TurretPitch`)
    /// and turns the bone from that pose (`CAniPoseBone::Rotate`, 0x1021acb0),
    /// so `aim_pitch` and the arc's pitch limits are taken from it, not from
    /// level (real-game probe `probe_aim`).
    pub rest_pitch: Fx,
    /// The pitch bone's orientation in the aim frame, as its unit's clips
    /// leave it ([`Weapons::pose_muzzles`], each tick the weapon has a
    /// target; the Tempest's surfacing clip lowers its upright barrel level),
    /// else as modelled (`model_pitch_rest`). `rest_pitch` is its elevation.
    pub pitch_rest: FxQuat,
    pub model_pitch_rest: FxQuat,
    /// The aim bone's orientation in mesh space as the manipulators before
    /// the weapon's aim leave it ([`crate::engine::sim::pose::AimBase`]: a
    /// walker's swaying torso, a mount another weapon turned); `None`: its
    /// rest orientation. The aim is measured in this frame.
    pub aim_frame: Option<FxQuat>,
    /// The fire-control aim's pitch bone (`TurretBonePitch`).
    pub pitch_bone: Option<u32>,
    /// The muzzle's posed world position this tick, every manipulator
    /// applied (set before the step for weapons with a target:
    /// [`Weapons::pose_muzzles`]): above or below the water.
    pub muzzle_posed: Option<FxVec3>,
    /// Where the firing solution starts this tick: the muzzle before the
    /// weapon's aim turns it ([`crate::engine::sim::pose::AimBase::muzzle`]).
    pub aim_muzzle: Option<FxVec3>,
    /// `AboveWaterFireOnly` / `BelowWaterFireOnly`: fires only with its
    /// muzzle above / below the water's surface (a Fatboy wading in deep
    /// water holds fire; the Cybran ACU's torpedo only fires submerged).
    pub above_water_fire_only: bool,
    pub below_water_fire_only: bool,
    /// `AboveWaterTargetsOnly` / `BelowWaterTargetsOnly`: a unit on the
    /// seabed is a target only with a target point (`AI.TargetBones`) above
    /// / below the water (MohoEngine.dll 0x102b146f, `Unit::PickTargetPoint
    /// AboveWater` 0x1028a620): torpedoes ignore a wading Fatboy's hull, AA
    /// and guns a submerged amphibious tank.
    pub above_water_targets_only: bool,
    pub below_water_targets_only: bool,
    /// The target point picked for the current entity target: (target, its
    /// `AI.TargetBones` index; `None` aims at the centre). Picked again when
    /// the target changes ([`pick_target_point`]).
    pub target_point: Option<(EntityId, Option<u32>)>,
    /// `HeadingArcCenter` / `HeadingArcRange` (radians), when the range is
    /// under 180 degrees: targets more than the range off the centre,
    /// measured from the unit body's heading, are out of reach (moho's range
    /// check, MohoEngine.dll 0x102b1aae). Separate from the turret's yaw
    /// limits ([`WeaponState::arc`]).
    pub heading_arc: Option<(Fx, Fx)>,
    /// Current aim relative to the aim bone's rest frame (the unit's facing
    /// for turrets modelled straight ahead), radians; the pitch from the
    /// pitch bone's rest pitch (`rest_pitch`), as its bone turns.
    pub aim_heading: Fx,
    pub aim_pitch: Fx,
    /// Within `firing_tolerance` of the solution this tick.
    pub on_target: bool,
    /// This tick's firing solution, (heading, pitch) in the same frame as
    /// `aim_heading` / `aim_pitch`: where the aim is turning to, before the
    /// turret's limits and turning rates. `None` without one (no target, out
    /// of ballistic range). Moho's aim manipulator stores it on the weapon
    /// each tick (MohoEngine.dll 0x1021aa1e, `UnitWeapon` +0x178).
    pub firing_solution: Option<(Fx, Fx)>,
    /// `UseFiringSolutionInsteadOfAimBone`: shots leave along the firing
    /// solution, not the turret's current aim (moho's projectile launch,
    /// 0x102b242c), so a shot inside the firing tolerance still goes
    /// straight at the target.
    pub use_firing_solution: bool,
    /// `ReTargetOnMiss`: shots at a unit report back whether they hit it
    /// ([`Weapons::shot_result`]); missing a still target re-picks the
    /// point aimed at, and enough misses in a row give it up for a while.
    /// Boxed: few weapons have it, and the state is read every tick.
    pub retarget: Option<Box<MissTracking>>,
    /// Bomb weapons (`NeedToComputeBombDrop`): release when the bomb's
    /// predicted landing point (the unit's velocity over the fall time under
    /// projectile gravity) is within this distance of the target
    /// (`BombDropThreshold`).
    pub bomb_drop: Option<Fx>,
    /// `AutoInitiateAttackCommand`: a target it finds while its unit has no
    /// orders becomes an attack order (idle aircraft go after what's near).
    pub auto_initiate: bool,
    /// `Turreted`: target searches score candidates by their angle off the
    /// barrel, not their distance (so do `SlavedToBody` weapons; the target
    /// task, MohoEngine.dll 0x101c5e40).
    pub turreted: bool,
    /// The unit's `AI.NeedUnpack` (unit blueprint +0x480): searches take
    /// only targets in range, none it would have to turn or close to
    /// (MohoEngine.dll 0x101c5072).
    pub need_unpack: bool,
    /// How far above or below the unit a target may be (`ChangeMaxHeightDiff`;
    /// `None`: any height). Moho starts every weapon at +infinity (the weapon
    /// constructor, MohoEngine.dll 0x102b000b, `_FInf`), so the blueprint's
    /// `MaxHeightDiff` applies only after a script sets a negative value.
    pub max_height_diff: Option<Fx>,
    /// The blueprint's `MaxHeightDiff` (`None`: not set).
    pub blueprint_max_height_diff: Option<Fx>,
    /// Radians.
    pub firing_tolerance: Fx,
    /// Shots per second (`ChangeRateOfFire`).
    pub rate_of_fire: Fx,
    /// The blueprint's `RateOfFire` (a negative `ChangeRateOfFire` goes back
    /// to it: MohoEngine.dll 0x102afde2).
    pub blueprint_rate_of_fire: Fx,
    /// Damage per shot set by `ChangeDamage` (FAF's `Damage` buffs); `None`:
    /// the blueprint's. FAF's own damage tables (`Weapon:GetDamageTable`)
    /// add their `DamageMod` instead, so only engine-made damage reads it.
    pub damage: Option<Fx>,
    /// Ticks until the weapon may fire again.
    pub fire_clock: u32,
    /// Ticks between target searches; ticks left until the next one.
    pub target_check_ticks: u32,
    pub check_countdown: u32,
    /// `AlwaysRecheckTarget`: search on every target check even while it
    /// has a target, and switch to what the search picks (moho's target
    /// task, MohoEngine.dll 0x101c62dc; otherwise a target that's still
    /// valid is kept without a search).
    pub always_recheck: bool,
    /// `SetResetPoseTime` on its aim controller, in ticks (FAF: 9999999 s on
    /// structures, so they hold their aim); `None`: unset, the turret goes
    /// back to rest `target_check_ticks` after its last target (moho's aim
    /// manipulator: +0xe4, else the weapon blueprint's `TargetCheckInterval`
    /// x 10, at least 1; MohoEngine.dll 0x1021a98b).
    pub reset_pose_ticks: Option<u32>,
    /// Ticks since the weapon last had something to aim at.
    pub idle_ticks: u32,
    pub target: Option<WeaponTarget>,
    pub trajectory: Trajectory,
    /// The blueprint's `BallisticArc` as written (unset: `RULEUBA_None`),
    /// for the terrain blockage test.
    pub fire_arc: FireArc,
    /// Twice the unit's `SizeZ`: how far above the unit the blockage test's
    /// line starts.
    pub blockage_rise: Fx,
    /// World units per second.
    pub muzzle_velocity: Fx,
    /// The blueprint gives `MuzzleVelocity` (even 0): shots leave at it;
    /// otherwise at the projectile's own `InitialSpeed`.
    pub muzzle_velocity_given: bool,
    /// `MuzzleVelocityReduceDistance`: at a target closer than this, shots
    /// leave at `sqrt(distance / this)` of the muzzle velocity (artillery
    /// keeps an arc up close). 0 = never.
    pub muzzle_velocity_reduce_distance: Fx,
    /// `MuzzleVelocityRandom`: gaussian spread of the launch speed.
    pub muzzle_velocity_random: Fx,
    /// `LeadTarget` (default on): aim where a moving unit will be when the
    /// shot gets there.
    pub lead_target: bool,
    /// Homing projectiles (`TrackTarget`) are led at their `MaxSpeed`;
    /// `None` = at the muzzle velocity.
    pub lead_speed: Option<Fx>,
    /// `Turreted = false`: nothing aims the muzzle. Homing missiles from
    /// such a weapon leave along their launch tube (a cruiser's are
    /// vertical), and their flight script steers them.
    pub fixed_muzzle: bool,
    pub projectile_id: String,
    /// Seconds; `None` = the projectile blueprint's own lifetime.
    pub projectile_lifetime: Option<Fx>,
    pub collide_friendly: bool,
    /// Degrees: each shot leaves turned by a gaussian times this in heading
    /// and in pitch (`SetFiringRandomness`).
    pub firing_randomness: Fx,
    /// The current target came from the unit's attack order (dropped when
    /// the order stops forcing it).
    pub target_from_order: bool,
    /// The attacker was stopped (`api::orders::attacker_stop`) while this
    /// weapon had a target: its script hears `OnLostTarget` on the next
    /// step, unless it takes a new target in it.
    pub stopped: bool,
    /// The script set a ground point (`SetTargetGround`) since the last
    /// update: it survives that update's target scan.
    #[serde(default)]
    pub ground_set: bool,
    /// The unit's attack-order target once the attacker has come in range
    /// of it (moho's desired target): setting it resets the weapon's target
    /// ([`advance_target`]).
    pub order_seen: Option<WeaponTarget>,
    /// `NeedPrep`: an attack order runs the weapon's `OnGotTarget` once the
    /// attacker is in range ([`advance_target`]).
    #[serde(default)]
    pub need_prep: bool,
    /// `ManualFire`: never picks its own targets.
    pub manual_fire: bool,
    /// `OverChargeWeapon`: an overcharge order fires it (the first such
    /// weapon of the unit; `api::overcharge`).
    pub overcharge: bool,
    /// `PrefersPrimaryWeaponTarget`: takes the unit's primary weapon's target
    /// when it's in this weapon's range, instead of searching.
    pub prefers_primary_target: bool,
    /// `StopOnPrimaryWeaponBusy`: idle while the primary weapon has a target.
    pub stop_on_primary_busy: bool,
    /// For a weapon with either flag: the primary weapon's entity target
    /// this tick. The primary is the unit's first weapon (moho's
    /// `CAiAttackerImpl::GetPrimaryWeapon`, MohoEngine.dll 0x101c4260, takes
    /// the one created first).
    pub primary_target: Option<EntityId>,
    /// `AimsStraightOnDisable`: an aim disabled by its own `SetEnabled`
    /// turns back to straight ahead; otherwise it stays where it was
    /// (moho's aim manipulator, MohoEngine.dll 0x1021a86d, 0x1021a949).
    pub aims_straight_on_disable: bool,
    /// The fire-control aim's state (`api::manipulator::sync_aim_activity`).
    pub aim_activity: AimActivity,
    /// `YawOnlyOnTarget`: on target once the yaw faces it, whatever the
    /// pitch (moho's aim manipulator skips the pitch tolerance check,
    /// MohoEngine.dll 0x1021a6a8).
    pub yaw_only_on_target: bool,
    /// `IgnoreIfDisabled` (FA only): while disabled, the weapon can't attack
    /// anything, so it doesn't set its unit's attack range (FA's
    /// SupremeCommander.exe 0x6dc028, 0x6dc1b2).
    pub ignore_if_disabled: bool,
    /// A beam fixed to the hull (`Turreted = false`, e.g. the CZAR's Quantum
    /// Beam Generator): its first muzzle bone, along which it fires, at
    /// any target in range (the firing tolerance doesn't gate it).
    pub fixed_beam_muzzle: Option<u32>,
    /// `MaximumBeamLength`: how far a collision beam reaches from its muzzle
    /// (`None` = `max_radius`). The Novax satellite's beam (200) has to span
    /// its 75 elevation down to targets 32 away on the ground.
    pub max_beam_length: Option<Fx>,
    /// `CannotAttackGround` (anti-air, the CZAR's AA): an attack-ground
    /// order's point isn't its target (it keeps choosing its own).
    pub cannot_attack_ground: bool,
    /// `CountedProjectile`: a missile silo weapon, fires only with ammo.
    pub silo: Option<SiloKind>,
    /// `MaxProjectileStorage`: missiles a silo holds.
    pub max_storage: u32,
    /// A silo weapon already fired at its current target: moho sends
    /// counted weapons one `OnFire` per target (FAF's script then fires the
    /// missile itself), not one per reload. Not a missile defence: it fires
    /// again at the missile it holds once reloaded (FAF probe `probe_smd2`:
    /// an SMD whose interceptor was destroyed launched another 21 ticks
    /// after the first, at the same nuke).
    pub fired_at_target: bool,
    /// The turret is turning: moho's aim manipulator +0xc4, set and
    /// cleared by its update (0x1021a190) from whether the yaw bone turned
    /// more than 0.001 rad this tick, with `OnStartTracking(label)` /
    /// `OnStopTracking(label)` on each change. So tracking starts on the
    /// first tick the turret turns and stops on the first it doesn't,
    /// target or not; the swing back to rest is another pair, and a target
    /// dead ahead gives none (FAF probe probe_q_track).
    pub tracking: bool,
}

/// [`WeaponState::allows`] on the two fields (the targeting step's closure
/// borrows just these while it updates the rest of the weapon).
fn restrictions_allow(only_allow: &Option<CategorySet>, disallow: &Option<CategorySet>, cat: Option<u32>) -> bool {
    only_allow.as_ref().is_none_or(|s| cat.is_some_and(|c| s.contains(c))) && !disallow.as_ref().is_some_and(|s| cat.is_some_and(|c| s.contains(c)))
}

impl WeaponState {
    /// Whether `TargetRestrictOnlyAllow` / `TargetRestrictDisallow` let it
    /// target a unit of these categories (an anti-air weapon's `AIR`; FAF's
    /// layer caps often let it fire at land too).
    pub fn allows(&self, cat: Option<u32>) -> bool {
        restrictions_allow(&self.only_allow, &self.disallow, cat)
    }

    /// Whether it can attack `target` at all (moho's check, MohoEngine.dll
    /// 0x102b15c0): for a unit, its layer in the weapon's fire layers and
    /// its categories through `TargetRestrictOnlyAllow` /
    /// `TargetRestrictDisallow` (0x102b1440); for a ground point, `Land`
    /// above water or `Water` below. A disabled `IgnoreIfDisabled` weapon
    /// can't (FA exe 0x6dc028); other disabled weapons can.
    pub fn can_attack(&self, target: RangeTarget) -> bool {
        (self.enabled || !self.ignore_if_disabled)
            && match target {
                RangeTarget::Unit { layer, category } => self.fire_target_layers.intersects(layer) && self.allows(category),
                RangeTarget::Ground { layer } => self.fire_target_layers.intersects(layer),
            }
    }

    /// The blueprint heading arc (`HeadingArcCenter` / `HeadingArcRange`)
    /// as a test of bearings, for a body facing `body_heading`.
    fn heading_arc_at(&self, body_heading: Fx) -> HeadingTest {
        match self.heading_arc {
            None => HeadingTest::All,
            Some((centre, range)) => HeadingTest::new(body_heading + centre - range, body_heading + centre + range),
        }
    }

    /// Where the heading arc's bearing is taken from: the weapon bone
    /// (moho's +0xa8: the last aim's muzzle, else its pitch, else its yaw
    /// bone; ours the fire control's), as posed when the weapon has a
    /// target (MohoEngine.dll 0x102b1ac3, 0x102b1adc). Without an arc it
    /// doesn't matter: the unit's position.
    fn arc_origin(&self, unit: &crate::engine::sim::entity::Entity) -> FxVec3 {
        match self.heading_arc {
            Some(_) => self.muzzle_posed.unwrap_or_else(|| unit.bone_world_position(self.muzzle_bone.or(self.pitch_bone).or(self.aim_bone))),
            None => unit.position(),
        }
    }

    /// Moho's range test of point `p` for this weapon on `unit`
    /// (`UnitWeapon` 0x102b1be0 -> 0x102b19a0, the one the fire task runs):
    /// `MaxRadius` and `MinRadius` in XZ from the unit's position, the
    /// height limit, the heading arc off the body's heading.
    pub fn range_code(&self, unit: &crate::engine::sim::entity::Entity, p: FxVec3) -> Reach {
        let at = unit.position();
        let height = self.max_height_diff.map(|limit| (at.y, limit));
        let (max2, min2) = (self.max_radius.saturating_mul(self.max_radius), self.min_radius.saturating_mul(self.min_radius));
        range_test(max2, min2, height, self.heading_arc_at(unit.orientation.heading()), self.arc_origin(unit), p, dist2_xz(p, at))
    }

    pub fn new(unit: EntityId, index: u32) -> Self {
        Self {
            unit,
            index,
            manual_fire: false,
            overcharge: false,
            cannot_attack_ground: false,
            fixed_beam_muzzle: None,
            max_beam_length: None,
            silo: None,
            max_storage: 0,
            fired_at_target: false,
            tracking: false,
            enabled: true,
            fire_target_layers: LayerMask::empty(),
            priorities: Vec::new(),
            max_radius: Fx::ZERO,
            min_radius: Fx::ZERO,
            tracking_radius: Fx::ONE,
            fire_control: None,
            first_aim: None,
            arc: None,
            slaved_to_body: false,
            slaved_arc: Fx::PI / 180,
            heading_test: None,
            heading_arc_test: None,
            targets_projectiles: false,
            last_target: None,
            only_allow: None,
            disallow: None,
            aim_bone: None,
            muzzle_bone: None,
            rest_pitch: Fx::ZERO,
            pitch_rest: FxQuat::IDENTITY,
            model_pitch_rest: FxQuat::IDENTITY,
            aim_frame: None,
            pitch_bone: None,
            aim_muzzle: None,
            fixed_muzzle: false,
            muzzle_posed: None,
            above_water_fire_only: false,
            below_water_fire_only: false,
            above_water_targets_only: false,
            below_water_targets_only: false,
            target_point: None,
            heading_arc: None,
            aim_heading: Fx::ZERO,
            aim_pitch: Fx::ZERO,
            on_target: false,
            firing_solution: None,
            use_firing_solution: false,
            retarget: None,
            bomb_drop: None,
            auto_initiate: false,
            turreted: false,
            need_unpack: false,
            max_height_diff: None,
            blueprint_max_height_diff: None,
            firing_tolerance: Fx::ZERO,
            rate_of_fire: Fx::ONE,
            blueprint_rate_of_fire: Fx::ONE,
            fire_clock: 0,
            target_check_ticks: 1,
            check_countdown: 0,
            always_recheck: false,
            prefers_primary_target: false,
            stop_on_primary_busy: false,
            primary_target: None,
            aims_straight_on_disable: false,
            aim_activity: AimActivity::Active,
            yaw_only_on_target: false,
            ignore_if_disabled: false,
            reset_pose_ticks: None,
            idle_ticks: 0,
            target: None,
            trajectory: Trajectory::Direct,
            fire_arc: FireArc::None,
            blockage_rise: Fx::ZERO,
            muzzle_velocity: Fx::ZERO,
            muzzle_velocity_given: false,
            muzzle_velocity_reduce_distance: Fx::ZERO,
            muzzle_velocity_random: Fx::ZERO,
            lead_target: true,
            lead_speed: None,
            projectile_id: String::new(),
            projectile_lifetime: None,
            collide_friendly: false,
            firing_randomness: Fx::ZERO,
            target_from_order: false,
            stopped: false,
            ground_set: false,
            order_seen: None,
            need_prep: false,
            damage: None,
        }
    }

    /// Takes back a shot the pass decided on: ready to fire again, the
    /// reload not started (a script disabled the weapon before moho's fire
    /// task would have run, below).
    pub fn cancel_shot(&mut self) {
        self.fire_clock = 0;
        self.fired_at_target = false;
    }

    /// Ticks between shots at the current rate of fire (at least 1):
    /// 10 / rate, halves to even (moho's fire task, MohoEngine.dll
    /// 0x102afdf1..0x102afe07: `fistp` in the FPU's default rounding, so a
    /// RateOfFire of 4 reloads in 2 ticks). Moho divides in f32, ours in
    /// fixed point: a rate whose f32 quotient is a tie only there (0.8: f32
    /// 12.5, moho 12) can round the other way.
    pub fn reload_ticks(&self) -> u32 {
        if self.rate_of_fire <= Fx::ZERO {
            return u32::MAX;
        }
        (Fx::from_num(10) / self.rate_of_fire).round_ties_even().saturating_to_num::<u32>().max(1)
    }

    /// Launch speed at a target `distance` away: the muzzle velocity, scaled
    /// by `sqrt(distance / MuzzleVelocityReduceDistance)` inside that
    /// distance (moho's `RUnitBlueprintWeapon::GetMuzzleVelocity`, without
    /// the random part).
    pub fn muzzle_velocity_at(&self, distance: Fx) -> Fx {
        let reduce = self.muzzle_velocity_reduce_distance;
        if reduce > distance && reduce > Fx::ZERO {
            self.muzzle_velocity.saturating_mul(sqrt(distance.max(Fx::ZERO) / reduce))
        } else {
            self.muzzle_velocity
        }
    }

    /// Is aim controller `label` this weapon's fire control?
    pub fn is_fire_control(&self, label: &str) -> bool {
        self.fire_control.as_deref().or(self.first_aim.as_deref()) == Some(label)
    }

    /// World direction the weapon is aimed in (for launching projectiles),
    /// given its aim frame (`Entity::bone_world_rotation` of the aim bone).
    /// With `UseFiringSolutionInsteadOfAimBone`, along the firing solution
    /// when there is one.
    pub fn aim_direction(&self, frame: FxQuat) -> FxVec3 {
        match self.firing_solution {
            Some(solution) if self.use_firing_solution => self.direction(frame, solution),
            _ => self.barrel_direction(frame),
        }
    }

    /// Along the barrel as the turret is turned now (within its limits and
    /// turning rates), ignoring `UseFiringSolutionInsteadOfAimBone`: moho
    /// swaps in the solution only when it launches a projectile, so a beam
    /// stays on its muzzle (the Cybran ACU's laser turns only 30 degrees).
    pub fn barrel_direction(&self, frame: FxQuat) -> FxVec3 {
        let forward = FxVec3 { x: Fx::ZERO, y: Fx::ZERO, z: Fx::ONE };
        if self.pitch_rest != FxQuat::IDENTITY {
            // Turned, then pitched from its tilt.
            let yaw = FxQuat::from_hpr(self.aim_heading, Fx::ZERO, Fx::ZERO);
            let pitch = FxQuat::from_hpr(Fx::ZERO, -self.aim_pitch, Fx::ZERO);
            return frame.mul(yaw).mul(self.pitch_rest).mul(pitch).rotate(forward);
        }
        self.direction(frame, (self.aim_heading, self.aim_pitch))
    }

    fn direction(&self, frame: FxQuat, (heading, pitch): (Fx, Fx)) -> FxVec3 {
        let forward = FxVec3 { x: Fx::ZERO, y: Fx::ZERO, z: Fx::ONE };
        let local = FxQuat::from_hpr(heading, -(pitch + self.rest_pitch), Fx::ZERO);
        frame.mul(local).rotate(forward)
    }

    /// The aim frame in the world: the aim bone's orientation as the unit's
    /// clips leave it ([`WeaponState::aim_frame`]), else at rest.
    pub fn frame(&self, unit: &crate::engine::sim::entity::Entity) -> FxQuat {
        match self.aim_frame {
            Some(r) => unit.orientation.mul(r),
            None => unit.bone_world_rotation(self.aim_bone),
        }
    }

    /// Moho's pitch goal (MohoEngine.dll 0x1021a420): the firing direction
    /// (`heading`, `pitch` up, in the aim frame) taken into the pitch bone's
    /// frame as the turret is turned now (`turned`, from its tilt), its
    /// elevation there, folded about the arc's centre pitch `centre`. While
    /// the turret turns, a tilted barrel's goal moves: the Salvation's barrel
    /// (65 degrees up) first rises at a target off to its side. An untilted
    /// barrel's goal is `pitch` whatever the turn.
    fn pitch_goal(&self, heading: Fx, pitch: Fx, turned: Fx, centre: Fx) -> Fx {
        if self.pitch_rest == FxQuat::IDENTITY {
            return pitch;
        }
        let direction = FxQuat::from_hpr(heading, -pitch, Fx::ZERO).rotate(FxVec3 { x: Fx::ZERO, y: Fx::ZERO, z: Fx::ONE });
        let barrel = FxQuat::from_hpr(turned, Fx::ZERO, Fx::ZERO).mul(self.pitch_rest);
        let local = barrel.conjugate().rotate(direction);
        let (sc, cc) = crate::engine::sim::math::sin_cos(centre);
        let (y, z) = (local.y * cc - local.z * sc, local.y * sc + local.z * cc);
        atan2(y, sqrt(local.x.saturating_mul(local.x).saturating_add(z.saturating_mul(z)))) + centre
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum WeaponEventKind {
    /// An attack order's target moved while the weapon held it (FAF stops
    /// the salvo: "the target reticle is moved").
    HaltFire,
    LostTarget,
    GotTarget,
    /// The turret began to turn / came to rest (`WeaponState::tracking`).
    StartTracking,
    StopTracking,
    /// A `NeedPrep` weapon's unit took an attack order: `OnGotTarget`,
    /// with no target set and nothing tracked yet.
    Prep,
    Fire,
}

/// The most events one weapon raises in a tick: a target lost, another
/// got, the turret starting or stopping, a shot.
const MAX_EVENTS: usize = 4;

/// A turret that turned its yaw more than this in a tick (radians) is
/// tracking (moho's aim update, MohoEngine.dll 0x1071cd40).
const TRACKING_EPSILON: Fx = Fx::from_bits(4_294_967); // 0.001

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WeaponEvent {
    pub unit: EntityId,
    pub index: u32,
    pub kind: WeaponEventKind,
}

/// Below this many weapons the pass runs serially: ~75 ns per weapon, and
/// rayon's wake-up (~90 µs) only pays off past ~1400 (docs/archive/benchmark-results.md).
pub const PARALLEL_MIN: usize = 1536;

/// Gravity weapons solve against (moho's default ballistic acceleration).
fn gravity() -> Fx {
    Fx::from_num(4.9)
}

/// A projectile as projectile-targeting weapons see it (gathered once per
/// tick, in id order).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ProjectileView {
    pub id: EntityId,
    pub position: FxVec3,
    /// Per second.
    pub velocity: FxVec3,
    pub army: Option<u32>,
    pub category: Option<u32>,
    /// The blueprint's `DesiredShooterCap`.
    pub shooter_cap: u32,
    /// Units holding it as a weapon target ([`claims`]).
    pub shooters: u32,
}

/// A missile silo weapon (`CountedProjectile`): fires only with ammo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SiloKind {
    Nuke,
    Tactical,
}

/// A target a unit's current order points its weapons at: attack orders
/// (`silo: None`) drive its ordinary weapons; nuke / tactical launch
/// orders drive only its counted weapon of that kind; an overcharge order
/// only the weapon `overcharge` names, which then fires once it's on target
/// (moho's attack task calls the weapon's fire itself, MohoEngine.dll
/// 0x101dfffc -> 0x102b2030: no wait for its reload or fire state).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct OrderedTarget {
    pub target: WeaponTarget,
    pub silo: Option<SiloKind>,
    pub overcharge: Option<u32>,
    /// The attacker is in range of the target
    /// ([`Weapons::in_attack_range`]): moho's attack task sets it as the
    /// desired target only then ([`advance_target`]).
    #[serde(default)]
    pub in_range: bool,
}

/// A `ReTargetOnMiss` weapon's misses ([`WeaponState::retarget`]).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MissTracking {
    /// Misses in a row (moho's `UnitWeapon` +0x170): back to 0 on a hit
    /// and on every target change.
    pub misses: u32,
    /// Units given up after missing them (moho's +0x164 list): (unit,
    /// acquisitions left). The weapon's own target search passes over them;
    /// each new target taken counts one off, and one that moves or dies
    /// leaves the list (0x102b3640).
    pub ignored: Vec<(EntityId, i32)>,
    /// Gave its target up after missing it: moho swaps in an empty unit
    /// target (0x101c68ad), so its script hears of neither losing it nor
    /// of the next target taken.
    pub dropped_on_miss: bool,
}

/// How a followed shot ([`WeaponState::retarget`]) ended, as
/// moho's projectile impact tells its weapon (MohoEngine.dll 0x1027f30f;
/// `IsHit` 0x10214680).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShotResult {
    /// It hit its target (or something the target carries).
    Hit,
    /// It hit a projectile or a shield: neither.
    Neutral,
    /// Anything else: the ground, water, another unit, or its lifetime ran out.
    Miss,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Weapons {
    /// Sorted by (unit, index).
    list: Vec<WeaponState>,
    /// Targets units' current orders point their weapons at, set by the
    /// caller before each step.
    pub ordered: std::collections::BTreeMap<EntityId, OrderedTarget>,
    /// Aircraft on patrol or aggressive move and their command, id order,
    /// set by the caller before each step ([`Weapons::patrol_attacks`]).
    #[serde(skip)]
    pub patrolling: Vec<(EntityId, u32)>,
    /// What each of `patrolling` attacks, id order.
    #[serde(default)]
    patrols: Vec<AirPatrol>,
    /// Those of `patrolling` whose task asked for an air staging pad this
    /// step ([`Entity::needs_air_staging`](crate::engine::sim::entity::Entity::needs_air_staging)),
    /// id order: the caller sends them if there is one.
    #[serde(skip)]
    pub needs_pad: Vec<EntityId>,
    /// Live projectiles, id order, for projectile-targeting weapons (set by
    /// the caller before each step; empty when no weapon wants them).
    pub projectiles: Vec<ProjectileView>,
    /// The sim tick being stepped (set by the caller): stunned units'
    /// weapons hold fire.
    pub tick: u64,
    /// The map's water surface height (set by the caller), for weapons
    /// that only fire above or below it.
    pub water: Option<Fx>,
    /// What target searches pass over (set by the caller).
    pub filters: SearchFilters,
    /// Per-weapon events of the last pass, reused (indexed like `list`).
    scratch: Vec<[Option<WeaponEventKind>; MAX_EVENTS]>,
    /// Posed muzzles (and clip-posed barrel pitches) of the last
    /// [`Weapons::pose_muzzles`], reused.
    posed: Vec<Option<(FxVec3, Option<crate::engine::sim::pose::AimBase>)>>,
    /// The armies in each unit grid cell this step, reused.
    #[serde(skip)]
    cells: ArmyCells,
    /// `projectiles` by XZ cell this step, reused.
    #[serde(skip)]
    projectile_grid: ProjectileGrid,
}

/// An aircraft's patrol or aggressive move ([`Weapons::patrol_attacks`]).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct AirPatrol {
    unit: EntityId,
    command: u32,
    /// The tick of its next step, and how many it has taken.
    next: u64,
    steps: u32,
    /// What it attacks, where it was when it began (its guarded position),
    /// and the tick from which it may engage.
    attack: Option<(EntityId, FxVec3, u64)>,
}

/// The projectile views in a coarse XZ grid, built once a step (when some
/// weapon targets projectiles) from the id-ordered list: an anti-projectile
/// weapon's search reads only the cells its range reaches instead of every
/// projectile in flight. Each cell lists indices into the list, ascending;
/// the search keeps the least (distance, id) of the candidates, so the
/// order cells are read in can't change its answer. Projectiles off the
/// grid's span are listed in its edge cells, and a query is clamped the
/// same way, so it still sees them.
#[derive(Default)]
pub struct ProjectileGrid {
    /// Cell (0, 0)'s corner, whole world units.
    origin: (i64, i64),
    /// Cells are `1 << shift` world units square.
    shift: u32,
    /// Cells across, down (0 when there's nothing to search).
    dims: (usize, usize),
    /// Per cell, its first index in `items` (one more entry at the end).
    starts: Vec<u32>,
    /// Indices into the projectile list, cell by cell.
    items: Vec<u32>,
    /// Each projectile's cell, reused.
    cell_of: Vec<u32>,
}

impl ProjectileGrid {
    /// Cells per side at most (a wider spread gets bigger cells).
    const MAX_DIM: i64 = 256;
    /// The smallest cell, as a shift: 32 world units.
    const MIN_SHIFT: u32 = 5;

    fn floor(v: Fx) -> i64 {
        v.floor().to_num::<i64>()
    }

    /// Lists `projectiles` (empty when `wanted` is false: no searches).
    pub fn build(&mut self, projectiles: &[ProjectileView], wanted: bool) {
        self.dims = (0, 0);
        self.starts.clear();
        self.items.clear();
        self.cell_of.clear();
        if !wanted || projectiles.is_empty() {
            return;
        }
        let (mut lo_x, mut lo_z, mut hi_x, mut hi_z) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
        for v in projectiles {
            let (x, z) = (Self::floor(v.position.x), Self::floor(v.position.z));
            lo_x = lo_x.min(x);
            lo_z = lo_z.min(z);
            hi_x = hi_x.max(x);
            hi_z = hi_z.max(z);
        }
        let mut shift = Self::MIN_SHIFT;
        while ((hi_x - lo_x) >> shift) >= Self::MAX_DIM || ((hi_z - lo_z) >> shift) >= Self::MAX_DIM {
            shift += 1;
        }
        self.shift = shift;
        self.origin = (lo_x, lo_z);
        let dims = ((((hi_x - lo_x) >> shift) + 1) as usize, (((hi_z - lo_z) >> shift) + 1) as usize);
        self.dims = dims;
        self.starts.resize(dims.0 * dims.1 + 1, 0);
        for v in projectiles {
            let c = self.cell(Self::floor(v.position.x), Self::floor(v.position.z));
            self.cell_of.push(c as u32);
            self.starts[c + 1] += 1;
        }
        for i in 1..self.starts.len() {
            self.starts[i] += self.starts[i - 1];
        }
        self.items.resize(projectiles.len(), 0);
        // (Each cell's next free slot; the list is in id order, so each
        // cell's indices come out ascending.)
        let mut next = self.starts.clone();
        for (i, &c) in self.cell_of.iter().enumerate() {
            let slot = &mut next[c as usize];
            self.items[*slot as usize] = i as u32;
            *slot += 1;
        }
    }

    /// The cell holding whole-unit point (x, z), clamped onto the grid.
    fn cell(&self, x: i64, z: i64) -> usize {
        let cx = ((x - self.origin.0) >> self.shift).clamp(0, self.dims.0 as i64 - 1) as usize;
        let cz = ((z - self.origin.1) >> self.shift).clamp(0, self.dims.1 as i64 - 1) as usize;
        cz * self.dims.0 + cx
    }

    /// The nearest projectile (XZ, ties to the lowest id) within `radius` of
    /// `at` that `ok` accepts. `ok` must only accept projectiles within
    /// `radius` (XZ) of `at`: the cells read cover that square, a unit
    /// wider (fixed-point rounding at the edge), and nothing more. With no
    /// grid (not built) it reads the whole list.
    pub fn nearest<'a>(&self, projectiles: &'a [ProjectileView], at: FxVec3, radius: Fx, mut ok: impl FnMut(&ProjectileView) -> bool) -> Option<&'a ProjectileView> {
        let mut best: Option<(Fx, &ProjectileView)> = None;
        let mut take = |v: &'a ProjectileView| {
            if ok(v) {
                let d = dist2_xz(v.position, at);
                if best.is_none_or(|(bd, bv)| (d, v.id) < (bd, bv.id)) {
                    best = Some((d, v));
                }
            }
        };
        if self.dims.0 == 0 {
            projectiles.iter().for_each(take);
            return best.map(|(_, v)| v);
        }
        let r = radius.max(Fx::ZERO).saturating_add(Fx::ONE);
        let (x0, z0) = (Self::floor(at.x.saturating_sub(r)), Self::floor(at.z.saturating_sub(r)));
        let (x1, z1) = (Self::floor(at.x.saturating_add(r)), Self::floor(at.z.saturating_add(r)));
        let (c0, c1) = (self.cell(x0, z0), self.cell(x1, z1));
        let (cx0, cz0, cx1, cz1) = (c0 % self.dims.0, c0 / self.dims.0, c1 % self.dims.0, c1 / self.dims.0);
        for cz in cz0..=cz1 {
            let row = cz * self.dims.0;
            let (a, b) = (self.starts[row + cx0] as usize, self.starts[row + cx1 + 1] as usize);
            for &i in &self.items[a..b] {
                take(&projectiles[i as usize]);
            }
        }
        best.map(|(_, v)| v)
    }
}

/// Which armies have units in each unit grid cell, and which armies each
/// is hostile to, as of this step (rebuilt before it; the world doesn't
/// change during it). A unit search only takes a hostile unit, so a search
/// whose cells hold none of its army's enemies can find nothing: it skips
/// the walk over its candidates (most searches late in a game: a base's
/// defences and idle units with only friends about).
pub struct ArmyCells {
    /// Per unit grid cell, a bit per army (armies 0..64) with a unit listed
    /// in it.
    masks: Vec<u64>,
    /// The armies with a unit in some cell.
    present: u64,
    /// Per army in `present`, the armies in `present` it's hostile to.
    enemies: [u64; 64],
    /// A unit with an army of 64 or more is listed: no skipping.
    off: bool,
    /// Cell index buffer.
    scratch: Vec<u32>,
}

impl Default for ArmyCells {
    fn default() -> Self {
        ArmyCells { masks: Vec::new(), present: 0, enemies: [0; 64], off: false, scratch: Vec::new() }
    }
}

impl ArmyCells {
    fn build(&mut self, world: &EntityWorld, armies: Option<&Armies>) {
        let _s = crate::prof_span!("weapons army cells");
        self.masks.clear();
        self.present = 0;
        self.off = false;
        self.scratch.clear();
        let (lo, hi) = (Fx::MIN, Fx::MAX);
        world.unit_cells_in(lo, lo, hi, hi, &mut self.scratch);
        let n = self.scratch.iter().copied().max().map_or(0, |m| m as usize + 1);
        self.masks.resize(n, 0);
        for &c in &self.scratch {
            let mut m = 0u64;
            for &id in world.unit_cell(c) {
                if let Some(a) = world.get(id).and_then(|e| e.army) {
                    if a >= 64 {
                        self.off = true;
                    } else {
                        m |= 1 << a;
                    }
                }
            }
            self.masks[c as usize] = m;
            self.present |= m;
        }
        let mut bits = self.present;
        while bits != 0 {
            let a = bits.trailing_zeros();
            bits &= bits - 1;
            let mut e = 0u64;
            let mut others = self.present;
            while others != 0 {
                let b = others.trailing_zeros();
                others &= others - 1;
                if hostile_to(Some(a), Some(b), armies) {
                    e |= 1 << b;
                }
            }
            self.enemies[a as usize] = e;
        }
    }

    /// The armies hostile to `army` that a search over the box could meet
    /// (a superset of the hostile armies among its candidates), or `None`
    /// when that isn't known.
    fn enemies_in(&self, world: &EntityWorld, army: Option<u32>, (x0, z0, x1, z1): (Fx, Fx, Fx, Fx), scratch: &mut Vec<u32>) -> Option<u64> {
        if self.off {
            return None;
        }
        let Some(a) = army else { return Some(0) };
        if a >= 64 || self.present & (1 << a) == 0 {
            return None;
        }
        scratch.clear();
        world.unit_cells_in(x0, z0, x1, z1, scratch);
        let mut m = 0u64;
        for &c in scratch.iter() {
            m |= self.masks.get(c as usize).copied()?;
        }
        Some(m & self.enemies[a as usize])
    }
}

/// Whether army `a`'s weapons treat army `b` as an enemy (the search's
/// rule: no armies known, only other armies).
fn hostile_to(a: Option<u32>, b: Option<u32>, armies: Option<&Armies>) -> bool {
    match (a, b, armies) {
        (Some(a), Some(b), Some(armies)) => armies.alliance(a, b) == Alliance::Enemy,
        (Some(a), Some(b), None) => a != b,
        _ => false,
    }
}

/// Candidates moho's target search passes over (MohoEngine.dll 0x101c4ca0).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct SearchFilters {
    /// The `BENIGN` category (civilian and campaign structures, walls;
    /// 0x101c4eca, the category named at 0x101c4d40).
    pub benign: Option<CategorySet>,
    /// The playable area (x0, z0, x1, z1), edges included: a candidate
    /// outside it is passed over unless it's in the air (0x101c4f78..
    /// 0x101c4fd7). `None`: the whole map.
    pub playable: Option<(Fx, Fx, Fx, Fx)>,
}

impl SearchFilters {
    /// Whether the search may take `e`.
    fn allow(&self, e: &crate::engine::sim::entity::Entity, layer: crate::engine::sim::layer::Layer) -> bool {
        let benign = self.benign.as_ref().is_some_and(|b| e.category_index.is_some_and(|c| b.contains(c)));
        let p = e.position();
        let air = layer == crate::engine::sim::layer::Layer::Air;
        let outside = !air && self.playable.is_some_and(|(x0, z0, x1, z1)| p.x < x0 || p.z < z0 || p.x > x1 || p.z > z1);
        !benign && !outside && !Self::held(e, air)
    }

    /// A unit the search passes over while it's held: attached to a parent
    /// and in the air or unfinished (a factory's buildee on its pad, an
    /// aircraft docked), or an unfinished aircraft (0x101c4ee2..0x101c4f23:
    /// the parent at `+0x18c`, `IsBeingBuilt` at vtable slot 0x2c). A
    /// structure under construction isn't attached, so stays a target.
    /// Search only: an attack order still takes it.
    fn held(e: &crate::engine::sim::entity::Entity, air: bool) -> bool {
        let unfinished = e.fraction_complete < Fx::ONE;
        (e.attachment.is_some() && (air || unfinished)) || (air && unfinished)
    }
}

/// What [`Weapons::range_for`] picks a weapon for.
#[derive(Clone, Copy, Debug)]
pub enum RangeTarget {
    /// A unit: its layer and category index.
    Unit { layer: LayerMask, category: Option<u32> },
    /// A ground point: `LAND` above water, `WATER` below.
    Ground { layer: LayerMask },
}

impl RangeTarget {
    /// A ground point: `LAND`, or `WATER` where the water is above the
    /// terrain.
    pub fn ground(terrain: Option<&Terrain>, p: FxVec3) -> Self {
        let water = terrain.is_some_and(|t| t.surface_at(p.x, p.z) > t.height_at(p.x, p.z));
        RangeTarget::Ground { layer: if water { LayerMask::WATER } else { LayerMask::LAND } }
    }

    /// What an entity target is to [`Weapons::range_for`]: a unit by its
    /// layer and category; a prop (a tree, a rock: an attack order may name
    /// one) as the ground it stands on, which only weapons that fire at the
    /// ground can hit. Anything else, nothing.
    pub fn of(e: &crate::engine::sim::entity::Entity, terrain: Option<&Terrain>) -> Option<Self> {
        match e.kind {
            EntityKind::Unit => Some(RangeTarget::Unit { layer: e.unit.as_deref()?.layer.mask(), category: e.category_index }),
            EntityKind::Prop => Some(Self::ground(terrain, e.position())),
            _ => None,
        }
    }
}

impl Weapons {
    /// Units whose `AutoInitiateAttackCommand` weapon picked a unit target
    /// itself (not from an order), with that target: the first such weapon
    /// per unit, in unit id order.
    pub fn auto_initiated(&self) -> Vec<(EntityId, EntityId)> {
        let mut out: Vec<(EntityId, EntityId)> = Vec::new();
        for w in self.iter() {
            if let (true, false, Some(WeaponTarget::Entity(t))) = (w.auto_initiate, w.target_from_order, w.target)
                && out.last().is_none_or(|l| l.0 != w.unit) {
                out.push((w.unit, t));
            }
        }
        out
    }

    /// Before a step: each weapon with a target and a muzzle bone gets its
    /// muzzle's posed world position from `at(weapon, all)` (the pose reads
    /// every weapon's aim), the rest none. Parallel from `PARALLEL_MIN`
    /// weapons; each result is the weapon's own, so order doesn't matter.
    pub fn pose_muzzles(&mut self, at: impl Fn(&WeaponState, &Weapons) -> Option<(FxVec3, Option<crate::engine::sim::pose::AimBase>)> + Sync) {
        use rayon::prelude::*;
        let mut posed = std::mem::take(&mut self.posed);
        posed.clear();
        let one = |w: &WeaponState| if w.target.is_some() && (w.muzzle_bone.is_some() || w.aim_bone.is_some()) { at(w, self) } else { None };
        if self.list.len() >= PARALLEL_MIN {
            self.list.par_iter().with_min_len(64).map(one).collect_into_vec(&mut posed);
        } else {
            posed.extend(self.list.iter().map(one));
        }
        for (w, p) in self.list.iter_mut().zip(posed.iter()) {
            w.muzzle_posed = p.map(|(muzzle, _)| muzzle);
            // The aim frame, barrel tilt and solution's start as the
            // manipulators before the aim leave them, else as modelled.
            if let Some((_, base)) = p {
                let pitch_rest = base.map_or(w.model_pitch_rest, |b| b.pitch_rest);
                w.aim_frame = base.map(|b| b.yaw_frame);
                w.aim_muzzle = base.map(|b| b.muzzle);
                if pitch_rest != w.pitch_rest {
                    w.pitch_rest = pitch_rest;
                    w.rest_pitch = if pitch_rest == FxQuat::IDENTITY { Fx::ZERO } else { crate::engine::sim::pose::rest_elevation(pitch_rest) };
                }
            }
        }
        self.posed = posed;
    }

    /// Every silo weapon: (unit, index, kind, max storage, missile
    /// blueprint), in (unit, index) order.
    pub fn silos(&self) -> Vec<(EntityId, u32, SiloKind, u32, String)> {
        // A disabled silo weapon builds nothing (the UEF ACU's missile
        // launcher before its enhancement, though the ACU is in auto mode).
        self.list.iter().filter(|w| w.enabled).filter_map(|w| w.silo.map(|k| (w.unit, w.index, k, w.max_storage, w.projectile_id.clone()))).collect()
    }

    fn position(&self, unit: EntityId, index: u32) -> Result<usize, usize> {
        self.list.binary_search_by_key(&(unit, index), |w| (w.unit, w.index))
    }

    /// The weapon's state, created with defaults if new.
    pub fn get_mut(&mut self, unit: EntityId, index: u32) -> &mut WeaponState {
        let i = match self.position(unit, index) {
            Ok(i) => i,
            Err(i) => {
                self.list.insert(i, WeaponState::new(unit, index));
                i
            }
        };
        &mut self.list[i]
    }

    pub fn get(&self, unit: EntityId, index: u32) -> Option<&WeaponState> {
        self.position(unit, index).ok().map(|i| &self.list[i])
    }

    /// The weapon's state, if it has one (not created).
    pub fn find_mut(&mut self, unit: EntityId, index: u32) -> Option<&mut WeaponState> {
        self.position(unit, index).ok().map(|i| &mut self.list[i])
    }

    /// A followed shot of weapon (`unit`, `index`) ended (moho's
    /// `CAcquireTargetTask` listener, MohoEngine.dll 0x101c68f0, miss
    /// handler 0x101c6740). A hit or neutral result clears the misses. A
    /// miss, with the shooter standing still and the target a still unit
    /// off the ground:
    /// - the unit's primary weapon at the target of its attack order: the
    ///   first 5 re-pick the point aimed at; after that nothing (moho then
    ///   stops reporting the ordered target as engaged for 30 target
    ///   checks, which we don't model);
    /// - otherwise, at its current target: the first 10 re-pick the point
    ///   aimed at; the 11th gives the target up, on the ignore list for 10
    ///   target acquisitions, and the weapon searches again.
    pub fn shot_result(&mut self, unit: EntityId, index: u32, result: ShotResult, world: &EntityWorld) {
        let Ok(i) = self.position(unit, index) else { return };
        // The list is sorted by unit, then index: a unit's first weapon is
        // its primary.
        let primary = self.list.partition_point(|w| w.unit < unit) == i;
        let ordered = self.ordered.get(&unit).and_then(|o| match o.target {
            WeaponTarget::Entity(t) => Some(t),
            WeaponTarget::Ground(_) => None,
        });
        let w = &mut self.list[i];
        let Some(m) = w.retarget.as_deref_mut() else { return };
        if result != ShotResult::Miss {
            m.misses = 0;
            return;
        }
        let Some(owner) = world.get(unit).filter(|e| !e.destroyed) else { return };
        if moving(owner) {
            return;
        }
        // A still unit, not in the air.
        let still_ground = |id: EntityId| world.get(id).filter(|e| !e.destroyed && e.unit.as_deref().is_some_and(|d| d.layer != crate::engine::sim::layer::Layer::Air) && !moving(e)).is_some();
        if primary && ordered.is_some_and(still_ground) {
            m.misses += 1;
            if m.misses <= 5 {
                w.target_point = None;
            }
            return;
        }
        let Some(WeaponTarget::Entity(t)) = w.target else { return };
        if !still_ground(t) {
            return;
        }
        m.misses += 1;
        if m.misses <= 10 {
            w.target_point = None;
            return;
        }
        match m.ignored.iter_mut().find(|(id, _)| *id == t) {
            Some(entry) => entry.1 = 10,
            None => m.ignored.push((t, 10)),
        }
        // Moho's swap to the empty unit target is itself a target change:
        // it counts one acquisition off the list and clears the misses.
        w.target = None;
        w.target_point = None;
        w.target_from_order = false;
        w.check_countdown = 0;
        m.dropped_on_miss = true;
        m.misses = 0;
        count_ignored(m, world);
    }

    /// An attack order a weapon started itself (`AutoInitiateAttackCommand`,
    /// `api::weapon`) whose target is already in range: moho's attack task
    /// runs as the order is given and sets the desired target in the same
    /// tick ([`reset_to_desired`] on each of the unit's weapons), so the
    /// weapon that found the target hears `OnGotTarget`, `OnLostTarget` (and
    /// a `NeedPrep` weapon `OnGotTarget` again) in one tick and takes the
    /// target back on the next. Real game (`probe_tgt_autoinit`,
    /// `probe_tgt_bandidle`): a gunship and Novaxes, both events at T+1 of
    /// the target appearing, the target again at T+2. Appends the events.
    pub fn desire(&mut self, unit: EntityId, target: WeaponTarget, world: &EntityWorld, out: &mut Vec<WeaponEvent>) {
        let start = self.list.partition_point(|w| w.unit < unit);
        let end = start + self.list[start..].partition_point(|w| w.unit == unit);
        for w in &mut self.list[start..end] {
            let index = w.index;
            reset_to_desired(w, target, world, |kind| out.push(WeaponEvent { unit, index, kind }));
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &WeaponState> {
        self.list.iter()
    }

    /// Whether any weapon shoots projectiles (only then are they gathered).
    pub fn any_targets_projectiles(&self) -> bool {
        self.list.iter().any(|w| w.targets_projectiles)
    }

    /// A unit's weapons in index order.
    pub fn of(&self, unit: EntityId) -> &[WeaponState] {
        let start = self.list.partition_point(|w| w.unit < unit);
        let end = start + self.list[start..].partition_point(|w| w.unit == unit);
        &self.list[start..end]
    }

    /// The range of the weapon a unit engages a target with: moho's
    /// `GetTargetWeapon(target)` (`CAiAttackerImpl` vtable +0x30,
    /// MohoEngine.dll 0x101c41f0), which sizes a hovering aircraft's circle
    /// (`CalcCirclingOrientation`) and here also the attack approach. The
    /// first weapon in blueprint order (FAF lists a unit's main weapon
    /// first) whose check passes ([`WeaponState::can_attack`]). Moho checks
    /// nothing else (enabled, manual fire, range). A Soul Ripper's guns (30),
    /// not its anti-air missiles (60, layer caps `Air|Land` but only allowed
    /// `AIR`), against a land unit.
    pub fn range_for(&self, unit: EntityId, target: RangeTarget) -> Option<Fx> {
        self.target_weapon(unit, target).map(|w| w.max_radius)
    }

    /// The weapon [`Weapons::range_for`] picks.
    pub fn target_weapon(&self, unit: EntityId, target: RangeTarget) -> Option<&WeaponState> {
        self.of(unit).iter().find(|w| w.can_attack(target))
    }

    /// Whether any of a unit's weapons fires at the ground on `layer`
    /// (`LAND` / `WATER`): one whose fire layers include it and that isn't
    /// `CannotAttackGround`. What decides whether an attack order on a prop
    /// stands (`api::orders`).
    pub fn fires_at_ground(&self, unit: EntityId, layer: LayerMask) -> bool {
        self.of(unit).iter().any(|w| (w.enabled || !w.ignore_if_disabled) && !w.cannot_attack_ground && !w.targets_projectiles && w.fire_target_layers.intersects(layer))
    }

    /// Whether a unit with an attack order is in range of its target: when
    /// moho's attack task sets it as the attacker's desired target
    /// ([`Weapons::attack_stand`] is [`AttackStand::InRange`]).
    /// A unit that can't move is always in range: the task sets the target
    /// as it starts (state 1, MohoEngine.dll 0x101df850..0x101df903).
    pub fn in_attack_range(&self, world: &EntityWorld, terrain: Option<&Terrain>, unit: EntityId, target: WeaponTarget) -> bool {
        immobile(world, unit) || self.attack_stand(world, terrain, unit, target) == Some(AttackStand::InRange)
    }

    /// Where a unit with an attack order stands against its target, by the
    /// tests of moho's attack task while it moves (`CUnitAttackTargetTask`
    /// update MohoEngine.dll 0x101df700, state 3 from 0x101dfaf0), in its
    /// order:
    /// - in range (0x101dfba5): the attacker's vtable +0x44 (0x101c4460)
    ///   for the weapon [`Weapons::range_for`] picks: enabled (+0xac), able
    ///   to attack the target, and its range test 0
    ///   ([`WeaponState::range_code`], on the target's own position, a
    ///   structure's centre like any unit's). The task then sets the
    ///   desired target and stops moving. An aircraft is in range within its
    ///   `EngageDistance` too, whatever its weapons' reach (0x101df170).
    /// - too close (0x101dfc53): vtable +0x4c (0x101c45e0) over all the
    ///   weapons that can attack the target: none of them enabled with
    ///   range test 0, and one of them inside its `MinRadius` (test 1). The
    ///   task then backs off (state 2, 0x101df927).
    /// - otherwise it keeps moving toward the target: beyond the picked
    ///   weapon's reach ([`AttackStand::Closing`]), or within it but outside
    ///   its heading arc ([`AttackStand::OutsideArc`]; or disabled, or
    ///   beyond its height limit: `Closing`).
    ///
    /// A unit that can't move is always in range. `None`: no weapon can
    /// attack the target, or it's gone.
    pub fn attack_stand(&self, world: &EntityWorld, terrain: Option<&Terrain>, unit: EntityId, target: WeaponTarget) -> Option<AttackStand> {
        let me = world.get(unit)?;
        let (p, kind) = match target {
            WeaponTarget::Entity(t) => {
                let e = world.get(t).filter(|e| !e.destroyed)?;
                (e.position(), RangeTarget::of(e, terrain)?)
            }
            WeaponTarget::Ground(p) => (p, RangeTarget::ground(terrain, p)),
        };
        if immobile(world, unit) {
            return Some(AttackStand::InRange);
        }
        let w = self.target_weapon(unit, kind)?;
        let engage = engage_distance(me);
        if engage > Fx::ZERO && dist2_xz(me.position(), p) < engage.saturating_mul(engage) {
            return Some(AttackStand::InRange);
        }
        let code = w.range_code(me, p);
        if w.enabled && code == Reach::InRange {
            return Some(AttackStand::InRange);
        }
        // (vtable +0x4c: an enabled weapon in range ends the search.)
        let mut too_close = None;
        for o in self.of(unit).iter().filter(|o| o.can_attack(kind)) {
            match if o.index == w.index { code } else { o.range_code(me, p) } {
                Reach::InRange if o.enabled => {
                    too_close = None;
                    break;
                }
                Reach::TooClose => too_close = Some(too_close.unwrap_or(Fx::ZERO).max(o.min_radius)),
                _ => {}
            }
        }
        if let Some(min_radius) = too_close {
            return Some(AttackStand::TooClose { min_radius, max_radius: w.max_radius });
        }
        Some(match (code, w.heading_arc) {
            (Reach::OutsideArc, Some((centre, range))) => AttackStand::OutsideArc { centre, range },
            _ => AttackStand::Closing,
        })
    }

    /// Aircraft on patrol look for enemies themselves, further out than
    /// their weapons do: every [`PATROL_STEP_TICKS`] one that isn't
    /// attacking searches with its first weapon that isn't fired by hand,
    /// out to its `GuardScanRadius` in place of the weapon's reach, and
    /// attacks what it finds as if ordered to (from the next step, within
    /// `EngageDistance` or its weapon's range), until that's gone or it's
    /// further than `GuardReturnRadius` from where it began (`CUnitPatrolTask`,
    /// MohoEngine.dll 0x102064c0, its search 0x10205c80 -> 0x101c4ca0 for the
    /// weapon of 0x101c4260; the break-off 0x101c5c30). In the base game's
    /// data T3 fighters scan 100 and T1 ones 60, so T3 ones engage first, at
    /// 50 (dev/probes `probe_air_fights`: targets at tick 49 against 56).
    /// The same step first looks for an air staging pad if the aircraft
    /// needs one ([`Weapons::needs_pad`]; 0x1020652a), so never in the
    /// middle of an attack.
    fn patrol_attacks(&mut self, world: &EntityWorld, armies: Option<&Armies>, intel: Option<&IntelGrids>, terrain: Option<&Terrain>) {
        let mut old = std::mem::take(&mut self.patrols).into_iter().peekable();
        let patrolling = std::mem::take(&mut self.patrolling);
        let cells = std::mem::take(&mut self.cells);
        let (nothing, no_projectiles, mut buf) = (std::collections::BTreeMap::new(), ProjectileGrid::default(), Vec::new());
        let mut patrols = Vec::with_capacity(patrolling.len());
        self.needs_pad.clear();
        for &(unit, command) in &patrolling {
            while old.next_if(|p| p.unit < unit).is_some() {}
            let Some((me, data)) = world.get(unit).and_then(|e| Some((e, e.unit.as_deref()?))) else { continue };
            // (The first step is the tick the order starts, one before it's
            // seen here: it runs now, the later ones 6 apart from then.)
            let started = self.tick.saturating_sub(1);
            let mut p = old.next_if(|p| p.unit == unit && p.command == command).unwrap_or(AirPatrol { unit, command, next: started, steps: 0, attack: None });
            let (scan, back) = (data.guard_scan_radius, data.guard_return_radius);
            p.attack = p.attack.filter(|&(t, from, _)| {
                let away = me.position() - from;
                world.get(t).is_some_and(|e| !e.destroyed && !e.cold.killed) && sq(away.x).saturating_add(sq(away.y)).saturating_add(sq(away.z)) <= sq(back)
            });
            if p.attack.is_none() && self.tick >= p.next {
                p.next = if p.next == started { started } else { self.tick } + crate::engine::sim::movement::PATROL_STEP_TICKS;
                p.steps = p.steps.saturating_add(1);
                if me.needs_air_staging() {
                    self.needs_pad.push(unit);
                }
                if let Some(w) = self.of(unit).iter().find(|w| !w.manual_fire && w.max_radius > Fx::ZERO && !w.targets_projectiles) {
                    // The weapon's own search, reaching as far as the scan.
                    let mut w = WeaponState { target: None, target_from_order: false, primary_target: None, check_countdown: 0, order_seen: None, tracking_radius: scan / w.max_radius, ..w.clone() };
                    advance_target(&mut w, world, armies, intel, &nothing, &[], &no_projectiles, self.tick, self.water, &self.filters, terrain, &cells, &mut buf);
                    if let Some(WeaponTarget::Entity(t)) = w.target
                        && world.get(t).is_some_and(|e| dist2_xz(e.position(), me.position()) < sq(scan)) {
                        p.attack = Some((t, me.position(), p.next));
                    }
                }
            }
            if let Some((t, _, from)) = p.attack {
                let target = WeaponTarget::Entity(t);
                let in_range = self.tick >= from && self.in_attack_range(world, terrain, unit, target);
                self.ordered.insert(unit, OrderedTarget { target, silo: None, overcharge: None, in_range });
            }
            patrols.push(p);
        }
        (self.patrols, self.patrolling, self.cells) = (patrols, patrolling, cells);
    }

    /// Aircraft whose patrol or aggressive move may end at its point on
    /// `tick`, id order: at its steps from the fourth on, while it attacks
    /// nothing (moho's `CUnitPatrolTask` counts them, +0xc0,
    /// MohoEngine.dll 0x102066f2). Read after this tick's step (weapons go before
    /// movement).
    pub fn patrol_checks(&self, tick: u64) -> impl Iterator<Item = EntityId> + '_ {
        self.patrols.iter().filter(move |p| p.attack.is_none() && p.steps > 3 && p.next == tick + crate::engine::sim::movement::PATROL_STEP_TICKS).map(|p| p.unit)
    }

    /// What each aircraft on patrol is attacking, id order.
    pub fn patrol_targets(&self) -> impl Iterator<Item = (EntityId, EntityId)> + '_ {
        self.patrols.iter().filter_map(|p| Some((p.unit, p.attack?.0)))
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Drops all weapon state of a destroyed unit.
    pub fn remove_unit(&mut self, unit: EntityId) {
        self.list.retain(|w| w.unit != unit);
    }

    /// Drops the weapon state of every unit in `units` (sorted ascending) in
    /// one pass.
    pub fn remove_units(&mut self, units: &[EntityId]) {
        self.list.retain(|w| units.binary_search(&w.unit).is_err());
    }
}

/// Advances every weapon one tick and appends its events to `out` in
/// (unit, weapon) order. A weapon that switched targets reports neither a
/// lost nor a got target; fire comes last.
/// `intel`: when present, weapons only acquire and keep targets their army
/// detects (seen, or on its radar / sonar / omni; `sim::vision`).
pub fn step(weapons: &mut Weapons, world: &EntityWorld, armies: Option<&Armies>, intel: Option<&IntelGrids>, out: &mut Vec<WeaponEvent>) {
    step_with(weapons, world, armies, intel, None, out, PARALLEL_MIN);
}

/// [`step`] going parallel at `parallel_min` weapons or more.
/// `terrain`: target searches skip candidates it blocks
/// ([`Terrain::blocks_fire`]); none, no test.
pub fn step_with(weapons: &mut Weapons, world: &EntityWorld, armies: Option<&Armies>, intel: Option<&IntelGrids>, terrain: Option<&Terrain>, out: &mut Vec<WeaponEvent>, parallel_min: usize) {
    use rayon::prelude::*;
    weapons.cells.build(world, armies);
    weapons.patrol_attacks(world, armies, intel, terrain);
    let Weapons { list, scratch, ordered, projectiles, tick, water, filters, cells, projectile_grid, .. } = weapons;
    let mut held = claims(list, projectiles, world);
    projectile_grid.build(projectiles, list.iter().any(|w| w.targets_projectiles));
    let pgrid = &*projectile_grid;
    let (ordered, projectiles, tick, water, filters) = (&*ordered, &projectiles[..], *tick, *water, &*filters);
    let cells = &*cells;
    scratch.clear();
    scratch.resize(list.len(), [None; MAX_EVENTS]);
    // Weapons that follow their unit's primary weapon run after the rest,
    // seeing its target from this tick as moho's in-order weapon tasks do.
    let follows = |w: &WeaponState| w.prefers_primary_target || w.stop_on_primary_busy;
    if list.len() >= parallel_min {
        list.par_iter_mut()
            .zip(scratch.par_iter_mut())
            .with_min_len(64)
            .filter(|(w, _)| !follows(w))
            .for_each_init(|| (Vec::new(), crate::prof_span!("weapons advance (worker)")), |(buf, _), (w, ev)| *ev = advance(w, world, armies, intel, ordered, projectiles, pgrid, tick, water, filters, terrain, cells, buf));
    } else {
        let mut buf = Vec::new();
        for (w, ev) in list.iter_mut().zip(scratch.iter_mut()).filter(|(w, _)| !follows(w)) {
            *ev = advance(w, world, armies, intel, ordered, projectiles, pgrid, tick, water, filters, terrain, cells, &mut buf);
        }
    }
    // Followers. The list is sorted by unit, then index: a unit's first
    // weapon is its primary. A follower depends only on its own unit's
    // primary, so when that primary is not a follower its target is final
    // after the pass above: copy it in (serial, cheap), then advance those
    // followers in parallel. Units whose primary is itself a follower
    // (rare) keep the in-order serial walk: primary first, then siblings.
    let _followers = crate::prof_span!("weapons followers");
    let entity_target = |w: &WeaponState| match w.target {
        Some(WeaponTarget::Entity(t)) => Some(t),
        _ => None,
    };
    // Units whose primary follows, ascending (the list is in unit order).
    let mut serial_units: Vec<EntityId> = Vec::new();
    let mut any_parallel = false;
    let mut primary: Option<(EntityId, Option<EntityId>)> = None;
    for w in list.iter_mut() {
        if primary.is_none_or(|(u, _)| u != w.unit) {
            if follows(w) {
                serial_units.push(w.unit);
            }
            primary = Some((w.unit, entity_target(w)));
        } else if follows(w) && serial_units.last() != Some(&w.unit) {
            w.primary_target = primary.and_then(|(_, t)| t);
            any_parallel = true;
        }
    }
    // Followers whose primary does not follow: they are never a unit's
    // first weapon, and their unit is not in `serial_units`.
    let ready = |w: &WeaponState| follows(w) && serial_units.binary_search(&w.unit).is_err();
    if any_parallel {
        if list.len() >= parallel_min {
            list.par_iter_mut()
                .zip(scratch.par_iter_mut())
                .with_min_len(64)
                .filter(|(w, _)| ready(w))
                .for_each_init(|| (Vec::new(), crate::prof_span!("weapons follower (worker)")), |(buf, _), (w, ev)| *ev = advance(w, world, armies, intel, ordered, projectiles, pgrid, tick, water, filters, terrain, cells, buf));
        } else {
            let mut buf = Vec::new();
            for (w, ev) in list.iter_mut().zip(scratch.iter_mut()).filter(|(w, _)| ready(w)) {
                *ev = advance(w, world, armies, intel, ordered, projectiles, pgrid, tick, water, filters, terrain, cells, &mut buf);
            }
        }
    }
    let mut buf = Vec::new();
    for &unit in &serial_units {
        let start = list.partition_point(|w| w.unit < unit);
        let end = start + list[start..].partition_point(|w| w.unit == unit);
        let mut primary = None;
        for (i, (w, ev)) in list[start..end].iter_mut().zip(scratch[start..end].iter_mut()).enumerate() {
            if follows(w) {
                w.primary_target = if i == 0 { None } else { primary };
                *ev = advance(w, world, armies, intel, ordered, projectiles, pgrid, tick, water, filters, terrain, cells, &mut buf);
            }
            if i == 0 {
                primary = entity_target(w);
            }
        }
    }
    drop(_followers);
    settle_claims(list, scratch, projectiles, &mut held);
    for (w, ev) in list.iter().zip(scratch.iter()) {
        // A weapon that went from one target straight to another tells its
        // script nothing: moho's target task ends in a single
        // `UnitWeapon::SetTarget` (MohoEngine.dll 0x102b1d90), which runs
        // `OnLostTarget` only when the weapon had a target and the new one is
        // empty (0x102b1dc0..0x102b1dd4) and `OnGotTarget` only when it had
        // none and the new one isn't (0x102b1fab..0x102b1fc1). Real game
        // (`probe_retarget`): a point defence whose target is killed,
        // destroyed or warped away with another in range holds the other two
        // ticks later with neither callback; alone, it hears `OnLostTarget`.
        // (Before, a script that turned its weapon off in `OnLostTarget`
        // heard `OnGotTarget` in the same tick: LOUD's packing state.)
        let switched = w.target.is_some() && ev.contains(&Some(WeaponEventKind::LostTarget));
        for kind in ev.iter().flatten() {
            if switched && matches!(kind, WeaponEventKind::LostTarget | WeaponEventKind::GotTarget) {
                continue;
            }
            out.push(WeaponEvent { unit: w.unit, index: w.index, kind: *kind });
        }
    }
}

/// Who holds which projectile as a weapon target: (projectile, unit), sorted,
/// one entry a unit; each view's `shooters` is set from it. Moho keeps the
/// list on the target entity (+0x218: `UnitWeapon::SetTarget`, MohoEngine.dll
/// 0x102b1d90, adds the weapon's unit to the new target, 0x102b1fa6, and
/// takes it off the old one, 0x102b1e16; destroyed and dead shooters are
/// pruned, 0x1025ead0), and its projectile search (0x101c5270) passes over a
/// projectile whose shooters number its blueprint's `DesiredShooterCap`
/// (0x101c5491..0x101c54a9). FAF probe `probe_smd`: of three SMDs in range
/// of one nuke (cap 1) one launches; a second nuke goes to another SMD.
fn claims(list: &[WeaponState], projectiles: &mut [ProjectileView], world: &EntityWorld) -> Vec<(EntityId, EntityId)> {
    if projectiles.is_empty() {
        return Vec::new();
    }
    for v in projectiles.iter_mut() {
        v.shooters = 0;
    }
    let mut held: Vec<(EntityId, EntityId)> = list
        .iter()
        .filter(|w| w.targets_projectiles)
        .filter_map(|w| match w.target {
            Some(WeaponTarget::Entity(t)) => Some((t, w.unit)),
            _ => None,
        })
        .filter(|&(_, unit)| world.get(unit).is_some_and(|e| !e.destroyed && !e.cold.killed))
        .collect();
    held.sort_unstable();
    held.dedup();
    for &(t, _) in &held {
        if let Ok(i) = projectiles.binary_search_by_key(&t, |v| v.id) {
            projectiles[i].shooters += 1;
        }
    }
    held
}

/// The weapons that took a projectile this tick each saw the claims as they
/// stood before it, so several may have taken one with room for fewer: in
/// list order (moho's weapon tasks run one after another, each seeing the
/// last one's claim) those past the cap give it back and search again next
/// tick.
fn settle_claims(list: &mut [WeaponState], events: &mut [[Option<WeaponEventKind>; MAX_EVENTS]], projectiles: &[ProjectileView], held: &mut Vec<(EntityId, EntityId)>) {
    if projectiles.is_empty() {
        return;
    }
    for (w, ev) in list.iter_mut().zip(events.iter_mut()) {
        if !w.targets_projectiles || !ev.contains(&Some(WeaponEventKind::GotTarget)) {
            continue;
        }
        let Some(WeaponTarget::Entity(t)) = w.target else { continue };
        let Ok(view) = projectiles.binary_search_by_key(&t, |v| v.id) else { continue };
        let at = match held.binary_search(&(t, w.unit)) {
            // Another of the unit's weapons holds it already.
            Ok(_) => continue,
            Err(at) => at,
        };
        let start = held.partition_point(|&(p, _)| p < t);
        let shooters = held[start..].partition_point(|&(p, _)| p == t);
        if shooters as u32 >= projectiles[view].shooter_cap {
            w.target = None;
            let mut kept = [None; MAX_EVENTS];
            for (slot, kind) in kept.iter_mut().zip(ev.iter().flatten().filter(|k| !matches!(k, WeaponEventKind::GotTarget | WeaponEventKind::Fire))) {
                *slot = Some(*kind);
            }
            *ev = kept;
        } else {
            held.insert(at, (t, w.unit));
        }
    }
}

fn dist2_xz(a: FxVec3, b: FxVec3) -> Fx {
    let (dx, dz) = (a.x - b.x, a.z - b.z);
    dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz))
}

/// The point `w` aims at on its target `e`: the target bone it picked, else
/// the centre (moho's target point, `Unit::GetTargetPoint`). Read by
/// `GetCurrentTargetPos` and by a body turning to face its weapon's target.
pub fn target_point_of(w: &WeaponState, e: &crate::engine::sim::entity::Entity) -> FxVec3 {
    match w.target_point {
        Some((t, Some(bone))) if t == e.id => e.bone_world_position(Some(bone)),
        _ => aim_point(e),
    }
}

/// Where a weapon aims at entity `e`: the centre of its collision volume.
pub(crate) fn aim_point(e: &crate::engine::sim::entity::Entity) -> FxVec3 {
    use crate::engine::sim::entity::CollisionShape;
    let center = match e.collision_shape() {
        CollisionShape::Box { center, .. } | CollisionShape::Sphere { center, .. } => center,
        CollisionShape::None => FxVec3::default(),
    };
    e.position() + e.orientation.rotate(center)
}

/// The target bone a weapon aims at on `target`, picked when the weapon
/// takes it as its target (moho's set-target path, MohoEngine.dll 0x102b1d43):
/// one of its `AI.TargetBones` at random (`Unit::PickTargetPoint`
/// 0x1028a5b0); an `AboveWaterTargetsOnly` / `BelowWaterTargetsOnly` weapon
/// picks among those above / below the water (0x1028a620 / 0x1028a800).
/// `None`: no such bone, aim at the centre (moho's -1, the entity's own
/// point; ours stays the collision centre, inferred). Random from a hash
/// of (unit, weapon, target, tick), not the sim RNG: weapons step in
/// parallel.
fn pick_target_point(w: &WeaponState, target: &crate::engine::sim::entity::Entity, water: Option<Fx>, tick: u64) -> Option<u32> {
    let bones = &target.unit.as_deref()?.target_bones;
    let level = water.unwrap_or(Fx::from_num(-10000));
    let keep = |b: &&Option<u32>| {
        let y = || target.bone_world_position(**b).y;
        if w.above_water_targets_only { y() > level } else if w.below_water_targets_only { y() < level } else { true }
    };
    let n = bones.iter().filter(keep).count();
    if n == 0 {
        return None;
    }
    let key = ((w.unit as u64) << 40) ^ ((w.index as u64) << 32) ^ ((target.id as u64) << 8) ^ tick.rotate_left(48);
    let pick = (crate::engine::sim::rng::SimRng::new(key).next_u64() % n as u64) as usize;
    bones.iter().filter(keep).nth(pick).copied().flatten()
}

/// Moho's water rule for a unit on the seabed (MohoEngine.dll 0x102b1463):
/// an `AboveWaterTargetsOnly` weapon needs one of its target points above the
/// water, a `BelowWaterTargetsOnly` one one below (strictly; with no target
/// bones, the unit's position). Other layers pass. No water: -10000, as moho.
fn seabed_target_ok((above, below): (bool, bool), e: &crate::engine::sim::entity::Entity, d: &crate::engine::sim::entity::UnitData, water: Option<Fx>) -> bool {
    use crate::engine::sim::layer::Layer;
    if d.layer != Layer::Seabed || !(above || below) {
        return true;
    }
    let level = water.unwrap_or(Fx::from_num(-10000));
    let ok = |y: Fx| if above { y > level } else { y < level };
    if d.target_bones.is_empty() {
        ok(e.position().y)
    } else {
        d.target_bones.iter().any(|&b| ok(e.bone_world_position(b).y))
    }
}

/// A search candidate's rank: priority class, range code, whether it isn't
/// the current target, score, id (the least wins).
type SearchKey = (usize, Reach, bool, Fx, EntityId);

/// What a candidate beyond the weapon's range scores worse by (added to an
/// angle score, times a distance one; MohoEngine.dll 0x1071c1f0).
const SEARCH_PENALTY: Fx = Fx::const_from_int(4);

/// Where a unit on an attack order stands against its target
/// ([`Weapons::attack_stand`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttackStand {
    /// Its weapon can fire on it: the order's target becomes the desired
    /// target and the unit holds.
    InRange,
    /// Inside a weapon's `MinRadius` (the largest of those too close), and
    /// no weapon in range: the unit backs off. `max_radius` is the picked
    /// weapon's.
    TooClose { min_radius: Fx, max_radius: Fx },
    /// Within the picked weapon's reach but outside its heading arc
    /// (`HeadingArcCenter` / `HeadingArcRange`, radians off the body's
    /// heading).
    OutsideArc { centre: Fx, range: Fx },
    /// Anything else: beyond its reach, above or below its height limit, or
    /// the weapon disabled. The unit closes on the target.
    Closing,
}

fn sq(v: Fx) -> Fx {
    v.saturating_mul(v)
}

/// How near its target an aircraft on an attack order engages it
/// (`Air.EngageDistance`, 2D, MohoEngine.dll 0x101df170); 0 for the rest.
fn engage_distance(e: &crate::engine::sim::entity::Entity) -> Fx {
    e.unit.as_deref().filter(|u| u.layer == crate::engine::sim::layer::Layer::Air).map_or(Fx::ZERO, |u| u.motion_params.air.engage_distance)
}

/// Whether a unit can't move (`Physics.MotionType` `RULEUMT_None`).
fn immobile(world: &EntityWorld, unit: EntityId) -> bool {
    world.get(unit).and_then(|e| e.unit.as_deref()).is_some_and(|d| d.motion_params.kind == crate::engine::sim::movement::MotionKind::None)
}

/// Moho's range test of a point (MohoEngine.dll 0x102b19a0), in its order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    InRange,
    /// Within `MinRadius` (moho: at or inside; a weapon without one has no
    /// such band).
    TooClose,
    OutsideArc,
    /// Beyond `MaxRadius`, or further above or below the unit than its
    /// height limit (moho returns the same code for both).
    BeyondMaxRadius,
}

/// `d` is `p`'s squared distance from the unit's position (XZ; moho's range
/// test measures from the unit, not a bone, MohoEngine.dll 0x102b19bd);
/// `max2` / `min2` the squared radii; `height` the unit's height and the
/// weapon's height limit, if it has one (tested after `MinRadius`: a target
/// that close passes as too close whatever its height); `arc_origin` where
/// the heading arc's bearing is taken from (the weapon bone, 0x102b1ac3).
fn range_test(max2: Fx, min2: Fx, height: Option<(Fx, Fx)>, heading_arc: HeadingTest, arc_origin: FxVec3, p: FxVec3, d: Fx) -> Reach {
    if d > max2 {
        Reach::BeyondMaxRadius
    } else if min2 > Fx::ZERO && d <= min2 {
        Reach::TooClose
    } else if height.is_some_and(|(y, limit)| (p.y - y).abs() > limit) {
        Reach::BeyondMaxRadius
    } else if !heading_arc.contains(p.x - arc_origin.x, p.z - arc_origin.z) {
        Reach::OutsideArc
    } else {
        Reach::InRange
    }
}

/// Whether unit `e` is moving (moho compares its position with last
/// tick's; ours, its speed, as `IsMoving`).
fn moving(e: &crate::engine::sim::entity::Entity) -> bool {
    e.unit.as_deref().is_some_and(|u| u.motion_state.speed != Fx::ZERO)
}

/// One acquisition counted off `w`'s ignore list: entries reaching 0, and
/// units moving or gone, leave it (MohoEngine.dll 0x102b3640).
fn count_ignored(m: &mut MissTracking, world: &EntityWorld) {
    m.ignored.retain_mut(|(id, left)| {
        *left -= 1;
        *left > 0 && world.get(*id).is_some_and(|e| !e.destroyed && !moving(e))
    });
}

/// One weapon's tick, then moho's bookkeeping on a target change
/// (`UnitWeapon::SetTarget`, MohoEngine.dll 0x102b1d90): the misses clear,
/// and a new target counts one acquisition off the ignore list.
#[allow(clippy::too_many_arguments)]
fn advance(
    w: &mut WeaponState,
    world: &EntityWorld,
    armies: Option<&Armies>,
    intel: Option<&IntelGrids>,
    ordered: &std::collections::BTreeMap<EntityId, OrderedTarget>,
    projectiles: &[ProjectileView],
    pgrid: &ProjectileGrid,
    tick: u64,
    water: Option<Fx>,
    filters: &SearchFilters,
    terrain: Option<&Terrain>,
    cells: &ArmyCells,
    buf: &mut Vec<EntityId>,
) -> [Option<WeaponEventKind>; MAX_EVENTS] {
    let before = w.target;
    let events = advance_target(w, world, armies, intel, ordered, projectiles, pgrid, tick, water, filters, terrain, cells, buf);
    if let Some(m) = w.retarget.as_deref_mut().filter(|_| w.target != before) {
        m.misses = 0;
        if w.target.is_some() && !m.ignored.is_empty() {
            count_ignored(m, world);
        }
    }
    events
}

/// One weapon's tick (pure apart from `w`); returns up to two events in
/// order: a target change, then fire.
#[allow(clippy::too_many_arguments)]
/// The unit's desired target was set (moho's `SetDesiredTarget`,
/// MohoEngine.dll 0x101c4840): the weapon drops its target
/// (`SetTarget(empty)`, so `OnLostTarget` when it had one) and a `NeedPrep`
/// weapon hears `OnGotTarget` when the desired target is a point or a live
/// entity. The target task takes the desired target on its next run.
fn reset_to_desired(w: &mut WeaponState, desired: WeaponTarget, world: &EntityWorld, mut push: impl FnMut(WeaponEventKind)) {
    // A target an earlier order forced halts fire first, as when an order
    // re-points ([`advance_target`]).
    if w.target_from_order && w.target.is_some() {
        push(WeaponEventKind::HaltFire);
    }
    if w.target.take().is_some() {
        w.target_from_order = false;
        w.check_countdown = 0;
        push(WeaponEventKind::LostTarget);
    }
    let valid = match desired {
        WeaponTarget::Entity(id) => world.get(id).is_some_and(|e| !e.destroyed),
        WeaponTarget::Ground(_) => true,
    };
    if w.need_prep && valid {
        push(WeaponEventKind::Prep);
    }
    w.order_seen = Some(desired);
}

fn advance_target(
    w: &mut WeaponState,
    world: &EntityWorld,
    armies: Option<&Armies>,
    intel: Option<&IntelGrids>,
    ordered: &std::collections::BTreeMap<EntityId, OrderedTarget>,
    projectiles: &[ProjectileView],
    pgrid: &ProjectileGrid,
    tick: u64,
    water: Option<Fx>,
    filters: &SearchFilters,
    terrain: Option<&Terrain>,
    cells: &ArmyCells,
    buf: &mut Vec<EntityId>,
) -> [Option<WeaponEventKind>; MAX_EVENTS] {
    let mut events = [None; MAX_EVENTS];
    // Events in the order they happen this tick.
    fn push(events: &mut [Option<WeaponEventKind>; MAX_EVENTS], kind: WeaponEventKind) {
        if let Some(slot) = events.iter_mut().find(|e| e.is_none()) {
            *slot = Some(kind);
        }
    }
    let Some(unit) = world.get(w.unit).filter(|u| !u.destroyed && u.fraction_complete >= Fx::ONE) else {
        return events;
    };
    let Some(data) = unit.unit.as_deref() else { return events };
    w.fire_clock = w.fire_clock.saturating_sub(1);
    // Killed units (dying, sinking, falling) hold fire: FAF's `OnKilled`
    // leaves the weapons enabled, so without this a dying unit shot until
    // its death animation ended. Death weapons fire through `FireWeapon`.
    if unit.cold.killed || data.stunned_until > tick {
        if matches!(w.target, Some(WeaponTarget::Entity(_))) {
            w.target = None;
            push(&mut events, WeaponEventKind::LostTarget);
        }
        // Its turret stays where it is.
        if std::mem::take(&mut w.tracking) {
            push(&mut events, WeaponEventKind::StopTracking);
        }
        w.on_target = false;
        w.firing_solution = None;
        return events;
    }
    // A disabled weapon (`SetEnabled(false)`) neither searches nor fires,
    // but keeps its target and its aim follows it; its reload runs on
    // (moho's target task and fire task return early, MohoEngine.dll
    // 0x101c5e40, 0x102afd20; FAF probe probe_aimtiming: a tank keeps its
    // target and turns after it as it moves).
    let enabled = w.enabled;
    // A stop order emptied its target since the last step (moho's
    // `SetTarget(empty)`, so `OnLostTarget`: a continuous beam goes off).
    if std::mem::take(&mut w.stopped) && w.target.is_none() {
        push(&mut events, WeaponEventKind::LostTarget);
    }
    // The stun ended this tick: the weapon fires at once on the target the
    // stun took from it (`probe_re3_wpn_a` `stun.*`: real shots land on the
    // tick `IsStunned` turns false).
    let stun_ended = tick > 0 && data.stunned_until == tick;
    // Whether this update gave the weapon a new target: it fires on it from
    // the next update at the earliest (FAF probe probe_firsttick).
    let mut took_target = false;
    // The aim's pivot: where leads and bomb drops are worked out from.
    let origin = unit.bone_world_position(w.aim_bone);
    // Ranges are measured from the unit's position, not the turret: moho's
    // range test (MohoEngine.dll 0x102b19bd) and target search (0x101c4d06)
    // both take the unit's own position, so a battleship's forward turret
    // reaches no further forward than its rear one.
    let at = unit.position();
    // Arcs are measured in the aim bone's rest frame (the aim itself in its
    // posed one, below).
    let frame = unit.bone_world_rotation(w.aim_bone);
    let army = unit.army;
    let hostile = |other: Option<u32>| hostile_to(army, other, armies);
    // Blueprint target restrictions.
    let allowed = |cat: Option<u32>| restrictions_allow(&w.only_allow, &w.disallow, cat);
    let water_targets = (w.above_water_targets_only, w.below_water_targets_only);
    // A target it may take, leaving intel aside. `ordered`: a target an attack
    // order names. `SetDoNotTarget` keeps a unit out of target searches only:
    // an attack order on it keeps firing (dev/probes probe_unit_orders O5).
    // A prop (a tree, a rock) only as an attack order's target, by a weapon
    // that fires at the ground there: the real game's tanks ordered onto a
    // tree fire at it, their weapon's target the tree (FAF probe
    // probe_rf_combat lane B: 94 shots in 100 s).
    let takes_prop = |e: &crate::engine::sim::entity::Entity| {
        let layer = if water.is_some_and(|l| l > e.position().y) { LayerMask::WATER } else { LayerMask::LAND };
        e.kind == EntityKind::Prop && !e.destroyed && !w.targets_projectiles && !w.cannot_attack_ground && w.fire_target_layers.intersects(layer)
    };
    let takes_as = |e: &crate::engine::sim::entity::Entity, ordered: bool| {
        (ordered && takes_prop(e))
            || e.kind == EntityKind::Unit
            && !w.targets_projectiles
            && !e.destroyed
            // Killed (dying, crashing): no longer a target (FAF turns its
            // collisions off, so shots would pass through it).
            && !e.cold.killed
            && hostile(e.army)
            && allowed(e.category_index)
            && e.unit.as_deref().is_some_and(|d| {
                (ordered || !d.do_not_target)
                    && w.fire_target_layers.contains(d.layer.mask())
                    && seabed_target_ok(water_targets, e, d, water)
            })
    };
    let takes = |e: &crate::engine::sim::entity::Entity| takes_as(e, true);
    // One it may take from a search: its army must detect it too. An attack
    // order's target needs no intel (`probe_firsttick`: a target ordered at
    // tick 0 is taken at beat 2, before the army's first sighting at 11;
    // `probe_re_wpn` `air.wpn`: a uel0205 ordered onto a gunship 24 away,
    // beyond its vision of 20 and with nothing else of its army near, fires
    // within a second).
    let targetable = |e: &crate::engine::sim::entity::Entity| {
        takes_as(e, false)
            && match (intel, army) {
                (Some(g), Some(a)) => g.detect(a, e).any(),
                _ => true,
            }
    };

    // The turret's turning limits (whether it turns all the way round).
    let test = match w.arc {
        Some(a) => {
            let key = (a.min_heading, a.max_heading);
            match w.heading_test {
                Some((k, t)) if k == key => t,
                _ => {
                    let t = HeadingTest::new(a.min_heading, a.max_heading);
                    w.heading_test = Some((key, t));
                    t
                }
            }
        }
        None => HeadingTest::All,
    };
    // Which targets a search or a kept target may be (moho's target search,
    // MohoEngine.dll 0x101c4ca0): in range, or beyond `MaxRadius` out to the
    // tracking radius; too close or outside the heading arc only for a
    // mobile unit's `SlavedToBody` or `AutoInitiateAttackCommand` weapon
    // (the unit turns or closes to it, 0x101c502e); for an `AI.NeedUnpack`
    // unit only in range (0x101c5072). Nothing tests the turret's turning
    // limits: a turret holds at its limit, never on target, and the search
    // keeps it to targets near its barrel.
    // The blueprint's heading arc (`HeadingArcCenter` / `HeadingArcRange`):
    // the bearing from the weapon, off the body's heading (moho's range
    // test, 0x102b1b38).
    // ([`WeaponState::range_code`]'s test, with the arc kept between ticks.)
    let heading_arc = match w.heading_arc {
        None => HeadingTest::All,
        Some(_) => {
            let body_heading = unit.orientation.heading();
            match w.heading_arc_test {
                Some((h, t)) if h == body_heading => t,
                _ => {
                    let t = w.heading_arc_at(body_heading);
                    w.heading_arc_test = Some((body_heading, t));
                    t
                }
            }
        }
    };
    let (max2, min2) = (w.max_radius.saturating_mul(w.max_radius), w.min_radius.saturating_mul(w.min_radius));
    let height = w.max_height_diff.map(|limit| (unit.position().y, limit));
    let arc_origin = w.arc_origin(unit);
    let range_at = |p: FxVec3, d: Fx| range_test(max2, min2, height, heading_arc, arc_origin, p, d);
    let range_of = |p: FxVec3| range_at(p, dist2_xz(p, at));
    let turns_to = (w.slaved_to_body || w.auto_initiate) && data.motion_params.kind != crate::engine::sim::movement::MotionKind::None;
    let need_unpack = w.need_unpack;
    let accepts = |r: Reach| match r {
        Reach::InRange => true,
        _ if need_unpack => false,
        Reach::BeyondMaxRadius => true,
        Reach::TooClose | Reach::OutsideArc => turns_to,
    };

    // A projectile it may shoot at (anti-missile / anti-torpedo weapons).
    let projectile_ok = |v: &ProjectileView| hostile(v.army) && allowed(v.category);
    let view_of = |id: EntityId| projectiles.binary_search_by_key(&id, |v| v.id).ok().map(|i| &projectiles[i]);

    // An attack order resets every weapon's target once the attacker is in
    // range of it: the attack task (`CUnitAttackTargetTask`, MohoEngine.dll
    // 0x101df700) calls the attacker's `SetDesiredTarget` (vtable +0x20,
    // 0x101c4840) only then (state 3, 0x101dfba5..0x101dfc03; `in_range` is
    // [`Weapons::in_attack_range`]). It stores the order's target and calls
    // `SetTarget(empty)` on each weapon (0x101c48b8, so `OnLostTarget`); a
    // `NeedPrep` weapon (blueprint +0x11b, 0x101c48f1) then hears
    // `OnGotTarget` (0x101c4918) when the target is a point or a live
    // entity (0x101cf640), its own target still empty: FAF's idle state
    // readies the weapon (unpacks it). The target task takes the desired
    // target on its next run, ahead of any search (0x101c60e3), so on this
    // update the weapon has no target and doesn't look for one. Real game
    // (`probe_q_needprep`, `probe_q_needprep2`, `probe_q_needprep3`): ships
    // ordered onto a ship 140 away keep shooting what they had on the way;
    // the reset and the prep come on the tick the order's target is within
    // range (xes0307: 79.9 of 80), the target is taken the tick after and
    // fired on the tick after that; ordered in range, the reset is the tick
    // after the order (`probe_misc` AT: ordered at 30, no target at 31, the
    // new one at 32). Silo launches aren't attack orders. `order_seen` is
    // the desired target: it stays set while the order lasts, in range or
    // not.
    let order = ordered.get(&w.unit).filter(|o| o.silo.is_none());
    let seen = w.order_seen.filter(|s| order.is_some_and(|o| o.target == *s));
    let desired = order.filter(|o| o.in_range || seen.is_some()).map(|o| o.target);
    let order_reset = desired.is_some() && seen.is_none();
    w.order_seen = desired;
    if order_reset {
        // The same reset as [`reset_to_desired`] (inline: the closures above
        // borrow parts of `w`). A target an earlier order forced halts fire
        // first, as when an order re-points (below).
        if w.target_from_order && w.target.is_some() {
            push(&mut events, WeaponEventKind::HaltFire);
        }
        if w.target.take().is_some() {
            w.target_from_order = false;
            w.check_countdown = 0;
            push(&mut events, WeaponEventKind::LostTarget);
        }
        let valid = match desired {
            Some(WeaponTarget::Entity(id)) => world.get(id).is_some_and(|e| !e.destroyed),
            Some(WeaponTarget::Ground(_)) => true,
            None => false,
        };
        if w.need_prep && valid {
            push(&mut events, WeaponEventKind::Prep);
        }
    }

    // The primary weapon's target, while it's still a live unit (moho's
    // target task checks these first, MohoEngine.dll 0x101c600a..0x101c60de).
    let primary = w.primary_target.filter(|&t| world.get(t).is_some_and(|e| e.kind == EntityKind::Unit && !e.destroyed && !e.cold.killed));
    // `StopOnPrimaryWeaponBusy`: idle while the primary has a target.
    if enabled && w.stop_on_primary_busy && primary.is_some() {
        if w.target.take().is_some() {
            w.target_from_order = false;
            push(&mut events, WeaponEventKind::LostTarget);
        }
        w.on_target = false;
        w.firing_solution = None;
        w.idle_ticks = w.idle_ticks.saturating_add(1);
        return events;
    }
    // `PrefersPrimaryWeaponTarget`: the primary's target, when it's in this
    // weapon's range, without a search of its own (or its order's target).
    // Range is tested at the target point here (moho's target task,
    // MohoEngine.dll 0x101c60b6: `GetTargetPoint`, unlike the fire task).
    let from_primary = primary.filter(|&t| enabled && !order_reset && w.prefers_primary_target && world.get(t).is_some_and(|e| targetable(e) && range_of(target_point_of(w, e)) == Reach::InRange));
    if let Some(t) = from_primary
        && w.target != Some(WeaponTarget::Entity(t)) {
        if w.target.is_some() {
            push(&mut events, WeaponEventKind::LostTarget);
        }
        w.target = Some(WeaponTarget::Entity(t));
        w.target_from_order = false;
        w.fired_at_target = false;
        took_target = true;
        push(&mut events, WeaponEventKind::GotTarget);
    }

    // Keep or drop the current target.
    if let Some(WeaponTarget::Entity(t)) = w.target.filter(|_| from_primary.is_none()) {
        let reach = w.max_radius.saturating_mul(w.tracking_radius.max(Fx::ONE));
        let flies_to = w.target_from_order && data.motion_params.kind == crate::engine::sim::movement::MotionKind::Air;
        let keep = if !enabled {
            // Only a target that's gone is dropped.
            if w.targets_projectiles { view_of(t).is_some() } else { world.get(t).is_some_and(|e| !e.destroyed) }
        } else if w.targets_projectiles {
            view_of(t).is_some_and(|v| {
                let d = dist2_xz(v.position, at);
                projectile_ok(v) && d <= reach.saturating_mul(reach) && accepts(range_at(v.position, d))
            })
        } else {
            world.get(t).is_some_and(|e| {
                let d = dist2_xz(e.position(), at);
                (if w.target_from_order { takes(e) } else { targetable(e) }) && (flies_to || d <= reach.saturating_mul(reach)) && (w.target_from_order || accepts(range_at(e.position(), d)))
            })
        };
        if !keep {
            w.target = None;
            w.check_countdown = 0;
            push(&mut events, WeaponEventKind::LostTarget);
        }
    }

    // An attack order points the weapon at its target once it's the desired
    // target (above; taken from the update after it's set) and in the
    // weapon's reach; until then the weapon engages whatever is near. When
    // the order stops forcing a target, that target is dropped.
    // An aircraft's weapon takes it at any distance: the target task skips
    // its range test for a unit with an `Air` blueprint block (+0x368,
    // MohoEngine.dll 0x101c61d3), so a fighter turning back at its target
    // keeps it however far it overshot.
    let any_distance = data.motion_params.kind == crate::engine::sim::movement::MotionKind::Air;
    let reach = w.max_radius.saturating_mul(w.tracking_radius.max(Fx::ONE));
    let reaches = |p: FxVec3| any_distance || dist2_xz(p, at) <= reach.saturating_mul(reach);
    let order = ordered.get(&w.unit);
    let overcharging = order.is_some_and(|o| o.overcharge == Some(w.index));
    let is_desired = |o: &OrderedTarget| o.silo.is_some() || w.order_seen == Some(o.target);
    let forced = order.filter(|o| enabled && !order_reset && is_desired(o) && o.overcharge.map_or(o.silo == w.silo, |i| i == w.index) && from_primary.is_none()).map(|o| o.target).filter(|t| match *t {
        WeaponTarget::Entity(id) => world.get(id).is_some_and(|e| takes(e) && reaches(e.position())),
        WeaponTarget::Ground(p) => !w.cannot_attack_ground && reaches(p),
    });
    if enabled && w.target_from_order && w.target.is_some() && forced != w.target && from_primary.is_none() {
        if forced.is_some() {
            push(&mut events, WeaponEventKind::HaltFire);
        }
        w.target = None;
        w.target_from_order = false;
        w.check_countdown = 0;
        push(&mut events, WeaponEventKind::LostTarget);
    }
    if let Some(f) = forced
        && w.target != Some(f) {
        let had = w.target.is_some();
        w.target = Some(f);
        w.target_from_order = true;
        w.fired_at_target = false;
        took_target = true;
        if had {
            push(&mut events, WeaponEventKind::LostTarget);
        }
        // After giving a target up on a miss, the next one is no news.
        if !w.retarget.as_deref_mut().is_some_and(|m| std::mem::take(&mut m.dropped_on_miss)) {
            push(&mut events, WeaponEventKind::GotTarget);
        }
    } else if forced.is_some() {
        // One it found itself before it was the order's: the order's now.
        w.target_from_order = true;
    }

    // Search (moho's, MohoEngine.dll 0x101c4ca0): the first priority class
    // with a candidate wins; within it the best range code (in range, too
    // close, outside the arc, beyond `MaxRadius`), then the current target,
    // else the best score, ties to the lowest id. Moho's loop
    // (0x101c5185..0x101c5236) is order-dependent: a candidate whose range
    // code is worse than the best so far never replaces it, whatever its
    // priority, and at equal priority the current target, once best, isn't
    // replaced. Ranking the range code before the current target is the
    // deterministic reading: a tracked target out of range gives way to one
    // in range (as moho's does when that one comes first). Turreted and body-slaved weapons score
    // by the angle off the barrel as it points now (the target nearest its
    // line), others by distance; a candidate out of range scores 4 worse
    // (x4 on distance), unless the weapon starts attacks of its own.
    // Manual-fire weapons (missile silos) only shoot what they're ordered to.
    // `AlwaysRecheckTarget` weapons search with a target too (not one their
    // order forces, nor the primary weapon's); finding nothing, they keep
    // it. (FAF's blueprint pass turns it off for anti-missile weapons.)
    // A script's ground point (`SetTargetGround`, not an attack order's)
    // lasts only until the weapon's next target scan, which puts an enemy
    // back or leaves it with no target (`probe_re3_wpn_c`: a point set at
    // T40 is gone at T42 and never fired on). A point the script set again
    // since the last update survives the scan: re-set every tick, it's
    // fired on at every reload (`ueb2101` every 3 ticks through scans every
    // 4), as FAF's carpet bomb does before every bomb. Dropped quietly:
    // setting it ran no `OnLostTarget` for the target it replaced either.
    // While its unit is attacking, an `AutoInitiateAttackCommand` weapon
    // doesn't search at all: its target task returns first (MohoEngine.dll
    // 0x101c6283..0x101c62b2, unit state 3 and not 0x101c5da0). So a
    // fighter on patrol shoots nothing between a kill and the attack on its
    // next target (`probe_air_fights`: 7 ticks after 39 of 41 kills).
    let attacking = w.auto_initiate
        && ordered.get(&w.unit).is_some_and(|o| o.silo.is_none() && o.overcharge.is_none() && match o.target {
            WeaponTarget::Entity(t) => world.get(t).is_some_and(|e| !e.destroyed && !e.cold.killed),
            WeaponTarget::Ground(_) => true,
        });
    let ground_set = std::mem::take(&mut w.ground_set);
    if enabled && !order_reset && !w.target_from_order && !w.manual_fire && matches!(w.target, Some(WeaponTarget::Ground(_))) {
        if w.check_countdown > 0 {
            w.check_countdown -= 1;
        } else if !ground_set {
            w.target = None;
        }
    }
    let rechecks = w.always_recheck && !w.target_from_order && from_primary.is_none() && !w.targets_projectiles && matches!(w.target, Some(WeaponTarget::Entity(_)));
    // Hold fire (the unit's fire state 1): no search, and the target task
    // drops the weapon's target (MohoEngine.dll 0x101c6324: with no attack
    // order's target it sets an empty target, 0x101c65ec -> `SetTarget`
    // 0x102b1d90, so `OnLostTarget` runs). A weapon without
    // `AlwaysRecheckTarget` keeps a target still in range (it returns before
    // that, 0x101c62d6..0x101c6319). Ordered targets are kept, so attack
    // orders still engage. The search countdown still runs out, so the
    // search comes the tick hold fire ends.
    let holding_fire = data.fire_state == 1;
    if enabled && holding_fire && !w.target_from_order && from_primary.is_none() && !w.manual_fire && !w.targets_projectiles && (w.check_countdown == 0 || !w.always_recheck)
        && let Some(WeaponTarget::Entity(t)) = w.target {
        let keeps = !w.always_recheck && world.get(t).is_some_and(|e| range_of(e.position()) == Reach::InRange);
        if !keeps {
            w.target = None;
            push(&mut events, WeaponEventKind::LostTarget);
        }
    }
    // A counted weapon with an empty silo doesn't search (moho's projectile
    // search returns at once, 0x102b13b0), so it claims nothing.
    let loaded = match w.silo {
        Some(SiloKind::Nuke) => data.nuke_ammo > 0,
        Some(SiloKind::Tactical) => data.tactical_ammo > 0,
        None => true,
    };
    if enabled && !order_reset && w.target.is_none() && !w.manual_fire && w.targets_projectiles && !holding_fire && loaded {
        // Projectiles move fast: searched every tick, nearest first (ties to
        // the lowest id). One with its `DesiredShooterCap` of units on it
        // already is passed over ([`claims`]).
        let _search = crate::prof_span!("weapons search projectiles");
        // Only the cells the weapon's range reaches ([`ProjectileGrid`]).
        // The range test first: it passes over the many far off without an
        // alliance lookup (both pure: the same result).
        let best = pgrid
            .nearest(projectiles, at, w.max_radius, |v| v.shooters < v.shooter_cap && range_of(v.position) == Reach::InRange && projectile_ok(v));
        if let Some(v) = best {
            w.target = Some(WeaponTarget::Entity(v.id));
            w.fired_at_target = false;
            took_target = true;
            push(&mut events, WeaponEventKind::GotTarget);
        }
    } else if enabled && !order_reset && !attacking && (w.target.is_none() || rechecks) && !w.manual_fire && !w.targets_projectiles {
        // An `AI.NeedUnpack` unit doesn't search while it moves, loads onto
        // or waits for a transport: its target task returns at once and
        // waits out its interval again (MohoEngine.dll 0x101c5f01..0x101c5f38,
        // unit states 2, 8, 7).
        static PACKED: std::sync::LazyLock<[u32; 3]> = std::sync::LazyLock::new(|| {
            ["Moving", "TransportLoading", "WaitingForTransport"].map(|s| crate::engine::sim::unit_state::UnitStates::index(s).expect("state"))
        });
        if w.check_countdown == 0 && need_unpack && PACKED.iter().any(|&s| data.states.contains(s)) {
            w.check_countdown = w.target_check_ticks.max(1) - 1;
        } else if w.check_countdown == 0 && !holding_fire {
            // Searches every `target_check_ticks` (a 0.5 s check: ticks 4, 9,
            // 14..., dev/probes probe_sight in FAF).
            w.check_countdown = w.target_check_ticks.max(1) - 1;
            let _search = crate::prof_span!("weapons search units");
            // A moving shooter forgets the targets it gave up on (moho's
            // target task, MohoEngine.dll 0x101c5faf); the rest are passed
            // over (0x101c4f2e).
            if let Some(m) = w.retarget.as_deref_mut().filter(|m| !m.ignored.is_empty() && moving(unit)) {
                m.ignored.clear();
            }
            let ignored: &[(EntityId, i32)] = w.retarget.as_deref().map_or(&[], |m| &m.ignored);
            // No priorities, no candidates: moho's search loops over the
            // weapon's priority classes (+0x150) per candidate and passes a
            // candidate over when there are none (MohoEngine.dll 0x101c5178),
            // so a weapon whose blueprint has no `TargetPriorities` (FAF's
            // `SetWeaponPriorities` sets none) only takes targets it's given:
            // the Fire Beetle's ExplosionRadiusRingDummyWeapon (FAF before 3841), the air
            // transports' GuidanceSystem.
            let rank = |e: &crate::engine::sim::entity::Entity| -> usize {
                w.priorities.iter().position(|p| e.category_index.is_some_and(|c| p.contains(c))).unwrap_or(usize::MAX)
            };
            // Out to the tracking radius (the target task, 0x101c5e40).
            let r = w.max_radius.saturating_mul(w.tracking_radius.max(Fx::ONE));
            let r2 = r.saturating_mul(r);
            // The barrel's line: the weapon bone's z axis as posed
            // (0x102b10d0); a weapon with no turret, along its bone.
            let barrel = (w.turreted || w.slaved_to_body).then(|| match w.arc {
                Some(_) => w.barrel_direction(w.frame(unit)),
                None => frame.rotate(FxVec3 { x: Fx::ZERO, y: Fx::ZERO, z: Fx::ONE }),
            });
            let shooter = unit.position();
            let penalised = !w.auto_initiate;
            let current = match w.target {
                Some(WeaponTarget::Entity(t)) => Some(t),
                _ => None,
            };
            // A candidate's key ([`SearchKey`]; the least wins) when it's in
            // the search radius, a class the weapon takes and a range it
            // accepts, and its key is less than `beat` (the in-range,
            // unpenalised key of its class bounds it: one that can't win
            // skips the range test).
            let key = |id: EntityId, beat: Option<SearchKey>| -> Option<(SearchKey, &crate::engine::sim::entity::Entity)> {
                let e = world.get(id)?;
                let p = e.position();
                let d = dist2_xz(p, at);
                if d > r2 {
                    return None;
                }
                let class = rank(e);
                if class == usize::MAX {
                    return None;
                }
                // A candidate the army has never seen (a radar or sonar
                // contact only) has no priority class: it ranks below every
                // identified one (moho counts the class only when the blip's
                // `IsSeenEver` holds, MohoEngine.dll 0x101c5152 ->
                // 0x10169500, 0x101c51c6).
                let identified = || match (intel, army) {
                    (Some(g), Some(a)) => g.ever_seen(a, id) || g.detect(a, e).eyes(),
                    _ => true,
                };
                let score = match barrel {
                    // dot(unit -> candidate reversed, barrel): -1 dead ahead.
                    Some(b) => {
                        let to = shooter - p;
                        let length = to.length();
                        if length > Fx::ZERO { (to.x * b.x + to.y * b.y + to.z * b.z) / length } else { Fx::ZERO }
                    }
                    None => d,
                };
                let bound = (class, Reach::InRange, current != Some(id), score, id);
                if beat.is_some_and(|b| bound >= b) {
                    return None;
                }
                let range = range_at(p, d);
                if !accepts(range) {
                    return None;
                }
                let class = if identified() { class } else { w.priorities.len() };
                let score = match (range != Reach::InRange && penalised, barrel) {
                    (false, _) => score,
                    (true, Some(_)) => score + SEARCH_PENALTY,
                    (true, None) => score.saturating_mul(SEARCH_PENALTY),
                };
                let k = (class, range, current != Some(id), score, id);
                beat.is_none_or(|b| k < b).then_some((k, e))
            };
            let passes = |id: EntityId, e: &crate::engine::sim::entity::Entity| {
                !ignored.iter().any(|&(i, _)| i == id) && e.unit.as_deref().is_some_and(|d| filters.allow(e, d.layer)) && targetable(e)
            };
            let (x0, z0, x1, z1) = (at.x - r, at.z - r, at.x + r, at.z + r);
            // The least key over the grid's candidates, streamed: one no
            // better than the best so far is passed over before the costly
            // checks (targetable, intel), which can't change the least.
            let mut best: Option<SearchKey> = None;
            // Only a hostile unit passes (`targetable`): with none in the
            // box's cells the walk finds nothing, and a candidate of an army
            // that isn't an enemy is passed over first.
            let enemies = cells.enemies_in(world, army, (x0, z0, x1, z1), buf);
            let enemy = |e: &crate::engine::sim::entity::Entity| match (enemies, e.army) {
                (None, _) => true,
                (Some(m), Some(b)) => b < 64 && m & (1 << b) != 0,
                (Some(_), None) => false,
            };
            if !w.priorities.is_empty() && enemies != Some(0) {
                world.for_each_unit_candidate(x0, z0, x1, z1, |id| {
                    if !world.get(id).is_some_and(enemy) {
                        return;
                    }
                    let Some((k, e)) = key(id, best) else { return };
                    if passes(id, e) {
                        best = Some(k);
                    }
                });
            }
            // The best the terrain doesn't block (moho tests every candidate,
            // MohoEngine.dll 0x101c5058; ours the best, and only when that's
            // blocked the rest, best first). Aircraft are never blocked.
            let from = unit.position() + FxVec3 { x: Fx::ZERO, y: w.blockage_rise, z: Fx::ZERO };
            let lift = FxVec3 { x: Fx::ZERO, y: Fx::from_num(0.25), z: Fx::ZERO };
            let terrain = terrain.filter(|_| data.layer != crate::engine::sim::layer::Layer::Air);
            let clear = |id: EntityId| terrain.is_none_or(|t| world.get(id).is_none_or(|e| !t.blocks_fire(from, e.position() + lift, w.fire_arc)));
            if best.is_some_and(|(.., id)| !clear(id)) {
                buf.clear();
                world.for_each_unit_candidate(x0, z0, x1, z1, |id| buf.push(id));
                let mut ranked: Vec<_> = buf.iter().filter_map(|&id| key(id, None).filter(|&(_, e)| passes(id, e)).map(|(k, _)| k)).collect();
                ranked.sort_unstable();
                best = ranked.into_iter().skip(1).find(|&(.., id)| clear(id));
            }
            if let Some((.., id)) = best.filter(|&(.., id)| w.target != Some(WeaponTarget::Entity(id))) {
                if w.target.is_some() {
                    w.fired_at_target = false;
                    push(&mut events, WeaponEventKind::LostTarget);
                }
                w.target = Some(WeaponTarget::Entity(id));
                took_target = true;
                // Lost and re-acquired in one tick: both events, in order.
                // After giving a target up on a miss, the next is no news.
                if !w.retarget.as_deref_mut().is_some_and(|m| std::mem::take(&mut m.dropped_on_miss)) {
                    push(&mut events, WeaponEventKind::GotTarget);
                }
            }
        } else if w.check_countdown > 0 {
            w.check_countdown -= 1;
        }
    }

    // Aim: at the target point (a target bone, else the collision centre).
    let target_pos = match w.target {
        Some(WeaponTarget::Entity(t)) if w.targets_projectiles => view_of(t).map(|v| v.position),
        Some(WeaponTarget::Entity(t)) => world.get(t).map(|e| {
            if w.target_point.is_none_or(|(id, _)| id != t) {
                w.target_point = Some((t, pick_target_point(w, e, water, tick)));
            }
            match w.target_point {
                Some((_, Some(bone))) => e.bone_world_position(Some(bone)),
                _ => aim_point(e),
            }
        }),
        Some(WeaponTarget::Ground(p)) => Some(p),
        None => None,
    };
    // Range is tested at the target's own position, not its target point
    // and before any lead (moho's fire task range test, MohoEngine.dll
    // 0x102b1be0, calls 0x101cf6c0 with bl = 1: a unit's position, a
    // blip's): a slow anti-torpedo charge led onto a fast torpedo aims well
    // past the ship, which kept it out of range.
    let target_at = match w.target {
        Some(WeaponTarget::Entity(t)) if w.targets_projectiles => view_of(t).map(|v| v.position),
        Some(WeaponTarget::Entity(t)) => world.get(t).map(|e| e.position()),
        Some(WeaponTarget::Ground(p)) => Some(p),
        None => None,
    };
    // Launch speed: reduced up close (`MuzzleVelocityReduceDistance`).
    // Moho's solution measures the horizontal distance from its start, the
    // muzzle, to the target point, before leading (MohoEngine.dll
    // 0x1021b60f..0x1021b67e); ours from the yaw bone for now: the shell's
    // own launch speed (`api::weapon`, the 3D distance from the muzzle to
    // the collision centre) isn't traced in moho, and moving only the aim
    // to the muzzle made the UEF mobile heavy artillery shoot 4 long
    // (audit 236@180).
    let speed = match target_pos {
        Some(tp) if w.muzzle_velocity_reduce_distance > Fx::ZERO => w.muzzle_velocity_at(sqrt(dist2_xz(tp, origin))),
        _ => w.muzzle_velocity,
    };
    // Moving unit targets are led (`LeadTarget`): aim where the target will
    // be when the shot arrives.
    let target_pos = match (w.target, target_pos) {
        (Some(WeaponTarget::Entity(t)), Some(tp)) if w.lead_target && !w.targets_projectiles && w.silo.is_none() && w.bomb_drop.is_none() => {
            match world.get(t).map(crate::engine::sim::movement::velocity) {
                Some(v) if v != FxVec3::default() => {
                    let (trajectory, lead_speed) = match w.lead_speed {
                        Some(s) => (Trajectory::Direct, s),
                        None => (w.trajectory, speed),
                    };
                    Some(lead_point(trajectory, origin, tp, v, lead_speed))
                }
                _ => Some(tp),
            }
        }
        // Projectile targets are led: where it will be when the shot
        // arrives (flight time from the distance at muzzle velocity, twice
        // refined).
        (Some(WeaponTarget::Entity(t)), Some(tp)) if w.targets_projectiles => {
            let mut at = tp;
            if let Some(v) = view_of(t).filter(|_| w.muzzle_velocity > Fx::ZERO) {
                for _ in 0..2 {
                    let time = (at - origin).length() / w.muzzle_velocity;
                    at = v.position + v.velocity * time;
                }
            }
            Some(at)
        }
        // Bombers with `PredictAheadForBombDrop` aim at where a unit will be
        // that many seconds on (the weapon's bomb check, MohoEngine.dll
        // 0x102b0d7d; moho steps the target's motion tick by tick, turning
        // its velocity by its yaw rate, 0x10216a90; ours goes straight on).
        // Horizontally: the height stays.
        (Some(WeaponTarget::Entity(t)), Some(tp)) if w.bomb_drop.is_some() && data.motion_params.air.predict_ahead_for_bomb_drop > Fx::ZERO => {
            let ahead = data.motion_params.air.predict_ahead_for_bomb_drop;
            match world.get(t).filter(|e| e.unit.is_some()).map(crate::engine::sim::movement::velocity) {
                Some(v) => Some(FxVec3 { x: tp.x + v.x * ahead, y: tp.y, z: tp.z + v.z * ahead }),
                None => Some(tp),
            }
        }
        (_, tp) => tp,
    };
    // A frozen aim leaves the weapon's on-target state as it was: FAF's
    // tank with its aim `Disable`d shoots on at the target it last faced.
    let activity = w.aim_activity;
    let heading_before = w.aim_heading;
    if activity != AimActivity::Frozen {
        w.on_target = false;
        w.firing_solution = None;
    }
    if target_pos.is_some() && activity == AimActivity::Active {
        w.idle_ticks = 0;
    } else {
        w.idle_ticks = w.idle_ticks.saturating_add(1);
    }
    let idle_long = w.idle_ticks > w.reset_pose_ticks.unwrap_or(w.target_check_ticks).max(1);
    if activity == AimActivity::Frozen {
        // Angles held (moho's aim update returns before turning,
        // MohoEngine.dll 0x1021a86d).
    } else if activity == AimActivity::Straightening {
        // Back to straight ahead after the reset time, as with no target
        // (0x1021a949).
        if let Some(arc) = w.arc.filter(|_| idle_long) {
            return_to_rest(w, arc);
        }
    } else if w.silo.is_some() && target_pos.is_some() {
        // Silo missiles launch upward and steer themselves: any target in
        // reach will do, with no aiming.
        w.on_target = true;
    } else if let Some(tp) = target_pos {
        // The solution as moho takes it (MohoEngine.dll 0x1021b320,
        // 0x1021a420): from the muzzle as posed at the aim's current angles
        // (FAF's uel0201 settles at 1.55 on a target to its side, as this
        // gives; from its rest muzzle it would be 1.60, probe_aimtiming), in
        // the yaw bone's frame as the manipulators before the aim leave it.
        // A muzzle off its pivot (an ACU's gun arm) converges only roughly,
        // as in moho.
        // The solution is a world direction, its ballistic pitch solved
        // against world up (moho keeps it as a vector, weapon +0x178), then
        // taken into the aim frame: the Seraphim T2 artillery's turret bone
        // is modelled tilted 60 degrees, and solved in its own frame every
        // shell fell 40-50 short.
        let aim_frame = if w.aim_frame.is_some() { w.frame(unit) } else { frame };
        let to = tp - w.muzzle_posed.or(w.aim_muzzle).unwrap_or(origin);
        let horizontal = sqrt(to.x.saturating_mul(to.x).saturating_add(to.z.saturating_mul(to.z)));
        let world_pitch = solve_pitch(w.trajectory, speed, horizontal.max(Fx::from_num(0.1)), to.y);
        let (heading, pitch) = if aim_frame.x == Fx::ZERO && aim_frame.z == Fx::ZERO {
            // A frame that only yaws (level ground, an upright bone): up is
            // world up, so the world pitch stands as it is.
            let local = aim_frame.conjugate().rotate(to);
            (atan2(local.x, local.z), world_pitch)
        } else {
            let solution = world_pitch.map(|p| {
                let (sp, cp) = crate::engine::sim::math::sin_cos(p);
                let level = if horizontal > Fx::ZERO { FxVec3 { x: to.x / horizontal, y: Fx::ZERO, z: to.z / horizontal } } else { FxVec3 { x: Fx::ZERO, y: Fx::ZERO, z: Fx::ONE } };
                aim_frame.conjugate().rotate(FxVec3 { x: level.x * cp, y: sp, z: level.z * cp })
            });
            match solution {
                Some(d) => (atan2(d.x, d.z), Some(atan2(d.y, sqrt(d.x.saturating_mul(d.x).saturating_add(d.z.saturating_mul(d.z)))))),
                None => {
                    let local = aim_frame.conjugate().rotate(to);
                    (atan2(local.x, local.z), None)
                }
            }
        };
        if let Some(threshold) = w.bomb_drop {
            // Released bombs keep the bomber's velocity and fall from its
            // height: t = sqrt(2h / g), landing at origin + v t.
            let h = (origin.y - tp.y).max(Fx::ZERO);
            let g = -crate::engine::sim::projectile::default_gravity();
            let t = sqrt(h.saturating_mul(Fx::from_num(2)) / g);
            let f = unit.orientation.rotate(FxVec3 { x: Fx::ZERO, y: Fx::ZERO, z: Fx::ONE });
            let v = data.motion_state.speed;
            let land = FxVec3 { x: origin.x + f.x * v * t, y: tp.y, z: origin.z + f.z * v * t };
            // Only in an attack run (moho's bomb check, 0x102b0d56: unit
            // state `MakingAttackRun`).
            static RUN: std::sync::LazyLock<u32> = std::sync::LazyLock::new(|| crate::engine::sim::unit_state::UnitStates::index("MakingAttackRun").expect("state"));
            w.on_target = data.states.contains(*RUN) && dist2_xz(land, tp) <= threshold.saturating_mul(threshold);
        } else {
        match (w.arc, pitch) {
            // Out of ballistic range: the aim's solution is invalid and it
            // isn't on target (MohoEngine.dll 0x1021aa47).
            (Some(_), None) => {}
            // No aim (FAF makes aim controllers for `Turreted` weapons
            // only): moho's weapon starts on target (constructor
            // 0x102b0385) and only an aim writes that (0x1021ab6d), so the
            // fire task (0x102afd20) fires whenever its other checks pass,
            // with or without a ballistic solution: the UEF Smart Charge
            // (MuzzleVelocity 5, under gravity: 5.1 of reach) fires at
            // torpedoes 15-30 away.
            (None, pitch) => {
                if let Some(p) = pitch {
                    // From the pitch bone's rest pitch, as the bone turns.
                    let p = w.pitch_goal(heading, p, heading, Fx::ZERO);
                    w.firing_solution = Some((heading, p));
                    w.aim_pitch = p;
                }
                w.aim_heading = heading;
                // Body-slaved or not: what keeps a rack fixed to the hull
                // from firing sideways is the range test's heading arc, not
                // the body's facing (FAF probe probe_q_slaved /
                // probe_q_fatboy: an immobile `ual0111`, `FiringTolerance`
                // 5 and `HeadingArcRange` 60, fires at targets 0 to 50
                // degrees off its nose and not at 60).
                w.on_target = true;
                // A beam fixed to the hull too (the CZAR's, straight down):
                // it switches on for any target in range, however far off
                // its line (FAF probe probe_q_czar: from 20 up, for targets
                // 8 to 28 out, `FiringTolerance` 30), and hits what is
                // under it (`api::beam`).
            }
            (Some(arc), Some(p)) => {
                let dt = Fx::ONE / Fx::from_num(10);
                w.firing_solution = Some((heading, p - w.rest_pitch));
                if matches!(test, HeadingTest::All) {
                    // A turret that turns all the way round takes the short
                    // way (a target crossing behind it doesn't send it back
                    // round the long way).
                    let d = wrap_angle(heading - w.aim_heading);
                    w.aim_heading = wrap_angle(slew(w.aim_heading, w.aim_heading + d, arc.heading_slew * dt));
                } else {
                    let want_h = heading.clamp(arc.min_heading, arc.max_heading);
                    w.aim_heading = slew(w.aim_heading, want_h, arc.heading_slew * dt);
                }
                // The goal in the pitch bone's frame as turned this tick,
                // limits included: moho turns the yaw bone first, then
                // clamps the pitch goal about `TurretPitch` in the pitch
                // bone's own frame (MohoEngine.dll 0x1021a190, 0x1021a5b6).
                let p = w.pitch_goal(heading, p, w.aim_heading, (arc.min_pitch + arc.max_pitch) / 2);
                let want_p = p.clamp(arc.min_pitch, arc.max_pitch);
                w.aim_pitch = slew(w.aim_pitch, want_p, arc.pitch_slew * dt);
                w.on_target = wrap_angle(heading - w.aim_heading).abs() <= w.firing_tolerance
                    && (w.yaw_only_on_target || (p - w.aim_pitch).abs() <= w.firing_tolerance);
            }
        }
        }
    } else if let Some(arc) = w.arc.filter(|_| idle_long) {
        // Nothing to aim at for a while: the turret goes back to rest.
        return_to_rest(w, arc);
    }

    // Whether the turret turned this tick (see `tracking`).
    if w.arc.is_some() {
        let turned = wrap_angle(w.aim_heading - heading_before).abs() > TRACKING_EPSILON;
        if turned != w.tracking {
            w.tracking = turned;
            push(&mut events, if turned { WeaponEventKind::StartTracking } else { WeaponEventKind::StopTracking });
        }
    }

    // Fired on only in range (moho's fire task, MohoEngine.dll 0x102afd20,
    // range-tests every target, ordered ones too): a target kept out to
    // the tracking radius, too close or outside the heading arc is aimed
    // at but not fired on.
    let in_range = target_at.is_some_and(|tp| range_of(tp) == Reach::InRange);
    if w.target.is_some() {
        w.last_target = w.target;
    }
    // Fire: aimed, reloaded, not on hold fire (fire state 1), and not in the
    // update that took the target. In FAF a weapon fires one beat after it
    // takes a target, searched or ordered (probe_firsttick: a tank made at
    // tick 30 takes its target at 31 and fires at 32; an attack ordered at
    // 0 is taken at 2 and fired on at 3). A Fire Beetle made next to an
    // enemy relies on it: its script disables the weapon before it can fire.
    let ammo = match w.silo {
        Some(SiloKind::Nuke) => data.nuke_ammo > 0,
        Some(SiloKind::Tactical) => data.tactical_ammo > 0,
        None => true,
    };
    if w.target.is_none() {
        w.fired_at_target = false;
    }
    let submerged = || water.is_some_and(|level| w.muzzle_posed.map_or(unit.position().y, |m| m.y) < level);
    let water_ok = !(w.above_water_fire_only || w.below_water_fire_only) || (if submerged() { w.below_water_fire_only } else { w.above_water_fire_only });
    // An overcharge order fires its weapon once on target, whatever its
    // reload and the fire state (see `OrderedTarget`).
    let ready = if overcharging && w.target_from_order {
        !w.fired_at_target
    } else {
        w.fire_clock == 0 && data.fire_state != 1 && ammo && !(w.silo.is_some() && w.fired_at_target && !w.targets_projectiles)
    };
    // Not while the unit is `Busy` (moho's `CanFire`, FAF's
    // `engine/Sim/UnitWeapon.lua`): FAF's firing state holds it through a
    // salvo (unless `NotExclusive`) and the ready state clears it, so the
    // next `OnFire` waits for the script to be ready for it instead of
    // landing mid-salvo and being dropped. `probe_wpn_aa_hold`: Aeon T1 AA
    // (`uab2104`, reload 6 ticks, 3 shots 2 ticks apart) fires every 7
    // ticks, every salvo whole; on the reload clock alone every other
    // salvo was lost (-40% damage).
    static BUSY: std::sync::LazyLock<u32> = std::sync::LazyLock::new(|| crate::engine::sim::unit_state::UnitStates::index("Busy").expect("state"));
    let busy = !overcharging && data.states.contains(*BUSY);
    if enabled && (!took_target || stun_ended) && in_range && w.on_target && water_ok && ready && !busy {
        w.fired_at_target = true;
        w.fire_clock = w.reload_ticks();
        push(&mut events, WeaponEventKind::Fire);
    }
    events
}

/// Moves `cur` toward `want` by at most `step`.
/// One tick of the turret turning back to rest, at its turning rates.
fn return_to_rest(w: &mut WeaponState, arc: AimArc) {
    let dt = Fx::ONE / Fx::from_num(10);
    w.aim_heading = wrap_angle(slew(w.aim_heading, w.aim_heading - wrap_angle(w.aim_heading), arc.heading_slew * dt));
    w.aim_pitch = slew(w.aim_pitch, Fx::ZERO, arc.pitch_slew * dt);
}

fn slew(cur: Fx, want: Fx, step: Fx) -> Fx {
    if step <= Fx::ZERO {
        return want; // no slew limit set: snap
    }
    let d = want - cur;
    if d.abs() <= step { want } else if d > Fx::ZERO { cur + step } else { cur - step }
}

/// `a` wrapped to (-pi, pi].
fn wrap_angle(a: Fx) -> Fx {
    let two_pi = Fx::PI * 2;
    let mut a = a % two_pi;
    if a > Fx::PI {
        a -= two_pi;
    } else if a <= -Fx::PI {
        a += two_pi;
    }
    a
}

/// Most refinements of the lead; stops early once the flight time settles
/// within [`LEAD_SETTLED`].
const LEAD_ITERATIONS: usize = 8;
/// One millisecond.
const LEAD_SETTLED: Fx = Fx::from_bits(1 << 22);

/// Where to aim at a target now at `at`, moving at `velocity` (per second),
/// for a shot from `origin` at `speed` along `trajectory`: the point the
/// target reaches by the time the shot gets there. The flight time is
/// refined from the distance to the point it was last aimed at (converges
/// while the target is slower than the shot); out of ballistic reach, the
/// last estimate stands. Moho solves the direct case in closed form and
/// iterates the ballistic one (MohoEngine.dll 0x1021ad40 / 0x1021b010).
pub fn lead_point(trajectory: Trajectory, origin: FxVec3, at: FxVec3, velocity: FxVec3, speed: Fx) -> FxVec3 {
    if speed <= Fx::ZERO {
        return at;
    }
    if trajectory == Trajectory::Direct {
        return lead_direct(origin, at, velocity, speed).unwrap_or(at);
    }
    let mut point = at;
    let mut last = None;
    for _ in 0..LEAD_ITERATIONS {
        let d = point - origin;
        let horizontal = sqrt(d.x.saturating_mul(d.x).saturating_add(d.z.saturating_mul(d.z)));
        let Some(time) = flight_time(trajectory, speed, horizontal, d.y) else { break };
        point = at + velocity * time;
        if last.is_some_and(|l: Fx| (time - l).abs() <= LEAD_SETTLED) {
            break;
        }
        last = Some(time);
    }
    point
}

/// Straight shots in closed form: the earliest t > 0 with
/// |at + v t - origin| = speed t, i.e. (v.v - s²) t² + 2 (d.v) t + d.d = 0
/// (`None`: the target outruns the shot).
fn lead_direct(origin: FxVec3, at: FxVec3, v: FxVec3, speed: Fx) -> Option<FxVec3> {
    let d = at - origin;
    let dot = |a: FxVec3, b: FxVec3| a.x.saturating_mul(b.x).saturating_add(a.y.saturating_mul(b.y)).saturating_add(a.z.saturating_mul(b.z));
    let (dd, dv) = (dot(d, d), dot(d, v));
    let a = dot(v, v).saturating_sub(speed.saturating_mul(speed));
    let time = if a.abs() < Fx::from_bits(1 << 16) {
        // Target as fast as the shot: linear.
        (dv < Fx::ZERO).then(|| dd / (dv * -2))?
    } else {
        let disc = dv.saturating_mul(dv).saturating_sub(a.saturating_mul(dd));
        if disc < Fx::ZERO {
            return None;
        }
        let r = sqrt(disc);
        // Roots (-dv ± r) / a; with a < 0 (shot faster) the positive one
        // is (-dv - r) / a.
        let (t1, t2) = ((-dv - r) / a, (-dv + r) / a);
        match (t1 > Fx::ZERO, t2 > Fx::ZERO) {
            (true, true) => t1.min(t2),
            (true, false) => t1,
            (false, true) => t2,
            (false, false) => return None,
        }
    };
    Some(at + v * time)
}

/// Seconds a shot at `speed` takes to reach a point `x` away horizontally and
/// `y` up (`None`: out of ballistic reach).
fn flight_time(trajectory: Trajectory, speed: Fx, x: Fx, y: Fx) -> Option<Fx> {
    if trajectory == Trajectory::Direct {
        return Some(sqrt(x.saturating_mul(x).saturating_add(y.saturating_mul(y))) / speed);
    }
    let pitch = solve_pitch(trajectory, speed, x, y)?;
    let (_, cos) = crate::engine::sim::math::sin_cos(pitch);
    let horizontal_speed = speed.saturating_mul(cos);
    (horizontal_speed > Fx::from_bits(1 << 24)).then(|| x / horizontal_speed)
}

/// Launch pitch (radians, up positive) to hit a point `x` away horizontally
/// and `y` up. Ballistic arcs solve `y = x tanθ - g x² / (2 v² cos²θ)`;
/// `None` if the point is out of reach.
pub fn solve_pitch(trajectory: Trajectory, v: Fx, x: Fx, y: Fx) -> Option<Fx> {
    if trajectory == Trajectory::Direct || v <= Fx::ZERO {
        return Some(atan2(y, x));
    }
    let g = gravity();
    let v2 = v.saturating_mul(v);
    let disc = v2.saturating_mul(v2).saturating_sub(g.saturating_mul(g.saturating_mul(x).saturating_mul(x).saturating_add(Fx::from_num(2).saturating_mul(y).saturating_mul(v2))));
    if disc < Fx::ZERO {
        return None;
    }
    let root = sqrt(disc);
    let num = if trajectory == Trajectory::LowArc { v2 - root } else { v2 + root };
    Some(atan2(num, g.saturating_mul(x)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The projectile grid's nearest is the full scan's (the least
    /// (distance, id) in range that the filter takes) on random layouts:
    /// clustered and spread, off the grid's span, with huge, zero and
    /// negative radii, and a filter that passes over some.
    #[test]
    fn projectile_grid_matches_scan() {
        use crate::engine::sim::rng::SimRng;
        let mut rng = SimRng::new(11);
        let fx = |rng: &mut SimRng, lo: i64, span: u64| Fx::from_bits(((lo << 32) as i128 + (rng.next_u64() % (span << 32)) as i128) as i64);
        for layout in 0..300 {
            let n = (rng.next_u64() % 400) as usize;
            let (lo, span) = match layout % 4 {
                0 => (0, 64),
                1 => (0, 1024),
                2 => (-3000, 9000),
                _ => (500, 3),
            };
            let mut views: Vec<ProjectileView> = (0..n)
                .map(|i| ProjectileView {
                    id: (i * 3 + (rng.next_u64() % 3) as usize) as EntityId,
                    position: FxVec3 { x: fx(&mut rng, lo, span), y: fx(&mut rng, 0, 50), z: fx(&mut rng, lo, span) },
                    velocity: FxVec3::default(),
                    army: Some((rng.next_u64() % 3) as u32),
                    category: None,
                    shooter_cap: 1,
                    shooters: (rng.next_u64() % 4 == 0) as u32,
                })
                .collect();
            // (Exact ties: some share a position.)
            for i in 1..views.len() {
                if rng.next_u64() % 8 == 0 {
                    views[i].position = views[i - 1].position;
                }
            }
            let mut grid = ProjectileGrid::default();
            grid.build(&views, true);
            for _ in 0..40 {
                let at = FxVec3 { x: fx(&mut rng, lo - 50, span + 100), y: Fx::ZERO, z: fx(&mut rng, lo - 50, span + 100) };
                let radius = match rng.next_u64() % 6 {
                    0 => Fx::ZERO,
                    1 => -Fx::ONE,
                    2 => Fx::MAX,
                    _ => fx(&mut rng, 0, 200),
                };
                let max2 = radius.saturating_mul(radius);
                let army = (rng.next_u64() % 3) as u32;
                let ok = |v: &ProjectileView| v.shooters < v.shooter_cap && dist2_xz(v.position, at) <= max2 && radius >= Fx::ZERO && v.army != Some(army);
                let want = views.iter().filter(|v| ok(v)).map(|v| (dist2_xz(v.position, at), v.id)).min().map(|(_, id)| id);
                assert_eq!(grid.nearest(&views, at, radius, ok).map(|v| v.id), want, "layout {layout}");
            }
        }
    }
    use crate::engine::api::blueprints::BlueprintKind;
    use crate::engine::sim::entity::CollisionShape;
    use crate::engine::sim::layer::Layer;

    #[test]
    fn fire_target_layer_caps_round_trip() {
        for (input, expected) in [
            ("Land|Water", "Land|Water"),
            ("Air", "Air"),
            ("Land|Seabed|Sub|Water|Air|Orbit", "Land|Seabed|Sub|Water|Air|Orbit"),
            ("None", ""),
            ("", ""),
        ] {
            let mask = LayerMask::parse(input);
            assert_eq!(mask.as_mask_str(), expected, "input={input:?}");
            assert_eq!(LayerMask::parse(&mask.as_mask_str()), mask, "re-parse of {input:?}");
        }
    }

    /// The atan2-free arc test agrees with comparing `atan2` headings, away
    /// from the arc's edges (within 0.01 rad either may round either way).
    /// `range_for` (moho's `GetTargetWeapon`): the first enabled weapon
    /// able to hit the target's layer and categories, so a Soul Ripper
    /// engages a land unit at its guns' 30, not its anti-air missiles' 60,
    /// and an anti-air weapon listed first whose layer caps include
    /// land (FAF's often do; `TargetRestrictOnlyAllow = AIR` keeps it off
    /// ground units) doesn't set the range against a tank.
    #[test]
    fn range_for_picks_the_weapon_that_can_hit_the_target() {
        // Category indices (a unit's blueprint): 1 a gunship, 2 a tank.
        let (air, tank) = (Some(1u32), Some(2u32));
        let mut ws = Weapons::default();
        let aa = ws.get_mut(7, 1);
        aa.fire_target_layers = LayerMask::AIR | LayerMask::LAND;
        aa.only_allow = Some(CategorySet::from_indices(3, [1]));
        aa.max_radius = Fx::from_num(60);
        let gun = ws.get_mut(7, 2);
        gun.fire_target_layers = LayerMask::LAND | LayerMask::WATER;
        gun.max_radius = Fx::from_num(30);
        let big = ws.get_mut(7, 3);
        big.fire_target_layers = LayerMask::LAND;
        big.max_radius = Fx::from_num(90);
        let unit = |layer, category| RangeTarget::Unit { layer, category };
        assert_eq!(ws.range_for(7, unit(LayerMask::LAND, tank)), Some(Fx::from_num(30)), "the gun, not the anti-air");
        assert_eq!(ws.range_for(7, unit(LayerMask::AIR, air)), Some(Fx::from_num(60)));
        assert_eq!(ws.range_for(7, RangeTarget::Ground { layer: LayerMask::WATER }), Some(Fx::from_num(30)), "ground point: no category check");
        assert_eq!(ws.range_for(7, unit(LayerMask::SUB, tank)), None);
        // Moho checks only layers and categories: a disabled weapon listed
        // first still sets the range.
        ws.get_mut(7, 2).enabled = false;
        ws.get_mut(7, 3).enabled = true;
        assert_eq!(ws.range_for(7, unit(LayerMask::LAND, tank)), Some(Fx::from_num(30)));
        // Unless it's `IgnoreIfDisabled` (FA): then the next one does.
        ws.get_mut(7, 2).ignore_if_disabled = true;
        assert_eq!(ws.range_for(7, unit(LayerMask::LAND, tank)), Some(Fx::from_num(90)));
    }

    #[test]
    fn heading_test_matches_atan2() {
        let deg = |d: i32| Fx::from_num(d) * Fx::PI / 180;
        let arcs = [(-180, 180), (-90, 90), (-45, 45), (0, 120), (-170, -20), (30, 60), (-135, 135), (-5, 5)];
        let mut checked = 0;
        for (lo, hi) in arcs {
            let (min, max) = (deg(lo), deg(hi));
            let t = HeadingTest::new(min, max);
            for step in 0..360 {
                for r in [1, 25, 300, 3000] {
                    let (s, c) = crate::engine::sim::math::sin_cos(deg(step - 180) + Fx::from_num(0.003));
                    let (x, z) = (s * Fx::from_num(r), c * Fx::from_num(r));
                    let h = atan2(x, z);
                    let margin = Fx::from_num(0.01);
                    if (h - min).abs() < margin || (h - max).abs() < margin {
                        continue;
                    }
                    assert_eq!(t.contains(x, z), h >= min && h <= max, "arc {lo}..{hi}, heading {step}, r {r}");
                    checked += 1;
                }
            }
        }
        assert!(checked > 10_000);
    }

    fn unit(w: &mut EntityWorld, army: u32, x: f64, z: f64) -> EntityId {
        let id = w.spawn(EntityKind::Unit, BlueprintKind::Unit, String::new(), Some(army), FxVec3::from_f64(x, 0.0, z), FxQuat::IDENTITY);
        w.get_mut(id).unwrap().unit.as_mut().unwrap().layer = Layer::Land;
        // Category 0 stands for ALLUNITS (`gun`'s priority).
        w.get_mut(id).unwrap().category_index = Some(0);
        w.set_base_collision(id, CollisionShape::Box { center: FxVec3::from_f64(0.0, 0.5, 0.0), half: FxVec3::from_f64(0.5, 0.5, 0.5) });
        id
    }

    fn gun(ws: &mut Weapons, unit: EntityId) {
        let s = ws.get_mut(unit, 1);
        s.max_radius = Fx::from_num(18);
        s.fire_target_layers = LayerMask::LAND;
        s.rate_of_fire = Fx::ONE;
        s.priorities = vec![CategorySet::from_indices(3, [0, 1, 2])];
        s.firing_tolerance = Fx::from_num(2) * Fx::PI / 180;
        s.arc = Some(AimArc {
            min_heading: -Fx::PI,
            max_heading: Fx::PI,
            heading_slew: Fx::from_num(100) * Fx::PI / 180,
            min_pitch: -Fx::FRAC_PI_4,
            max_pitch: Fx::FRAC_PI_4,
            pitch_slew: Fx::from_num(60) * Fx::PI / 180,
        });
    }

    #[test]
    fn acquires_nearest_enemy_slews_then_fires_at_rate() {
        let mut w = EntityWorld::default();
        w.set_bounds(256, 256);
        let me = unit(&mut w, 1, 100.0, 100.0);
        let _friend = unit(&mut w, 1, 101.0, 100.0);
        let far = unit(&mut w, 2, 100.0, 115.0);
        let near = unit(&mut w, 2, 110.0, 100.0); // 90 degrees to the right
        let _out_of_range = unit(&mut w, 2, 100.0, 130.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        // (And its turret starts round to it.)
        assert_eq!(out, vec![WeaponEvent { unit: me, index: 1, kind: WeaponEventKind::GotTarget }, WeaponEvent { unit: me, index: 1, kind: WeaponEventKind::StartTracking }]);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(near)));
        let _ = far;
        // 90 degrees at 100 deg/s: first shot once the turret is round.
        let mut fired = Vec::new();
        for tick in 2..=40 {
            out.clear();
            step(&mut ws, &w, None, None, &mut out);
            if out.iter().any(|e| e.kind == WeaponEventKind::Fire) {
                fired.push(tick);
            }
        }
        assert_eq!(fired.first(), Some(&9), "10 deg/tick from the acquiring tick: 88 deg (within 2) on tick 9");
        assert!(fired.windows(2).all(|p| p[1] - p[0] == 10), "RateOfFire 1 = every 10 ticks: {fired:?}");
    }

    /// Tracking follows the turret, not the target (FAF probe
    /// probe_q_track): it starts on the first tick the turret turns and
    /// stops on the first it doesn't, with the target still held; the swing
    /// back to rest once the target is gone is another pair; and a target
    /// dead ahead, which turns nothing, gives none.
    #[test]
    fn tracking_follows_the_turret_not_the_target() {
        use WeaponEventKind::{StartTracking, StopTracking};
        let run = |x: f64, z: f64| {
            let mut w = EntityWorld::default();
            w.set_bounds(256, 256);
            let me = unit(&mut w, 1, 100.0, 100.0);
            let enemy = unit(&mut w, 2, x, z);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            let (mut out, mut log, mut fired) = (Vec::new(), Vec::new(), false);
            for tick in 1..=80 {
                if tick == 31 {
                    w.destroy(enemy);
                }
                out.clear();
                step(&mut ws, &w, None, None, &mut out);
                let s = ws.get(me, 1).unwrap();
                fired |= out.iter().any(|e| e.kind == WeaponEventKind::Fire);
                log.extend(out.iter().filter(|e| matches!(e.kind, StartTracking | StopTracking)).map(|e| (tick, e.kind, s.target.is_some())));
            }
            assert!(fired, "it fired at its target");
            assert!(!ws.get(me, 1).unwrap().tracking && ws.get(me, 1).unwrap().aim_heading == Fx::ZERO, "back at rest");
            log
        };
        // 90 degrees to the right at 10 degrees a tick: turning on ticks 1
        // to 9, at rest on its aim from tick 10.
        let side = run(110.0, 100.0);
        assert_eq!(side[..2], [(1, StartTracking, true), (10, StopTracking, true)], "{side:?}");
        assert_eq!(side[2..].iter().map(|&(_, kind, target)| (kind, target)).collect::<Vec<_>>(), [(StartTracking, false), (StopTracking, false)], "the swing back: {side:?}");
        assert!(side[2].0 > 31 && side[3].0 - side[2].0 == 9, "nine ticks back, after the hold: {side:?}");
        assert_eq!(run(100.0, 110.0), [], "dead ahead: the turret never turns");
    }

    /// `HeadingArcCenter` / `HeadingArcRange`: a turret free to swing all
    /// the way round still only engages what is inside the heading arc off
    /// the unit's facing (moho's range check, MohoEngine.dll 0x102b1b38):
    /// a target behind is ignored, one ahead taken.
    #[test]
    fn heading_arc_limits_what_a_free_turret_engages() {
        let mut w = EntityWorld::default();
        w.set_bounds(256, 256);
        let me = unit(&mut w, 1, 100.0, 100.0);
        let behind = unit(&mut w, 2, 100.0, 90.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        // Ahead (+z) only, 30 degrees either side.
        ws.get_mut(me, 1).heading_arc = Some((Fx::ZERO, Fx::from_num(30) * Fx::PI / 180));
        let mut out = Vec::new();
        for _ in 0..5 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, None, "the target behind is outside the arc");
        let _ = behind;
        let ahead = unit(&mut w, 2, 100.0, 110.0);
        // (Searched every few ticks.)
        for _ in 0..40 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(ahead)), "the one ahead is taken");
    }

    #[test]
    fn only_targets_what_its_army_detects() {
        use crate::engine::sim::intel::{IntelState, IntelType};
        use crate::engine::sim::vision::IntelGrids;
        let mut w = EntityWorld::default();
        w.set_bounds(256, 256);
        let me = unit(&mut w, 1, 100.0, 100.0);
        let enemy = unit(&mut w, 2, 110.0, 100.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut grids = IntelGrids::new(256, 256);
        grids.set_alliances(2, |_, _| false);
        grids.update(&w, |_| None);
        let mut out = Vec::new();
        step(&mut ws, &w, None, Some(&grids), &mut out);
        assert!(out.is_empty() && ws.get(me, 1).unwrap().target.is_none(), "blind: no target");
        w.get_mut(me).unwrap().cold.intel.insert(IntelType::Vision, IntelState { enabled: true, radius: Fx::from_num(20) });
        grids.update(&w, |_| None);
        // Re-scans on its target-check interval.
        for _ in 0..10 {
            step(&mut ws, &w, None, Some(&grids), &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)), "seen: targeted");
    }

    /// An attack order's target needs no intel (FAF probes `probe_firsttick`,
    /// `probe_re_wpn` `air.wpn`).
    #[test]
    fn ordered_target_needs_no_intel() {
        use crate::engine::sim::vision::IntelGrids;
        let mut w = EntityWorld::default();
        w.set_bounds(256, 256);
        let me = unit(&mut w, 1, 100.0, 100.0);
        let enemy = unit(&mut w, 2, 110.0, 100.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut grids = IntelGrids::new(256, 256);
        grids.set_alliances(2, |_, _| false);
        grids.update(&w, |_| None);
        let mut out = Vec::new();
        ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(enemy), silo: None, overcharge: None, in_range: true });
        // Set as the desired target, then taken the step after.
        step(&mut ws, &w, None, Some(&grids), &mut out);
        step(&mut ws, &w, None, Some(&grids), &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)), "blind, ordered: taken");
        step(&mut ws, &w, None, Some(&grids), &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)), "and kept");
        ws.ordered.clear();
        step(&mut ws, &w, None, Some(&grids), &mut out);
        assert!(ws.get(me, 1).unwrap().target.is_none(), "the order gone, dropped");
    }

    /// On hold fire a weapon searches for nothing (real game: `probe_sight`
    /// observers on hold fire never got a target), but takes an ordered
    /// target; off hold fire it searches at once.
    #[test]
    fn hold_fire_searches_for_nothing() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let enemy = unit(&mut w, 2, 5.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        w.get_mut(me).unwrap().unit.as_deref_mut().unwrap().fire_state = 1;
        let mut out = Vec::new();
        for _ in 0..20 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert!(out.is_empty() && ws.get(me, 1).unwrap().target.is_none(), "holding fire: no target");
        ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(enemy), silo: None, overcharge: None, in_range: true });
        // Set as the desired target, then taken the step after.
        step(&mut ws, &w, None, None, &mut out);
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)), "an ordered target is taken");
        ws.ordered.clear();
        step(&mut ws, &w, None, None, &mut out);
        assert!(ws.get(me, 1).unwrap().target.is_none(), "the order gone, nothing searched");
        w.get_mut(me).unwrap().unit.as_deref_mut().unwrap().fire_state = 0;
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)), "off hold fire: found on the next step");
    }

    /// A stopped attacker's weapon hears `OnLostTarget` once, when nothing
    /// else takes the target's place: a continuous beam is switched off by it.
    #[test]
    fn a_stop_order_tells_the_weapon_it_lost_its_target() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut out = Vec::new();
        ws.get_mut(me, 1).stopped = true;
        for _ in 0..5 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(out.iter().filter(|e| e.kind == WeaponEventKind::LostTarget).count(), 1, "{out:?}");
        // With an enemy in range it goes straight to that one and hears nothing of a loss.
        let enemy = unit(&mut w, 2, 5.0, 0.0);
        out.clear();
        for _ in 0..5 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)));
        out.clear();
        let g = ws.get_mut(me, 1);
        (g.target, g.stopped, g.check_countdown) = (None, true, 0);
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)));
        assert!(!out.iter().any(|e| e.kind == WeaponEventKind::LostTarget), "{out:?}");
    }

    /// Hold fire drops a searched target (moho's target task sets an empty
    /// target, MohoEngine.dll 0x101c6324, so `OnLostTarget` runs), except
    /// that a weapon without `AlwaysRecheckTarget` keeps one in range.
    #[test]
    fn hold_fire_drops_the_target() {
        for recheck in [true, false] {
            let mut w = EntityWorld::default();
            let me = unit(&mut w, 1, 0.0, 0.0);
            let enemy = unit(&mut w, 2, 5.0, 0.0);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            ws.get_mut(me, 1).always_recheck = recheck;
            let mut out = Vec::new();
            step(&mut ws, &w, None, None, &mut out);
            assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)));
            w.get_mut(me).unwrap().unit.as_deref_mut().unwrap().fire_state = 1;
            out.clear();
            for _ in 0..5 {
                step(&mut ws, &w, None, None, &mut out);
            }
            if recheck {
                assert!(ws.get(me, 1).unwrap().target.is_none(), "dropped on hold fire");
                assert_eq!(out.iter().filter(|e| e.kind == WeaponEventKind::LostTarget).count(), 1, "{out:?}");
            } else {
                assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)), "kept: in range, no recheck");
            }
        }
    }

    /// Range is tested at the target's position when firing, not at its
    /// target point (moho's fire task, MohoEngine.dll 0x102b1be0 -> 0x101cf6c0
    /// with bl = 1): a collision box offset 2 beyond `MaxRadius` doesn't
    /// keep a target standing in range from being fired on.
    #[test]
    fn fire_range_is_tested_at_the_target_position() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let enemy = unit(&mut w, 2, 17.0, 0.0);
        w.set_base_collision(enemy, CollisionShape::Box { center: FxVec3::from_f64(2.0, 0.5, 0.0), half: FxVec3::from_f64(0.5, 0.5, 0.5) });
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut out = Vec::new();
        for _ in 0..20 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert!(out.iter().any(|e| e.kind == WeaponEventKind::Fire), "fired at a target 17 away, its box centre 19");
    }

    /// A tracked target beyond `MaxRadius` gives way to one in range of the
    /// same priority (moho's search: a worse range code never replaces the
    /// best, MohoEngine.dll 0x101c5199; ours ranks it before the current
    /// target).
    #[test]
    fn recheck_switches_from_a_tracked_target_to_one_in_range() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let tracked = unit(&mut w, 2, 0.0, 25.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).tracking_radius = Fx::from_num(2);
        ws.get_mut(me, 1).target_check_ticks = 5;
        ws.get_mut(me, 1).always_recheck = true;
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(tracked)));
        let near = unit(&mut w, 2, 10.0, 0.0);
        for _ in 0..6 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(near)));
    }

    /// The search passes over `BENIGN` units and land units outside the
    /// playable area (MohoEngine.dll 0x101c4eca, 0x101c4f78).
    #[test]
    fn search_skips_benign_units_and_units_outside_the_playable_area() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let civilian = unit(&mut w, 2, 4.0, 0.0);
        let outside = unit(&mut w, 2, -5.0, 0.0);
        let inside = unit(&mut w, 2, 0.0, 12.0);
        w.get_mut(civilian).unwrap().category_index = Some(1);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.filters.benign = Some(CategorySet::from_indices(3, [1]));
        ws.filters.playable = Some((Fx::from_num(-2), Fx::from_num(-20), Fx::from_num(20), Fx::from_num(20)));
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(inside)));
        // In the air, outside the area doesn't matter.
        w.get_mut(outside).unwrap().unit.as_deref_mut().unwrap().layer = Layer::Air;
        w.get_mut(inside).unwrap().unit.as_deref_mut().unwrap().do_not_target = true;
        ws.get_mut(me, 1).fire_target_layers = LayerMask::LAND | LayerMask::AIR;
        for _ in 0..12 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(outside)));
    }

    /// The search passes over a factory's unfinished buildee on its pad (and
    /// a finished aircraft attached to a parent), but not a structure under
    /// construction, which isn't attached (MohoEngine.dll 0x101c4ee2;
    /// `probe_padtarget`).
    #[test]
    fn search_skips_a_factorys_buildee_but_not_an_unfinished_structure() {
        use crate::engine::sim::entity::Attachment;
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let factory = unit(&mut w, 2, 10.0, 0.0);
        let pad = unit(&mut w, 2, 4.0, 0.0);
        let site = unit(&mut w, 2, 8.0, 0.0);
        w.get_mut(factory).unwrap().unit.as_deref_mut().unwrap().do_not_target = true;
        w.attach(pad, Attachment { parent: factory, parent_bone: None, self_bone: None });
        w.get_mut(pad).unwrap().fraction_complete = Fx::from_num(0.25);
        w.get_mut(site).unwrap().fraction_complete = Fx::from_num(0.25);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).fire_target_layers = LayerMask::LAND | LayerMask::AIR;
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(site)), "the structure, not the nearer buildee");
        // A finished unit attached on land is a target; in the air it isn't.
        w.get_mut(site).unwrap().unit.as_deref_mut().unwrap().do_not_target = true;
        w.get_mut(pad).unwrap().fraction_complete = Fx::ONE;
        for _ in 0..12 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(pad)));
        w.get_mut(pad).unwrap().unit.as_deref_mut().unwrap().layer = Layer::Air;
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).fire_target_layers = LayerMask::LAND | LayerMask::AIR;
        for _ in 0..12 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, None);
    }

    /// An `AI.NeedUnpack` unit searches for nothing while it moves
    /// (MohoEngine.dll 0x101c5f01).
    #[test]
    fn need_unpack_unit_does_not_search_while_moving() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let enemy = unit(&mut w, 2, 5.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).need_unpack = true;
        let moving = crate::engine::sim::unit_state::UnitStates::index("Moving").unwrap();
        w.get_mut(me).unwrap().unit.as_deref_mut().unwrap().states.set(moving, true);
        let mut out = Vec::new();
        for _ in 0..10 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert!(ws.get(me, 1).unwrap().target.is_none(), "no search while moving");
        w.get_mut(me).unwrap().unit.as_deref_mut().unwrap().states.set(moving, false);
        for _ in 0..2 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)));
    }

    /// Reload is 10 / RateOfFire rounded with halves to even (moho's
    /// `fistp`, MohoEngine.dll 0x102afe07).
    #[test]
    fn reload_rounds_halves_to_even() {
        let mut s = WeaponState::new(1, 1);
        for (rate, ticks) in [(4.0, 2), (1.0, 10), (0.4, 25), (3.0, 3)] {
            s.rate_of_fire = Fx::from_num(rate);
            assert_eq!(s.reload_ticks(), ticks, "rate {rate}");
        }
    }

    /// A weapon without target priorities (no `TargetPriorities` in its
    /// blueprint, e.g. the air transports' GuidanceSystem)
    /// finds nothing of its own (MohoEngine.dll 0x101c5178), but takes an
    /// ordered target.
    #[test]
    fn no_priorities_searches_for_nothing() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let enemy = unit(&mut w, 2, 5.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).priorities.clear();
        let mut out = Vec::new();
        for _ in 0..20 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert!(out.is_empty() && ws.get(me, 1).unwrap().target.is_none(), "no priorities: no target");
        ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(enemy), silo: None, overcharge: None, in_range: true });
        // Set as the desired target, then taken the step after.
        step(&mut ws, &w, None, None, &mut out);
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)), "an ordered target is taken");
    }

    #[test]
    fn killed_unit_holds_fire() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let _enemy = unit(&mut w, 2, 5.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        assert!(ws.get(me, 1).unwrap().target.is_some());
        // Killed but not yet destroyed (its death animation plays).
        w.get_mut(me).unwrap().cold.killed = true;
        out.clear();
        for _ in 0..40 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(out.iter().map(|e| e.kind).collect::<Vec<_>>(), vec![WeaponEventKind::LostTarget, WeaponEventKind::StopTracking], "a dying unit drops its target, its turret stops, and it never fires");
    }

    /// A script's `SetTargetGround` point lasts until the next target scan,
    /// which puts the enemy back (`probe_re3_wpn_c`), unless the script set
    /// it again since the last update.
    #[test]
    fn script_ground_target_lasts_until_the_next_scan() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let enemy = unit(&mut w, 2, 5.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).target_check_ticks = 5;
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)));
        let point = WeaponTarget::Ground(FxVec3::from_f64(0.0, 0.0, 10.0));
        // As `SetTargetGround`: once, then the scan 4 updates on.
        let s = ws.get_mut(me, 1);
        (s.target, s.target_from_order, s.ground_set) = (Some(point), false, true);
        s.check_countdown = 3;
        let mut held = 0;
        while ws.get(me, 1).unwrap().target == Some(point) {
            out.clear();
            step(&mut ws, &w, None, None, &mut out);
            held += 1;
            assert!(held < 10, "never dropped");
        }
        assert_eq!(held, 4, "dropped at the scan");
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)), "the scan puts the enemy back");
        assert!(!out.iter().any(|e| e.kind == WeaponEventKind::LostTarget), "dropped quietly");
        // Set again before every update: kept through the scans.
        for _ in 0..20 {
            let s = ws.get_mut(me, 1);
            (s.target, s.ground_set) = (Some(point), true);
            step(&mut ws, &w, None, None, &mut out);
            assert_eq!(ws.get(me, 1).unwrap().target, Some(point));
        }
    }

    /// A stunned weapon holds fire, and fires on the tick its stun ends
    /// (`probe_re3_wpn_a` `stun.*`), not the tick after.
    #[test]
    fn fires_on_the_tick_its_stun_ends() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let _enemy = unit(&mut w, 2, 0.0, 5.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut out = Vec::new();
        w.get_mut(me).unwrap().unit.as_mut().unwrap().stunned_until = 20;
        let mut fired = Vec::new();
        for tick in 1..=30 {
            ws.tick = tick;
            out.clear();
            step(&mut ws, &w, None, None, &mut out);
            if out.iter().any(|e| e.kind == WeaponEventKind::Fire) {
                fired.push(tick);
            }
        }
        assert_eq!(fired, vec![20, 30], "first shot as the stun ends, then every reload");
    }

    /// An attack order a weapon started itself, its target in range: the
    /// reset comes in the tick the target was found ([`Weapons::desire`]),
    /// and the next step takes the target back with `OnGotTarget` alone
    /// (real game `probe_tgt_autoinit` / `probe_tgt_bandidle`: got, lost and
    /// a Novax's prep at T+1, got at T+2; ours had the reset a tick later).
    #[test]
    fn a_self_started_attack_resets_the_weapon_at_once() {
        for need_prep in [false, true] {
            let mut w = EntityWorld::default();
            let me = unit(&mut w, 1, 0.0, 0.0);
            let near = unit(&mut w, 2, 5.0, 0.0);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            ws.get_mut(me, 1).need_prep = need_prep;
            let mut out = Vec::new();
            step(&mut ws, &w, None, None, &mut out);
            assert!(out.iter().any(|e| e.kind == WeaponEventKind::GotTarget), "{out:?}");
            out.clear();
            ws.desire(me, WeaponTarget::Entity(near), &w, &mut out);
            let kinds: Vec<_> = out.iter().map(|e| e.kind).collect();
            if need_prep {
                assert_eq!(kinds, [WeaponEventKind::LostTarget, WeaponEventKind::Prep]);
            } else {
                assert_eq!(kinds, [WeaponEventKind::LostTarget]);
            }
            assert_eq!(ws.get(me, 1).unwrap().target, None);
            // The order, in range, on the next step: no second reset.
            ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(near), silo: None, overcharge: None, in_range: true });
            out.clear();
            step(&mut ws, &w, None, None, &mut out);
            let kinds: Vec<_> = out.iter().map(|e| e.kind).filter(|k| !matches!(k, WeaponEventKind::StartTracking | WeaponEventKind::StopTracking | WeaponEventKind::Fire)).collect();
            assert_eq!(kinds, [WeaponEventKind::GotTarget]);
            assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(near)));
        }
    }

    /// MohoEngine.dll 0x101c48f1: an attack order runs a `NeedPrep` weapon's
    /// `OnGotTarget` when the attacker is in range (moho's `SetDesiredTarget`,
    /// real game `probe_q_needprep2` / `3`), the weapon's own target empty.
    #[test]
    fn need_prep_weapon_is_told_of_an_attack_order() {
        for need_prep in [false, true] {
            let mut w = EntityWorld::default();
            let me = unit(&mut w, 1, 0.0, 0.0);
            let near = unit(&mut w, 2, 5.0, 0.0);
            let far = unit(&mut w, 2, 500.0, 0.0);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            ws.get_mut(me, 1).need_prep = need_prep;
            let mut out = Vec::new();
            step(&mut ws, &w, None, None, &mut out);
            assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(near)));
            // Ordered onto a target out of range: nothing yet, the weapon
            // keeps what it has on the way.
            ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(far), silo: None, overcharge: None, in_range: false });
            out.clear();
            step(&mut ws, &w, None, None, &mut out);
            assert!(out.iter().all(|e| !matches!(e.kind, WeaponEventKind::LostTarget | WeaponEventKind::Prep)), "{out:?}");
            assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(near)));
            // In range of it: the held target is dropped, and the weapon is
            // told to get ready.
            ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(far), silo: None, overcharge: None, in_range: true });
            out.clear();
            step(&mut ws, &w, None, None, &mut out);
            let kinds: Vec<_> = out.iter().map(|e| e.kind).filter(|k| !matches!(k, WeaponEventKind::StartTracking | WeaponEventKind::StopTracking)).collect();
            if need_prep {
                assert_eq!(kinds, [WeaponEventKind::LostTarget, WeaponEventKind::Prep]);
            } else {
                assert_eq!(kinds, [WeaponEventKind::LostTarget]);
            }
            assert_eq!(ws.get(me, 1).unwrap().target, None);
            // Once an order, not every step of it.
            out.clear();
            step(&mut ws, &w, None, None, &mut out);
            assert!(!out.iter().any(|e| e.kind == WeaponEventKind::Prep), "{out:?}");
            // Not for a target that's gone.
            ws.ordered.clear();
            step(&mut ws, &w, None, None, &mut out);
            w.destroy(far);
            ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(far), silo: None, overcharge: None, in_range: true });
            out.clear();
            step(&mut ws, &w, None, None, &mut out);
            assert!(!out.iter().any(|e| e.kind == WeaponEventKind::Prep), "{out:?}");
        }
    }

    /// Real game `probe_q_attackrange` P / Q: destroyers with no target,
    /// ordered onto a ship in range at T+0, take it at T+2 (the reset at
    /// T+1 is silent), and not something nearer in between.
    #[test]
    fn an_order_in_range_is_taken_the_step_after_it_is_set() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let _near = unit(&mut w, 2, 5.0, 0.0);
        let ordered = unit(&mut w, 2, 0.0, 12.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(ordered), silo: None, overcharge: None, in_range: true });
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, None, "set as the desired target: no target, no search");
        assert!(out.is_empty(), "{out:?}");
        step(&mut ws, &w, None, None, &mut out);
        let s = ws.get(me, 1).unwrap();
        assert_eq!((s.target, s.target_from_order), (Some(WeaponTarget::Entity(ordered)), true));
        assert_eq!(out.iter().filter(|e| e.kind == WeaponEventKind::GotTarget).count(), 1, "{out:?}");
        // The desired target stays set when the attacker drifts out of range.
        ws.ordered.get_mut(&me).unwrap().in_range = false;
        out.clear();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(ordered)));
        assert!(!out.iter().any(|e| e.kind == WeaponEventKind::LostTarget), "{out:?}");
        // An order onto another target, out of range: the forced one is
        // dropped and the weapon looks for itself again. It finds the near
        // one in the same update, so its script hears nothing.
        let far = unit(&mut w, 2, 500.0, 0.0);
        ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(far), silo: None, overcharge: None, in_range: false });
        out.clear();
        step(&mut ws, &w, None, None, &mut out);
        assert!(!out.iter().any(|e| matches!(e.kind, WeaponEventKind::LostTarget | WeaponEventKind::GotTarget)), "{out:?}");
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(_near)));
        assert_eq!(ws.get(me, 1).unwrap().order_seen, None);
    }

    /// MohoEngine.dll 0x101c4460: in range is the attacking weapon's
    /// `MaxRadius` from the attacker's centre to the target's, in XZ. Real
    /// game (`probe_q_attackrange`): 79.7 of 80 and 59.2 of 60 onto power
    /// generators of footprint 5 and 1 alike.
    #[test]
    fn attack_range_is_the_first_weapon_that_can_hit_centre_to_centre() {
        use crate::engine::sim::movement::MotionKind;
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        w.get_mut(me).unwrap().unit.as_mut().unwrap().motion_params.kind = MotionKind::Water;
        let inside = unit(&mut w, 2, 17.9, 0.0);
        let outside = unit(&mut w, 2, 0.0, 18.1);
        let high = unit(&mut w, 2, 17.9, 0.0);
        w.set_position(high, FxVec3::from_f64(17.9, 40.0, 0.0));
        let flying = unit(&mut w, 2, 5.0, 0.0);
        w.get_mut(flying).unwrap().unit.as_mut().unwrap().layer = Layer::Air;
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        // A second, longer gun doesn't widen it.
        ws.get_mut(me, 2).max_radius = Fx::from_num(40);
        ws.get_mut(me, 2).fire_target_layers = LayerMask::LAND;
        let at =|ws: &Weapons, w: &EntityWorld, t| ws.in_attack_range(w, None, me, t);
        assert!(at(&ws, &w, WeaponTarget::Entity(inside)));
        assert!(!at(&ws, &w, WeaponTarget::Entity(outside)));
        assert!(at(&ws, &w, WeaponTarget::Entity(high)), "height doesn't count");
        assert!(!at(&ws, &w, WeaponTarget::Entity(flying)), "no weapon for it");
        assert!(at(&ws, &w, WeaponTarget::Ground(FxVec3::from_f64(0.0, 0.0, -18.0))));
        assert!(!at(&ws, &w, WeaponTarget::Ground(FxVec3::from_f64(13.0, 0.0, -13.0))));
        // A unit that can't move sets the target as the order starts.
        w.get_mut(me).unwrap().unit.as_mut().unwrap().motion_params.kind = MotionKind::None;
        assert!(at(&ws, &w, WeaponTarget::Entity(outside)));
        w.destroy(outside);
        assert!(at(&ws, &w, WeaponTarget::Entity(outside)));
    }

    /// An aircraft on patrol finds enemies out to its `GuardScanRadius`,
    /// past its weapon's reach, and engages from its next step within its
    /// `EngageDistance`; past `GuardReturnRadius` from where it began, it
    /// gives the target up.
    #[test]
    fn a_patrolling_aircraft_attacks_what_its_scan_finds() {
        use crate::engine::sim::movement::MotionKind;
        let mut w = EntityWorld::default();
        w.set_bounds(512, 512);
        let me = unit(&mut w, 1, 100.0, 100.0);
        {
            let u = w.get_mut(me).unwrap().unit.as_mut().unwrap();
            (u.layer, u.motion_params.kind) = (Layer::Air, MotionKind::Air);
            u.motion_params.air.engage_distance = Fx::from_num(50);
            (u.guard_scan_radius, u.guard_return_radius) = (Fx::from_num(60), Fx::from_num(75));
        }
        let foe = unit(&mut w, 2, 100.0, 165.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut out = Vec::new();
        let mut run = |ws: &mut Weapons, w: &EntityWorld, tick: u64| {
            ws.tick = tick;
            ws.ordered.clear();
            ws.patrolling = vec![(me, 7)];
            step(ws, w, None, None, &mut out);
            (ws.patrol_targets().next().map(|(_, t)| t), ws.get(me, 1).unwrap().target)
        };
        assert_eq!(run(&mut ws, &w, 10), (None, None), "65 away, past its scan");
        w.set_position(foe, FxVec3::from_f64(100.0, 0.0, 145.0));
        assert_eq!(run(&mut ws, &w, 14), (None, None), "not until its next step");
        assert_eq!(run(&mut ws, &w, 15), (Some(foe), None), "found, 45 away; its weapon reaches 18");
        assert_eq!(run(&mut ws, &w, 20), (Some(foe), None));
        run(&mut ws, &w, 21);
        assert_eq!(run(&mut ws, &w, 22), (Some(foe), Some(WeaponTarget::Entity(foe))), "engaged a step later");
        w.set_position(me, FxVec3::from_f64(100.0, 0.0, 20.0));
        assert_eq!(run(&mut ws, &w, 23).0, None, "80 from where it began");
    }

    /// An aircraft's weapon keeps the target it's ordered onto at any
    /// distance, and an `AutoInitiateAttackCommand` one looks for none of
    /// its own while that lives.
    #[test]
    fn an_aircrafts_weapon_keeps_its_ordered_target_at_any_distance() {
        use crate::engine::sim::movement::MotionKind;
        for (kind, layer, kept) in [(MotionKind::Air, Layer::Air, true), (MotionKind::Land, Layer::Land, false)] {
            let mut w = EntityWorld::default();
            w.set_bounds(512, 512);
            let me = unit(&mut w, 1, 100.0, 100.0);
            {
                let u = w.get_mut(me).unwrap().unit.as_mut().unwrap();
                (u.layer, u.motion_params.kind) = (layer, kind);
            }
            let foe = unit(&mut w, 2, 100.0, 110.0);
            let other = unit(&mut w, 2, 105.0, 100.0);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            ws.get_mut(me, 1).auto_initiate = true;
            let order = |t, in_range| OrderedTarget { target: WeaponTarget::Entity(t), silo: None, overcharge: None, in_range };
            let mut out = Vec::new();
            ws.ordered.insert(me, order(foe, true));
            for _ in 0..3 {
                step(&mut ws, &w, None, None, &mut out);
            }
            assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(foe)), "{kind:?}");
            w.set_position(foe, FxVec3::from_f64(100.0, 0.0, 190.0));
            step(&mut ws, &w, None, None, &mut out);
            step(&mut ws, &w, None, None, &mut out);
            assert_eq!(ws.get(me, 1).unwrap().target == Some(WeaponTarget::Entity(foe)), kept, "{kind:?}: 90 away, its range 18");
            assert_ne!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(other)), "{kind:?}: none of its own while it attacks");
            // Its target dead, it looks again.
            w.destroy(foe);
            for _ in 0..12 {
                step(&mut ws, &w, None, None, &mut out);
            }
            assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(other)), "{kind:?}");
        }
    }

    /// Moho's attack task is in range only when the picked weapon's whole
    /// range test passes and it's enabled (MohoEngine.dll 0x101c4460), and
    /// backs off when a weapon is inside its `MinRadius` and none is in
    /// range (0x101c45e0).
    #[test]
    fn attack_stand_runs_the_weapons_whole_range_test() {
        use crate::engine::sim::movement::MotionKind;
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        w.get_mut(me).unwrap().unit.as_mut().unwrap().motion_params.kind = MotionKind::Land;
        let near = unit(&mut w, 2, 3.0, 0.0);
        let ahead = unit(&mut w, 2, 0.0, 10.0);
        let behind = unit(&mut w, 2, 0.0, -10.0);
        let high = unit(&mut w, 2, 10.0, 0.0);
        w.set_position(high, FxVec3::from_f64(10.0, 40.0, 0.0));
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).min_radius = Fx::from_num(5);
        let stand = |ws: &Weapons, t| ws.attack_stand(&w, None, me, WeaponTarget::Entity(t));
        let (five, eighteen) = (Fx::from_num(5), Fx::from_num(18));
        assert_eq!(stand(&ws, near), Some(AttackStand::TooClose { min_radius: five, max_radius: eighteen }));
        assert!(!ws.in_attack_range(&w, None, me, WeaponTarget::Entity(near)));
        assert_eq!(stand(&ws, ahead), Some(AttackStand::InRange));
        assert_eq!(stand(&ws, behind), Some(AttackStand::InRange));
        // The heading arc: 30 degrees either side of the nose.
        let range = Fx::from_num(30) * Fx::PI / 180;
        ws.get_mut(me, 1).heading_arc = Some((Fx::ZERO, range));
        assert_eq!(stand(&ws, ahead), Some(AttackStand::InRange));
        assert_eq!(stand(&ws, behind), Some(AttackStand::OutsideArc { centre: Fx::ZERO, range }));
        assert!(!ws.in_attack_range(&w, None, me, WeaponTarget::Entity(behind)));
        ws.get_mut(me, 1).heading_arc = None;
        // The height limit.
        assert_eq!(stand(&ws, high), Some(AttackStand::InRange));
        ws.get_mut(me, 1).max_height_diff = Some(Fx::from_num(5));
        assert_eq!(stand(&ws, high), Some(AttackStand::Closing));
        ws.get_mut(me, 1).max_height_diff = None;
        // Disabled: never in range (it still picks the weapon).
        ws.get_mut(me, 1).enabled = false;
        assert_eq!(stand(&ws, ahead), Some(AttackStand::Closing));
        assert!(!ws.in_attack_range(&w, None, me, WeaponTarget::Entity(ahead)));
        assert_eq!(stand(&ws, near), Some(AttackStand::TooClose { min_radius: five, max_radius: eighteen }), "too close counts disabled weapons");
        ws.get_mut(me, 1).enabled = true;
        // Another weapon in range of it: no backing off (nor in range: only
        // the picked weapon's test counts for that).
        let s = ws.get_mut(me, 2);
        s.max_radius = Fx::from_num(10);
        s.fire_target_layers = LayerMask::LAND;
        assert_eq!(stand(&ws, near), Some(AttackStand::Closing));
        // Backing off: straight away from the target to its scan radius
        // when that's in the band, else the stop distance.
        use crate::engine::sim::movement::backoff_point;
        let (from, o) = (FxVec3::from_f64(3.0, 0.0, 0.0), FxVec3::default());
        let p = backoff_point(from, o, Fx::ZERO, Fx::from_num(12), five, eighteen);
        assert_eq!((p.x, p.z), (Fx::from_num(12), Fx::ZERO));
        let p = backoff_point(from, o, Fx::ZERO, Fx::from_num(20), five, eighteen);
        assert_eq!((p.x, p.z), (eighteen - Fx::from_num(1.8), Fx::ZERO));
        // (Too narrow a band for that: halfway.)
        let p = backoff_point(FxVec3::from_f64(0.0, 0.0, -1.0), o, Fx::ZERO, Fx::ZERO, Fx::from_num(17), eighteen);
        assert_eq!((p.x, p.z), (Fx::ZERO, -Fx::from_num(17.5)));
    }

    /// Real game `probe_retarget`: a weapon whose target dies with another
    /// in range takes the other and its script hears neither `OnLostTarget`
    /// nor `OnGotTarget` (a script that turned the weapon off in
    /// `OnLostTarget` would hear `OnGotTarget` for a weapon that's off);
    /// with nothing else in range it hears `OnLostTarget`.
    #[test]
    fn drops_dead_target_and_switches() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let a = unit(&mut w, 2, 5.0, 0.0);
        let b = unit(&mut w, 2, 8.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(a)));
        assert_eq!(out.iter().filter(|e| e.kind == WeaponEventKind::GotTarget).count(), 1, "{out:?}");
        w.destroy(a);
        out.clear();
        step(&mut ws, &w, None, None, &mut out);
        assert!(!out.iter().any(|e| matches!(e.kind, WeaponEventKind::LostTarget | WeaponEventKind::GotTarget)), "a switch is silent: {out:?}");
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(b)));
        w.destroy(b);
        out.clear();
        step(&mut ws, &w, None, None, &mut out);
        let kinds: Vec<_> = out.iter().map(|e| e.kind).filter(|k| matches!(k, WeaponEventKind::LostTarget | WeaponEventKind::GotTarget)).collect();
        assert_eq!(kinds, [WeaponEventKind::LostTarget]);
        assert_eq!(ws.get(me, 1).unwrap().target, None);
    }

    /// A second gun on `unit` (index 2), like `gun`'s.
    fn second_gun(ws: &mut Weapons, unit: EntityId) {
        let first = ws.get(unit, 1).unwrap().clone();
        let s = ws.get_mut(unit, 2);
        s.max_radius = first.max_radius;
        s.fire_target_layers = first.fire_target_layers;
        s.rate_of_fire = first.rate_of_fire;
        s.priorities = first.priorities.clone();
        s.firing_tolerance = first.firing_tolerance;
        s.arc = first.arc;
    }

    #[test]
    fn prefers_the_primary_weapons_target() {
        for prefers in [false, true] {
            let mut w = EntityWorld::default();
            let me = unit(&mut w, 1, 0.0, 0.0);
            let far = unit(&mut w, 2, 15.0, 0.0);
            let near = unit(&mut w, 2, 5.0, 0.0);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            second_gun(&mut ws, me);
            ws.get_mut(me, 1).target = Some(WeaponTarget::Entity(far));
            ws.get_mut(me, 2).prefers_primary_target = prefers;
            let mut out = Vec::new();
            step(&mut ws, &w, None, None, &mut out);
            let want = if prefers { far } else { near };
            assert_eq!(ws.get(me, 2).unwrap().target, Some(WeaponTarget::Entity(want)), "prefers {prefers}");
        }
    }

    #[test]
    fn stops_while_the_primary_weapon_is_busy() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let enemy = unit(&mut w, 2, 5.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        second_gun(&mut ws, me);
        ws.get_mut(me, 2).stop_on_primary_busy = true;
        let mut out = Vec::new();
        for _ in 0..30 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)));
        assert!(ws.get(me, 2).unwrap().target.is_none(), "idle while the primary has a target");
        assert!(!out.iter().any(|e| e.index == 2), "{out:?}");
        // The primary loses its target (out of its reach): the second
        // weapon engages.
        ws.get_mut(me, 1).max_radius = Fx::ONE;
        for _ in 0..2 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 2).unwrap().target, Some(WeaponTarget::Entity(enemy)));
    }

    #[test]
    fn always_recheck_switches_to_a_higher_priority_target() {
        for recheck in [false, true] {
            let mut w = EntityWorld::default();
            let me = unit(&mut w, 1, 0.0, 0.0);
            let low = unit(&mut w, 2, 15.0, 0.0);
            let high = unit(&mut w, 2, 40.0, 0.0);
            w.get_mut(low).unwrap().category_index = Some(2);
            w.get_mut(high).unwrap().category_index = Some(1);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            let s = ws.get_mut(me, 1);
            s.always_recheck = recheck;
            s.target_check_ticks = 5;
            s.priorities = vec![CategorySet::from_indices(3, [1]), CategorySet::from_indices(3, [2])];
            let mut out = Vec::new();
            step(&mut ws, &w, None, None, &mut out);
            assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(low)));
            // A higher-priority enemy comes into range; the first still is in range.
            w.set_position(high, FxVec3::from_f64(5.0, 0.0, 0.0));
            out.clear();
            for _ in 0..6 {
                step(&mut ws, &w, None, None, &mut out);
            }
            let kinds: Vec<_> = out.iter().map(|e| e.kind).filter(|&k| k != WeaponEventKind::Fire).collect();
            if recheck {
                assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(high)), "rechecks on its interval");
                assert!(!kinds.iter().any(|k| matches!(k, WeaponEventKind::LostTarget | WeaponEventKind::GotTarget)), "a switch is silent: {kinds:?}");
            } else {
                assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(low)), "keeps a valid target");
                assert!(kinds.is_empty(), "{kinds:?}");
            }
        }
    }

    /// Moho's search keeps the current target at equal priority
    /// (MohoEngine.dll 0x101c4ca0): a nearer enemy doesn't take it over.
    #[test]
    fn recheck_keeps_the_current_target_at_equal_priority() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let first = unit(&mut w, 2, 15.0, 0.0);
        let nearer = unit(&mut w, 2, 40.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).target_check_ticks = 5;
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(first)));
        w.set_position(nearer, FxVec3::from_f64(5.0, 0.0, 0.0));
        for _ in 0..12 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(first)));
    }

    /// A turreted weapon takes the enemy nearest its barrel's line, others
    /// the nearest enemy.
    #[test]
    fn turreted_search_scores_by_angle_off_the_barrel() {
        for turreted in [false, true] {
            let mut w = EntityWorld::default();
            let me = unit(&mut w, 1, 0.0, 0.0);
            let ahead = unit(&mut w, 2, 0.0, 16.0);
            let aside = unit(&mut w, 2, 8.0, 0.0);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            ws.get_mut(me, 1).turreted = turreted;
            let mut out = Vec::new();
            step(&mut ws, &w, None, None, &mut out);
            let want = if turreted { ahead } else { aside };
            assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(want)), "turreted {turreted}");
        }
    }

    /// The search reaches out to the tracking radius; a target there is
    /// aimed at but fired on only once it's within `MaxRadius`.
    #[test]
    fn tracked_target_beyond_max_radius_is_not_fired_on() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let enemy = unit(&mut w, 2, 0.0, 25.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).tracking_radius = Fx::from_num(2);
        let mut out = Vec::new();
        for _ in 0..20 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)));
        assert!(!out.iter().any(|e| e.kind == WeaponEventKind::Fire), "no shot beyond MaxRadius");
        w.set_position(enemy, FxVec3::from_f64(0.0, 0.0, 15.0));
        for _ in 0..5 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert!(out.iter().any(|e| e.kind == WeaponEventKind::Fire), "fires once in range");
    }

    /// No height limit by default (moho starts it at +infinity); with
    /// `ChangeMaxHeightDiff`, a target further above the unit than that
    /// tests as out of range: searched for (out to the tracking radius) but
    /// not fired on.
    #[test]
    fn max_height_diff_holds_fire_at_a_target_too_far_above() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let enemy = unit(&mut w, 2, 0.0, 15.0);
        w.set_position(enemy, FxVec3::from_f64(0.0, 8.0, 15.0));
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut out = Vec::new();
        for _ in 0..20 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert!(out.iter().any(|e| e.kind == WeaponEventKind::Fire), "no height limit by default");
        ws.get_mut(me, 1).max_height_diff = Some(Fx::from_num(5));
        out.clear();
        for _ in 0..20 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(enemy)), "kept, as beyond MaxRadius");
        assert!(!out.iter().any(|e| e.kind == WeaponEventKind::Fire), "8 above with a limit of 5: no shot");
        w.set_position(enemy, FxVec3::from_f64(0.0, 4.0, 15.0));
        for _ in 0..5 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert!(out.iter().any(|e| e.kind == WeaponEventKind::Fire), "fires once within the limit");
    }

    #[test]
    fn disabled_weapon_keeps_its_target_and_aims_but_holds_fire() {
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let enemy = unit(&mut w, 2, 10.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let mut out = Vec::new();
        for _ in 0..20 {
            step(&mut ws, &w, None, None, &mut out);
        }
        ws.get_mut(me, 1).enabled = false;
        out.clear();
        // The target moves round: the turret follows it, but never fires.
        w.set_position(enemy, FxVec3::from_f64(0.0, 0.0, 10.0));
        for _ in 0..30 {
            step(&mut ws, &w, None, None, &mut out);
        }
        let s = ws.get(me, 1).unwrap();
        assert_eq!(s.target, Some(WeaponTarget::Entity(enemy)), "kept");
        assert!(s.aim_heading.abs() < Fx::from_num(0.1), "followed it: {}", s.aim_heading);
        let kinds: Vec<_> = out.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [WeaponEventKind::StartTracking, WeaponEventKind::StopTracking], "the turret's turn and nothing else: no shots");
        ws.get_mut(me, 1).enabled = true;
        for _ in 0..5 {
            step(&mut ws, &w, None, None, &mut out);
        }
        assert!(out.iter().any(|e| e.kind == WeaponEventKind::Fire), "fires again once enabled");
    }

    /// A disabled aim holds its angles and the weapon's on-target state
    /// (FAF probe probe_aimtiming: a tank with its aim disabled shoots on);
    /// with `AimsStraightOnDisable` it turns back to straight ahead.
    #[test]
    fn disabled_aim_holds_or_aims_straight() {
        for activity in [AimActivity::Frozen, AimActivity::Straightening] {
            let mut w = EntityWorld::default();
            let me = unit(&mut w, 1, 0.0, 0.0);
            let enemy = unit(&mut w, 2, 10.0, 0.0);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            let mut out = Vec::new();
            for _ in 0..20 {
                step(&mut ws, &w, None, None, &mut out);
            }
            let turned = ws.get(me, 1).unwrap().aim_heading;
            assert!(turned.abs() > Fx::ONE, "turned to the enemy: {turned}");
            ws.get_mut(me, 1).aim_activity = activity;
            w.set_position(enemy, FxVec3::from_f64(0.0, 0.0, 10.0));
            out.clear();
            for _ in 0..40 {
                step(&mut ws, &w, None, None, &mut out);
            }
            let s = ws.get(me, 1).unwrap();
            let shots = out.iter().filter(|e| e.kind == WeaponEventKind::Fire).count();
            if activity == AimActivity::Frozen {
                assert_eq!(s.aim_heading, turned, "holds where it was");
                assert!(shots > 0, "fires on its last on-target state");
            } else {
                assert_eq!(s.aim_heading, Fx::ZERO, "back to straight");
                assert_eq!(shots, 0);
            }
        }
    }

    #[test]
    fn yaw_only_weapon_fires_before_its_pitch_settles() {
        let first_shot = |yaw_only: bool| {
            let mut w = EntityWorld::default();
            let me = unit(&mut w, 1, 0.0, 0.0);
            let _enemy = unit(&mut w, 2, 0.0, 10.0);
            let mut ws = Weapons::default();
            gun(&mut ws, me);
            let s = ws.get_mut(me, 1);
            s.yaw_only_on_target = yaw_only;
            // Starts pitched well up, slow to come down; the target is dead
            // ahead (no yaw to turn).
            s.aim_pitch = Fx::FRAC_PI_4;
            if let Some(a) = s.arc.as_mut() {
                a.pitch_slew = Fx::from_num(10) * Fx::PI / 180;
            }
            let mut out = Vec::new();
            (1..=60).find(|_| {
                out.clear();
                step(&mut ws, &w, None, None, &mut out);
                out.iter().any(|e| e.kind == WeaponEventKind::Fire)
            })
        };
        // Step 1 takes the target; the shot is the step after.
        assert_eq!(first_shot(true), Some(2), "fires once the yaw faces it");
        assert!(first_shot(false).is_some_and(|t| t > 30), "waits for the pitch: {:?}", first_shot(false));
    }

    /// A weapon fires one update after it takes a target, whether its own
    /// search found it, an order forced it or it is a projectile, even when
    /// it already faces it (FAF probes `probe_firsttick`, `probe_tmdfire`:
    /// target at 31, first shot at 32).
    #[test]
    fn fires_the_update_after_it_takes_a_target() {
        // Fire events per step for the first four steps.
        let shots = |ws: &mut Weapons, w: &EntityWorld| -> Vec<bool> {
            let mut out = Vec::new();
            (0..4)
                .map(|_| {
                    out.clear();
                    step(ws, w, None, None, &mut out);
                    out.iter().any(|e| e.kind == WeaponEventKind::Fire)
                })
                .collect()
        };
        let mut w = EntityWorld::default();
        w.set_bounds(256, 256);
        let me = unit(&mut w, 1, 100.0, 100.0);
        let a = unit(&mut w, 2, 100.0, 110.0); // dead ahead
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).yaw_only_on_target = true;
        assert_eq!(shots(&mut ws, &w), vec![false, true, false, false], "searched: the step after");

        // An order on another target dead ahead: the held target is dropped
        // (real game `probe_misc` AT: no target the tick the order starts),
        // the order's taken the step after, fired on a step later.
        let b = unit(&mut w, 2, 100.0, 112.0);
        ws.get_mut(me, 1).fire_clock = 0;
        ws.ordered.insert(me, OrderedTarget { target: WeaponTarget::Entity(b), silo: None, overcharge: None, in_range: true });
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, None, "a new attack order resets the target");
        assert_eq!(out.iter().map(|e| e.kind).collect::<Vec<_>>(), [WeaponEventKind::LostTarget]);
        out.clear();
        step(&mut ws, &w, None, None, &mut out);
        assert_eq!(ws.get(me, 1).unwrap().target, Some(WeaponTarget::Entity(b)));
        assert!(!out.iter().any(|e| e.kind == WeaponEventKind::Fire), "ordered: not in the step it is taken");
        out.clear();
        step(&mut ws, &w, None, None, &mut out);
        assert!(out.iter().any(|e| e.kind == WeaponEventKind::Fire), "ordered: the step after");
        let _ = a;

        // A projectile-targeting weapon (searches every step).
        let mut w = EntityWorld::default();
        let me = unit(&mut w, 1, 0.0, 0.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        let s = ws.get_mut(me, 1);
        s.targets_projectiles = true;
        s.yaw_only_on_target = true;
        let missile = w.spawn(EntityKind::Projectile, BlueprintKind::Projectile, String::new(), Some(2), FxVec3::from_f64(0.0, 0.0, 10.0), FxQuat::IDENTITY);
        ws.projectiles = vec![ProjectileView { id: missile, position: FxVec3::from_f64(0.0, 0.0, 10.0), velocity: FxVec3::default(), army: Some(2), category: None, shooter_cap: 1, shooters: 0 }];
        assert_eq!(shots(&mut ws, &w), vec![false, true, false, false], "projectile: the step after");
    }

    /// A projectile is taken by no more units than its `DesiredShooterCap`
    /// ([`claims`]): of three defences in range of a missile with cap 1 the
    /// first in the list takes it, with cap 2 the first two; once it is
    /// gone another takes the next.
    #[test]
    fn projectile_shooter_cap() {
        for cap in [1u32, 2, 3] {
            let mut w = EntityWorld::default();
            let mut ws = Weapons::default();
            let units: Vec<_> = (0..3).map(|i| unit(&mut w, 1, i as f64 * 2.0, 0.0)).collect();
            for &u in &units {
                gun(&mut ws, u);
                let s = ws.get_mut(u, 1);
                s.targets_projectiles = true;
                s.yaw_only_on_target = true;
            }
            let at = FxVec3::from_f64(2.0, 0.0, 10.0);
            let missile = w.spawn(EntityKind::Projectile, BlueprintKind::Projectile, String::new(), Some(2), at, FxQuat::IDENTITY);
            let view = |id| ProjectileView { id, position: at, velocity: FxVec3::default(), army: Some(2), category: None, shooter_cap: cap, shooters: 0 };
            ws.projectiles = vec![view(missile)];
            let holders = |ws: &Weapons, id| units.iter().filter(|&&u| ws.get(u, 1).unwrap().target == Some(WeaponTarget::Entity(id))).count();
            let mut out = Vec::new();
            for _ in 0..4 {
                step(&mut ws, &w, None, None, &mut out);
                assert_eq!(holders(&ws, missile), cap as usize, "cap {cap}");
            }
            assert_eq!(out.iter().filter(|e| e.kind == WeaponEventKind::GotTarget).count(), cap as usize, "cap {cap}: one OnGotTarget a holder");
            assert_eq!(ws.get(units[0], 1).unwrap().target, Some(WeaponTarget::Entity(missile)), "the first in the list holds it");
            // A second missile: those without one take it, up to its cap.
            let second = w.spawn(EntityKind::Projectile, BlueprintKind::Projectile, String::new(), Some(2), at, FxQuat::IDENTITY);
            ws.projectiles = vec![view(missile), view(second)];
            step(&mut ws, &w, None, None, &mut out);
            assert_eq!(holders(&ws, missile), cap as usize);
            assert_eq!(holders(&ws, second), (3 - cap as usize).min(cap as usize), "cap {cap}: the rest take the second");
        }
    }

    #[test]
    fn parallel_pass_matches_serial() {
        use crate::engine::sim::rng::SimRng;
        let build = || {
            let mut rng = SimRng::new(4);
            let mut w = EntityWorld::default();
            w.set_bounds(512, 512);
            let mut ws = Weapons::default();
            for i in 0..600 {
                let (x, z) = ((rng.next_u64() % 400) as f64 + 50.0, (rng.next_u64() % 400) as f64 + 50.0);
                let id = unit(&mut w, 1 + i % 2, x, z);
                gun(&mut ws, id);
                // Followers: a second gun preferring the primary's target or
                // stopping when it is busy; and units whose primary itself
                // follows (the in-order serial walk).
                match i % 5 {
                    1 => {
                        second_gun(&mut ws, id);
                        ws.get_mut(id, 2).prefers_primary_target = true;
                    }
                    2 => {
                        second_gun(&mut ws, id);
                        ws.get_mut(id, 2).stop_on_primary_busy = true;
                    }
                    3 => {
                        ws.get_mut(id, 1).prefers_primary_target = true;
                        second_gun(&mut ws, id);
                        ws.get_mut(id, 2).prefers_primary_target = true;
                    }
                    _ => {}
                }
            }
            (w, ws)
        };
        let run = |min: usize| {
            let (mut w, mut ws) = build();
            let mut out = Vec::new();
            for t in 0..30u32 {
                if t == 10 {
                    for id in (0..600).step_by(7) {
                        w.destroy(id);
                    }
                }
                step_with(&mut ws, &w, None, None, None, &mut out, min);
            }
            let aims: Vec<_> = ws.iter().map(|s| (s.unit, s.index, s.target, s.primary_target, s.aim_heading, s.aim_pitch, s.fire_clock)).collect();
            (out, aims)
        };
        let serial = run(usize::MAX);
        assert!(serial.0.iter().any(|e| e.kind == WeaponEventKind::Fire));
        assert!(serial.1.iter().any(|a| a.1 == 2 && a.3.is_some()), "followers saw their primary's target");
        assert!(serial.0.iter().any(|e| e.index == 2 && e.kind == WeaponEventKind::Fire), "followers fired");
        assert_eq!(run(0), serial);
    }

    /// The led point is where the target is after the shot's flight time to
    /// that point, straight and ballistic.
    #[test]
    fn lead_point_meets_the_shot() {
        let origin = FxVec3::from_f64(0.0, 1.0, 0.0);
        let at = FxVec3::from_f64(0.0, 0.5, 15.0);
        let v = FxVec3::from_f64(3.4, 0.0, 0.0);
        let speed = Fx::from_num(25);
        for trajectory in [Trajectory::Direct, Trajectory::LowArc, Trajectory::HighArc] {
            let p = lead_point(trajectory, origin, at, v, speed);
            let d = p - origin;
            let x = sqrt(d.x * d.x + d.z * d.z);
            let t = flight_time(trajectory, speed, x, d.y).unwrap();
            let expect = at + v * t;
            assert!((p - expect).length() < Fx::from_num(0.01), "{trajectory:?}: {p:?} vs {expect:?}");
            assert!(p.x > Fx::ZERO, "leads in the direction of travel");
        }
        // High arcs fly longer, so lead further.
        let low = lead_point(Trajectory::LowArc, origin, at, v, speed);
        let high = lead_point(Trajectory::HighArc, origin, at, v, speed);
        assert!(high.x > low.x * 3);
        // Standing still: no lead.
        assert_eq!(lead_point(Trajectory::LowArc, origin, at, FxVec3::default(), speed), at);
    }

    /// A weapon turns ahead of a target crossing its line of fire.
    #[test]
    fn leads_a_moving_target() {
        let mut w = EntityWorld::default();
        w.set_bounds(256, 256);
        let me = unit(&mut w, 1, 100.0, 100.0);
        let enemy = unit(&mut w, 2, 100.0, 112.0);
        // Driving +x (its facing is +z; course pi/2 = +x).
        w.get_mut(enemy).unwrap().unit.as_mut().unwrap().motion_state.speed = Fx::from_num(3);
        w.get_mut(enemy).unwrap().unit.as_mut().unwrap().motion_state.course = Some(Fx::FRAC_PI_2);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).muzzle_velocity = Fx::from_num(25);
        let mut out = Vec::new();
        for _ in 0..5 {
            step(&mut ws, &w, None, None, &mut out);
        }
        // 12 away at 25/s: ~0.48 s, 1.44 units of lead, atan(1.44 / 12).
        let h = ws.get(me, 1).unwrap().aim_heading.to_num::<f64>().to_degrees();
        assert!((h - 6.8).abs() < 0.3, "aim heading {h}");
        ws.get_mut(me, 1).lead_target = false;
        step(&mut ws, &w, None, None, &mut out);
        let h = ws.get(me, 1).unwrap().aim_heading.to_num::<f64>().to_degrees();
        assert!(h.abs() < 0.01, "LeadTarget = false aims at it: {h}");
    }

    #[test]
    fn muzzle_velocity_reduces_up_close() {
        let mut s = WeaponState::new(0, 1);
        s.muzzle_velocity = Fx::from_num(14);
        assert_eq!(s.muzzle_velocity_at(Fx::from_num(7)), Fx::from_num(14));
        s.muzzle_velocity_reduce_distance = Fx::from_num(28);
        assert!((s.muzzle_velocity_at(Fx::from_num(7)).to_num::<f64>() - 7.0).abs() < 1e-6);
        assert_eq!(s.muzzle_velocity_at(Fx::from_num(30)), Fx::from_num(14));
    }

    /// A full-turn turret takes the short way round to a target behind it.
    #[test]
    fn full_turn_turret_takes_the_short_way() {
        let mut w = EntityWorld::default();
        w.set_bounds(256, 256);
        let me = unit(&mut w, 1, 100.0, 100.0);
        // Just right of straight behind (heading ~ -175 degrees).
        unit(&mut w, 2, 99.0, 89.0);
        let mut ws = Weapons::default();
        gun(&mut ws, me);
        ws.get_mut(me, 1).aim_heading = Fx::from_num(170) * Fx::PI / 180;
        let mut out = Vec::new();
        step(&mut ws, &w, None, None, &mut out);
        step(&mut ws, &w, None, None, &mut out);
        let s = ws.get(me, 1).unwrap();
        assert!(s.on_target, "15 degrees round through 180, not 345 the other way: {}", s.aim_heading.to_num::<f64>().to_degrees());
    }

    #[test]
    fn ballistic_pitch() {
        // 45 degrees maximises range: v²/g.
        let v = Fx::from_num(7);
        let range = v * v / gravity();
        let p = solve_pitch(Trajectory::LowArc, v, range, Fx::ZERO).unwrap();
        assert!((p.to_num::<f64>() - std::f64::consts::FRAC_PI_4).abs() < 1e-3, "{p}");
        assert_eq!(solve_pitch(Trajectory::LowArc, v, range * 2, Fx::ZERO), None);
        let low = solve_pitch(Trajectory::LowArc, v, range / 2, Fx::ZERO).unwrap();
        let high = solve_pitch(Trajectory::HighArc, v, range / 2, Fx::ZERO).unwrap();
        assert!(low < Fx::FRAC_PI_4 && high > Fx::FRAC_PI_4);
    }
}
