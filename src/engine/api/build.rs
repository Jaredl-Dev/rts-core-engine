//! Build placement checks (`CAiBrain:CanBuildStructureAt`).

use crate::lua_api::shapes;
use mlua::prelude::*;

use crate::engine::api::blueprints::BlueprintKind;
use crate::engine::api::callbacks::AIBrainCallbacks;
use crate::engine::api::moho::{self, MohoClass};
use crate::engine::api::entity;
use crate::lua_api::{Obj, Status, lua_fn, lua_method};
use crate::engine::sim::deposit::{DepositKind, Deposits};
use crate::engine::sim::entity::EntityKind;
use crate::engine::sim::layer::LayerMask;
use crate::engine::sim::math::{Fx, FxVec3};

/// Half footprint (x, z) of a unit blueprint: `Footprint.SizeX/Z`, else
/// `SizeX/Z`, halved.
fn half_footprint(bp: &LuaTable) -> LuaResult<(Fx, Fx)> {
    let fp = bp.get::<Option<LuaTable>>("Footprint")?;
    let get = |k: &str| -> LuaResult<f64> {
        let from_fp = match &fp {
            Some(t) => t.get::<Option<f64>>(k)?,
            None => None,
        };
        Ok(from_fp.or(bp.get::<Option<f64>>(k)?).unwrap_or(1.0))
    };
    Ok((crate::engine::sim::math::from_lua(get("SizeX")? / 2.0), crate::engine::sim::math::from_lua(get("SizeZ")? / 2.0)))
}

/// A structure's build skirt (`Physics.SkirtOffset/SkirtSize`, the pad
/// around its footprint) as a rectangle relative to its position: (x0, z0,
/// x1, z1). Moho's placement keeps skirts from overlapping, which is why
/// storages ring an extractor two cells out rather than one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Skirt {
    pub x0: Fx,
    pub z0: Fx,
    pub x1: Fx,
    pub z1: Fx,
    /// Half the footprint (x, z): placement snaps a position so the
    /// footprint starts on a whole cell ([`Skirt::snapped`]).
    pub half: (Fx, Fx),
}

impl Skirt {
    fn of(bp: &LuaTable) -> LuaResult<Self> {
        let (hx, hz) = half_footprint(bp)?;
        let physics = bp.get::<Option<LuaTable>>("Physics")?;
        let get = |k: &str, d: Fx| -> LuaResult<Fx> {
            Ok(match &physics {
                Some(p) => p.get::<Option<f64>>(k)?.map(crate::engine::sim::math::from_lua).unwrap_or(d),
                None => d,
            })
        };
        let (x0, z0) = (get("SkirtOffsetX", Fx::ZERO)? - hx, get("SkirtOffsetZ", Fx::ZERO)? - hz);
        Ok(Self { x0, z0, x1: x0 + get("SkirtSizeX", hx * 2)?, z1: z0 + get("SkirtSizeZ", hz * 2)?, half: (hx, hz) })
    }

    /// `at` moved so the footprint starts on a whole cell (its corner
    /// rounded half to even, as moho's occupancy rounds): a 5x5 factory
    /// at x 626 sits as if at 626.5, one at 671 as if at 670.5.
    /// This is why a factory 5 east of a 2x2 generator is refused and one
    /// 6 east is fine (dev/probes probe_ai_build: factory / generator pairs
    /// 4..12 apart all agree).
    fn snapped(&self, at: FxVec3) -> FxVec3 {
        let snap = |v: Fx, half: Fx| Fx::from_num(crate::engine::sim::nav::round_half_even(v - half)) + half;
        FxVec3 { x: snap(at.x, self.half.0), y: at.y, z: snap(at.z, self.half.1) }
    }

    /// Farthest any edge lies from the position.
    fn reach(&self) -> Fx {
        self.x0.abs().max(self.z0.abs()).max(self.x1.abs()).max(self.z1.abs())
    }

    /// Whether the skirts, each at its snapped position, overlap (touching
    /// edges don't).
    fn overlaps(&self, at: FxVec3, other: &Skirt, other_at: FxVec3) -> bool {
        let (at, other_at) = (self.snapped(at), other.snapped(other_at));
        at.x + self.x0 < other_at.x + other.x1
            && other_at.x + other.x0 < at.x + self.x1
            && at.z + self.z0 < other_at.z + other.z1
            && other_at.z + other.z0 < at.z + self.z1
    }
}

/// Every unit blueprint's skirt, read once (placement tests many spots
/// against many structures), and the largest reach, which bounds the
/// neighbour search.
pub struct Skirts {
    by_id: std::collections::BTreeMap<String, Skirt>,
    reach: Fx,
}

impl Skirts {
    fn build(lua: &Lua) -> LuaResult<Self> {
        let reg = lua.app_data_ref::<crate::engine::api::blueprints::BlueprintRegistry>().expect("BlueprintRegistry");
        let mut by_id = std::collections::BTreeMap::new();
        let mut reach = Fx::ZERO;
        for (id, b) in reg.iter(BlueprintKind::Unit) {
            let s = Skirt::of(&b.table)?;
            reach = reach.max(s.reach());
            by_id.insert(id.to_string(), s);
        }
        Ok(Self { by_id, reach })
    }
}

/// Built on first use (blueprints load after registration); set up empty at
/// registration so first use never inserts app data while other app data is
/// borrowed.
#[derive(Default)]
pub struct SkirtCache(std::cell::OnceCell<Skirts>);
crate::engine::api::blueprints::derived_cache!(SkirtCache);

fn with_skirts<R>(lua: &Lua, f: impl FnOnce(&Skirts) -> R) -> LuaResult<R> {
    let cache = lua.app_data_ref::<SkirtCache>().expect("SkirtCache");
    if cache.0.get().is_none() {
        let _ = cache.0.set(Skirts::build(lua)?);
    }
    Ok(f(cache.0.get().expect("skirts")))
}

/// Each unit blueprint's [`Placement`] read so far, by lowercase id. Not
/// saved in keyframes, like [`SkirtCache`]: filling it only reads blueprint
/// fields (no Lua objects are made), so a loaded game refilling it plays
/// the same.
#[derive(Default)]
pub struct PlacementCache(std::cell::RefCell<std::collections::BTreeMap<String, std::rc::Rc<Placement>>>);
crate::engine::api::blueprints::derived_cache!(PlacementCache);

/// Blueprint `bp`'s build skirt relative to its position (x0, z0, x1, z1),
/// if it is a unit blueprint.
pub fn skirt_of(lua: &Lua, bp: &str) -> LuaResult<Option<[f32; 4]>> {
    with_skirts(lua, |s| s.by_id.get(&bp.to_lowercase()).map(|k| [k.x0, k.z0, k.x1, k.z1].map(|v| v.to_num::<f32>())))
}

/// A mobile blueprint's footprint for [`Placement::allows`]: its
/// `Footprint` (registration set it to its footprint class's size and caps,
/// as moho's `FindFootprint` does), with that class's slope and water-depth
/// limits (`SpecFootprints`; the blueprint's own fields when no class has
/// its caps, e.g. aircraft).
fn mobile_footprint(lua: &Lua, bp: &LuaTable) -> LuaResult<(crate::engine::sim::nav::ClassSpec, u32, u32)> {
    let footprint = bp.get::<Option<LuaTable>>("Footprint")?;
    let number = |k: &str| -> LuaResult<Option<f64>> { Ok(match &footprint { Some(f) => f.get::<Option<f64>>(k)?, None => None }) };
    let side = |k: &str| -> LuaResult<u32> { Ok(number(k)?.unwrap_or(1.0).max(1.0) as u32) };
    let (size_x, size_z) = (side("SizeX")?, side("SizeZ")?);
    let caps = number("OccupancyCaps")?.unwrap_or(0.0) as u8;
    let class = lua.app_data_ref::<crate::engine::sim::nav::NavGrid>().and_then(|g| {
        let class = g.class_for(caps, size_x, size_z)?;
        g.classes().get(class.0 as usize).cloned()
    });
    let spec = match class {
        Some(spec) => spec,
        None => {
            let fx = |v: Option<f64>| v.map(crate::engine::sim::math::from_lua);
            crate::engine::sim::nav::ClassSpec {
                name: String::new(),
                size: size_x.max(size_z),
                caps,
                ignore_structures: true,
                max_slope: fx(number("MaxSlope")?),
                min_water_depth: fx(number("MinWaterDepth")?),
                max_water_depth: fx(number("MaxWaterDepth")?),
            }
        }
    };
    Ok((crate::engine::sim::nav::ClassSpec { caps, ..spec }, size_x, size_z))
}

/// A structure blueprint's placement rules, read once so many candidate
/// spots can be tested cheaply (`FindPlaceToBuild` tries hundreds).
pub struct Placement {
    half: (Fx, Fx),
    skirt: Skirt,
    /// `BuildOnLayerCaps`: (land, water or sub, seabed); `None` = no caps
    /// listed.
    layers: Option<(bool, bool, bool)>,
    /// `Footprint.MinWaterDepth`: how deep the water must be over every
    /// skirt sample to build on it.
    min_water_depth: Fx,
    deposit: Option<DepositKind>,
    /// `Physics.MaxGroundVariation` (moho's default 1): how much the ground
    /// under the skirt (or, with `FlattenSkirt`, just around it) may vary.
    max_variation: Fx,
    flatten_skirt: bool,
    /// Built on the water surface (`layer::floats_on_water`): no ground check.
    floats: bool,
    /// A mobile unit (`Physics.MotionType` other than `RULEUMT_None`): its
    /// footprint's layer limits and size (SizeX, SizeZ). Moho checks only
    /// where such a unit can stand ([`Placement::allows`]).
    mobile: Option<(crate::engine::sim::nav::ClassSpec, u32, u32)>,
}

impl Placement {
    /// Whether the structure must stand on a deposit (an extractor or a
    /// hydrocarbon plant).
    pub fn needs_deposit(&self) -> bool {
        self.deposit.is_some()
    }

    /// Blueprint `bp_id`'s placement rules, read from its blueprint once
    /// and kept ([`PlacementCache`]): the AI asks `CanBuildStructureAt`
    /// dozens of times a tick for a handful of blueprints. An unknown
    /// blueprint's error isn't kept (it is raised on every call).
    pub fn of(lua: &Lua, bp_id: &str) -> LuaResult<std::rc::Rc<Self>> {
        let id: std::borrow::Cow<str> = if bp_id.bytes().any(|b| b.is_ascii_uppercase() || !b.is_ascii()) {
            std::borrow::Cow::Owned(bp_id.to_lowercase())
        } else {
            std::borrow::Cow::Borrowed(bp_id)
        };
        if let Some(p) = lua.app_data_ref::<PlacementCache>().and_then(|c| c.0.borrow().get(&*id).cloned()) {
            return Ok(p);
        }
        let p = std::rc::Rc::new(Self::read(lua, &id)?);
        if let Some(c) = lua.app_data_ref::<PlacementCache>() {
            c.0.borrow_mut().insert(id.into_owned(), p.clone());
        }
        Ok(p)
    }

    /// Reads blueprint `bp_id`'s (lowercase) placement rules.
    fn read(lua: &Lua, bp_id: &str) -> LuaResult<Self> {
        let bp = entity::blueprint_table(lua, BlueprintKind::Unit, bp_id)?;
        let half = half_footprint(&bp)?;
        let skirt = Skirt::of(&bp)?;
        let physics = bp.get::<Option<LuaTable>>("Physics")?;
        let mut layers = None;
        let mut deposit = None;
        let (mut max_variation, mut flatten_skirt) = (Fx::ONE, false);
        if let Some(physics) = &physics {
            if let Some(v) = physics.get::<Option<f64>>("MaxGroundVariation")? {
                max_variation = crate::engine::sim::math::from_lua(v);
            }
            flatten_skirt = physics.get::<Option<bool>>("FlattenSkirt")?.unwrap_or(false);
            if !physics.get::<LuaValue>("BuildOnLayerCaps")?.is_nil() {
                let caps = LayerMask::build_caps(&bp)?;
                layers = Some((caps.contains(LayerMask::LAND), caps.intersects(LayerMask::WATER | LayerMask::SUB), caps.contains(LayerMask::SEABED)));
            }
            deposit = match physics.get::<Option<String>>("BuildRestriction")?.as_deref() {
                Some("RULEUBR_OnMassDeposit") => Some(DepositKind::Mass),
                Some("RULEUBR_OnHydrocarbonDeposit") => Some(DepositKind::Hydrocarbon),
                _ => None,
            };
        }
        let floats = crate::engine::sim::layer::floats_on_water(&bp)?;
        let min_water_depth = match bp.get::<Option<LuaTable>>("Footprint")? {
            Some(fp) => fp.get::<Option<f64>>("MinWaterDepth")?.map(crate::engine::sim::math::from_lua).unwrap_or(Fx::ZERO),
            None => Fx::ZERO,
        };
        let mobile = match &physics {
            Some(physics) if physics.get::<Option<String>>("MotionType")?.is_some_and(|m| m != "RULEUMT_None") => Some(mobile_footprint(lua, &bp)?),
            _ => None,
        };
        Ok(Self { half, skirt, layers, deposit, max_variation, flatten_skirt, floats, min_water_depth, mobile })
    }

    /// Half the footprint (x, z): the pad the structure occupies.
    pub fn half(&self) -> (Fx, Fx) {
        self.half
    }

    /// Checks, in order: the footprint lies on the map; the ground (land vs
    /// water) is allowed; the ground is flat enough; deposit-bound buildings
    /// sit on a matching deposit; its skirt overlaps no existing structure's
    /// skirt. Like moho's ("may return false positives"), no pathing check.
    ///
    /// The ground (MohoEngine.dll `OCCUPY_Check` 0x10153ab0), fitted with
    /// no mismatch to ~8,500 real-game cells (dev/probes probe_rf_place*):
    /// the footprint cell is c = round_half_even(pos - size / 2), the skirt
    /// rectangle the whole samples floor(c + SkirtOffset) ..=
    /// floor(c + SkirtOffset + SkirtSize), and the samples tested are that
    /// rectangle, or with `FlattenSkirt` the ring just outside it.
    /// - Land: every sample at or above the water surface, and flat:
    ///   with r = ceil(lo), max(hi - r, r - lo) <= `MaxGroundVariation`
    ///   (not hi - lo: a ring varying by up to ~2 is allowed for 1.0).
    /// - Water: every rectangle sample at least `Footprint.MinWaterDepth`
    ///   under the surface; no flatness for a structure floating on it.
    /// - Seabed: under water at the position, and flat as on land.
    ///
    /// A mobile unit (the cheat menu's spawn ghost, `CanBuildStructureAt`
    /// on one) is judged as `OCCUPY_Check` (0x10153ab0) does when the
    /// blueprint `IsMobile` (vtable +0x10, 0x1010d040: MotionType not
    /// `RULEUMT_None`): only whether its footprint, from cell
    /// round(pos - size / 2), can stand there on a layer of its own
    /// (`OCCUPY_MobileCheck`): a ship on water, a tank on land, an aircraft
    /// anywhere; no flatness or deposit check. Nor on a structure: a tank
    /// blueprint over a generator is refused, a generator over a tank is not
    /// (dev/probes probe_ai_build).
    ///
    /// `reserved`: sites of queued build orders ([`reserved_sites`]),
    /// blocked as a structure there would block.
    pub fn allows(&self, lua: &Lua, pos: FxVec3, reserved: &[(FxVec3, Skirt)]) -> LuaResult<bool> {
        let (hx, hz) = self.half;
        let terrain = lua.app_data_ref::<crate::engine::sim::terrain::Terrain>();
        if let Some(t) = &terrain {
            let (w, h) = (Fx::from_num(t.width), Fx::from_num(t.height));
            if pos.x - hx < Fx::ZERO || pos.z - hz < Fx::ZERO || pos.x + hx > w || pos.z + hz > h {
                return Ok(false);
            }
            if let Some((spec, size_x, size_z)) = &self.mobile {
                let cell = |v: Fx, size: u32| crate::engine::sim::nav::round_half_even(v - Fx::from_num(size) / 2);
                if crate::engine::sim::nav::mobile_layers(t, spec, cell(pos.x, *size_x), cell(pos.z, *size_z), *size_x, *size_z) == 0 {
                    return Ok(false);
                }
            }
        }
        if self.mobile.is_some() {
            drop(terrain);
            return self.clear_of_structures(lua, pos, reserved);
        }
        if let Some(t) = &terrain
            && !self.ground_allows(t, pos)
        {
            return Ok(false);
        }
        let deposits = lua.app_data_ref::<Deposits>();
        let deposits = deposits.as_ref().map(|d| d.list.as_slice()).unwrap_or(&[]);
        if let Some(kind) = self.deposit {
            // Its footprint's cells (from round(pos - size / 2), halves to
            // even) and a deposit's contain one another (OCCUPY_Check ->
            // resources vtable +0x24 / +0x20, 0x10134420): a 1x1 extractor
            // sits on its deposit's very cell, never half on it.
            let cell = |v: Fx, half: Fx| crate::engine::sim::nav::round_half_even(v - half);
            let (x0, z0) = (cell(pos.x, hx), cell(pos.z, hz));
            let (x1, z1) = (x0 + (hx * 2).round().to_num::<i64>(), z0 + (hz * 2).round().to_num::<i64>());
            let on_deposit = deposits.iter().any(|dep| {
                let (dx0, dz0, dx1, dz1) = dep.cells();
                let footprint_holds = x0 <= dx0 && dx1 <= x1 && z0 <= dz0 && dz1 <= z1;
                let deposit_holds = dx0 <= x0 && x1 <= dx1 && dz0 <= z0 && z1 <= dz1;
                dep.kind == kind && (footprint_holds || deposit_holds)
            });
            if !on_deposit {
                return Ok(false);
            }
        } else {
            // Anything else keeps its skirt off deposits, grown by half a
            // cell for mass and 1.5 for hydrocarbon (resources vtable +0x2c,
            // 0x10134630; strict overlap: storages ring an extractor), the
            // skirt at the snapped position (a storage asked for at z 15.0
            // beside a deposit at 16.5 sits at 14.5 and is allowed,
            // dev/probes probe_rf_place A).
            let sp = self.skirt.snapped(pos);
            let (sx0, sz0, sx1, sz1) = (sp.x + self.skirt.x0, sp.z + self.skirt.z0, sp.x + self.skirt.x1, sp.z + self.skirt.z1);
            let on_a_deposit = deposits.iter().any(|dep| {
                let grow = match dep.kind {
                    DepositKind::Mass => Fx::ONE / 2,
                    DepositKind::Hydrocarbon => Fx::from_num(3) / 2,
                };
                let (dx0, dz0, dx1, dz1) = dep.cells();
                let (dx0, dz0, dx1, dz1) = (Fx::from_num(dx0) - grow, Fx::from_num(dz0) - grow, Fx::from_num(dx1) + grow, Fx::from_num(dz1) + grow);
                sx0 < dx1 && dx0 < sx1 && sz0 < dz1 && dz0 < sz1
            });
            if on_a_deposit {
                return Ok(false);
            }
        }
        drop(terrain);
        self.clear_of_structures(lua, pos, reserved)
    }

    /// Whether the ground at `pos` takes the structure (see
    /// [`Placement::allows`]).
    fn ground_allows(&self, t: &crate::engine::sim::terrain::Terrain, pos: FxVec3) -> bool {
        let s = self.skirt.snapped(pos);
        let (x0, z0) = ((s.x + self.skirt.x0).floor().to_num::<i32>(), (s.z + self.skirt.z0).floor().to_num::<i32>());
        let (x1, z1) = ((s.x + self.skirt.x1).floor().to_num::<i32>(), (s.z + self.skirt.z1).floor().to_num::<i32>());
        let (lo, hi) = t.height_range(x0, z0, x1, z1, self.flatten_skirt);
        let flat = || {
            let r = lo.ceil();
            (hi - r).max(r - lo) <= self.max_variation
        };
        let surface = t.water_surface;
        let Some((land, water, seabed)) = self.layers else {
            // No `BuildOnLayerCaps`: no layer rule, only flatness (none
            // floating on water).
            let wet = surface.is_some_and(|w| t.height_at(pos.x, pos.z) < w);
            return (wet && self.floats) || flat();
        };
        if land && surface.is_none_or(|w| lo >= w) && flat() {
            return true;
        }
        let Some(surface) = surface else { return false };
        if water {
            let deepest_ok = surface - self.min_water_depth;
            let rect_hi = if self.flatten_skirt { t.height_range(x0, z0, x1, z1, false).1 } else { hi };
            if rect_hi <= deepest_ok && (self.floats || flat()) {
                return true;
            }
        }
        seabed && t.height_at(pos.x, pos.z) < surface && flat()
    }

    /// Whether the skirt at `pos` overlaps no live structure's skirt and no
    /// site in `reserved`.
    fn clear_of_structures(&self, lua: &Lua, pos: FxVec3, reserved: &[(FxVec3, Skirt)]) -> LuaResult<bool> {
        if reserved.iter().any(|(at, other)| self.skirt.overlaps(pos, other, *at)) {
            return Ok(false);
        }
        let structure = crate::engine::api::categories::domain(lua)?.named.get("STRUCTURE").cloned();
        let blocked = with_skirts(lua, |skirts| {
            let w = entity::world(lua);
            let r = self.skirt.reach() + skirts.reach;
            let mut ids = Vec::new();
            w.unit_candidates(pos.x - r, pos.z - r, pos.x + r, pos.z + r, &mut ids);
            ids.into_iter().filter_map(|id| w.get(id)).any(|e| {
                let is_structure = match (&structure, e.category_index) {
                    (Some(s), Some(c)) => s.contains(c),
                    _ => false,
                };
                if e.destroyed || e.kind != EntityKind::Unit || !is_structure {
                    return false;
                }
                match skirts.by_id.get(&e.cold.blueprint_id) {
                    Some(other) => self.skirt.overlaps(pos, other, e.position()),
                    None => false,
                }
            })
        })?;
        Ok(!blocked)
    }
}

/// Could `bp_id` be built at `pos`, by structures alone (a builder starting
/// its own order)? See [`Placement::allows`].
pub fn can_build_at(lua: &Lua, bp_id: &str, pos: FxVec3) -> LuaResult<bool> {
    Placement::of(lua, bp_id)?.allows(lua, pos, &[])
}

/// Could `army` place `bp_id` at `pos`, its own queued build orders' sites
/// counting as taken ([`reserved_sites`])? What the brain's
/// `CanBuildStructureAt` asks. (The build preview's answer leaves them out:
/// the interface tests its own army's plans itself, `frame.rs`
/// `queued_in_way`, as it knows of those the sim hasn't been given yet.)
pub fn can_place_at(lua: &Lua, army: Option<u32>, bp_id: &str, pos: FxVec3) -> LuaResult<bool> {
    let placement = Placement::of(lua, bp_id)?;
    let reserved = reserved_sites(lua, army)?;
    placement.allows(lua, pos, &reserved)
}

/// The sites of `army`'s queued build orders (`BuildMobile`, current or
/// further back), each with its blueprint's skirt: moho reserves them, so
/// `CanBuildStructureAt` is false on the site of an engineer's first (not
/// yet reached) and second (queued) build (dev/probes probe_ai_build), and
/// the AI doesn't queue the same extractor twice. Which armies' orders
/// count beyond the asker's own isn't probed; ours counts only its own.
pub fn reserved_sites(lua: &Lua, army: Option<u32>) -> LuaResult<Vec<(FxVec3, Skirt)>> {
    let Some(army) = army else { return Ok(Vec::new()) };
    let Some(commands) = lua.app_data_ref::<crate::engine::sim::command::Commands>() else { return Ok(Vec::new()) };
    let sites: Vec<(FxVec3, &str)> = {
        let w = entity::world(lua);
        commands
            .pending_builds()
            .filter(|c| c.units.first().and_then(|&u| w.get(u)).is_some_and(|e| e.army == Some(army)))
            .filter_map(|c| match (c.target, &c.blueprint) {
                (crate::engine::sim::command::CommandTarget::Ground(p), Some(bp)) => Some((p, bp.as_str())),
                _ => None,
            })
            .collect()
    };
    if sites.is_empty() {
        return Ok(Vec::new());
    }
    with_skirts(lua, |skirts| sites.into_iter().filter_map(|(p, bp)| skirts.by_id.get(bp).map(|s| (p, *s))).collect())
}

impl Skirt {
    /// The skirts touch along an edge (shared length > 0) or overlap; corner
    /// contact alone isn't adjacency.
    fn touches(&self, at: FxVec3, other: &Skirt, other_at: FxVec3) -> bool {
        let (ax0, ax1, az0, az1) = (at.x + self.x0, at.x + self.x1, at.z + self.z0, at.z + self.z1);
        let (bx0, bx1, bz0, bz1) = (other_at.x + other.x0, other_at.x + other.x1, other_at.z + other.z0, other_at.z + other.z1);
        let x_overlap = ax0.max(bx0) < ax1.min(bx1);
        let z_overlap = az0.max(bz0) < az1.min(bz1);
        let x_touch = ax0.max(bx0) <= ax1.min(bx1);
        let z_touch = az0.max(bz0) <= az1.min(bz1);
        (x_overlap && z_touch) || (z_overlap && x_touch)
    }
}

/// Finished structures of `id`'s army whose build skirts touch `id`'s
/// (moho's adjacency: storages ring an extractor two cells out and still
/// count), in id order; none while `id` itself is unfinished (an unfinished
/// structure never hears `OnAdjacentTo`, so destroying one parts from
/// nothing: dev/probes probe_unit_build G4).
///
/// `dying`: `id` is being destroyed, and structures destroyed with it whose
/// turn hasn't come yet still count (two made structures destroyed together
/// part from each other once, probe_unit_build G1).
pub fn adjacent_structures(lua: &Lua, id: crate::engine::sim::entity::EntityId, dying: bool) -> LuaResult<Vec<crate::engine::sim::entity::EntityId>> {
    let structure = crate::engine::api::categories::domain(lua)?.named.get("STRUCTURE").cloned();
    let being_built = crate::engine::sim::unit_state::UnitStates::index("BeingBuilt").expect("unit state");
    let is_finished_structure = |e: &crate::engine::sim::entity::Entity| {
        let structure = match (&structure, e.category_index) {
            (Some(s), Some(c)) => e.kind == EntityKind::Unit && s.contains(c),
            _ => false,
        };
        structure && e.fraction_complete >= Fx::ONE && e.unit.as_deref().is_some_and(|u| !u.states.contains(being_built))
    };
    with_skirts(lua, |skirts| {
        let w = entity::world(lua);
        let Some(me) = w.get(id).filter(|e| is_finished_structure(e)) else { return Vec::new() };
        let Some(mine) = skirts.by_id.get(&me.cold.blueprint_id) else { return Vec::new() };
        let (pos, army) = (me.position(), me.army);
        let r = mine.reach() + skirts.reach;
        let mut ids = Vec::new();
        w.unit_candidates(pos.x - r, pos.z - r, pos.x + r, pos.z + r, &mut ids);
        let queued: Vec<crate::engine::sim::entity::EntityId> = if dying { w.queued_destroys().collect() } else { Vec::new() };
        ids.extend(queued.iter().copied());
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter()
            .filter(|&o| o != id)
            .filter(|&o| {
                w.get(o).filter(|e| (!e.destroyed || queued.contains(&o)) && e.army == army && is_finished_structure(e)).is_some_and(|e| {
                    skirts.by_id.get(&e.cold.blueprint_id).is_some_and(|theirs| mine.touches(pos, theirs, e.position()))
                })
            })
            .collect()
    })
}

/// Parsed `Economy.BuildableCategory` per builder blueprint (builders ask
/// repeatedly; parse each blueprint's expressions once).
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct BuildableCache(std::collections::BTreeMap<String, crate::engine::sim::category::CategorySet>);
crate::engine::api::blueprints::derived_cache!(BuildableCache);

/// What blueprint `bp_id` can build at all (its `BuildableCategory` union).
pub(crate) fn buildable(lua: &Lua, bp_id: &str) -> LuaResult<crate::engine::sim::category::CategorySet> {
    if let Some(set) = lua.app_data_ref::<BuildableCache>().and_then(|c| c.0.get(bp_id).cloned()) {
        return Ok(set);
    }
    let domain = crate::engine::api::categories::domain(lua)?;
    let mut set = crate::engine::sim::category::CategorySet::empty(domain.len());
    if let Ok(bp) = entity::blueprint_table(lua, BlueprintKind::Unit, bp_id)
        && let Some(econ) = bp.get::<Option<LuaTable>>("Economy")?
        && let Some(list) = econ.get::<Option<LuaTable>>("BuildableCategory")? {
        for expr in list.sequence_values::<String>() {
            match domain.parse(&expr?) {
                Ok(s) => set = set.union(&s),
                Err(e) => tracing::warn!(bp_id, "bad BuildableCategory: {e}"),
            }
        }
    }
    if let Some(mut c) = lua.app_data_mut::<BuildableCache>() {
        c.0.insert(bp_id.to_owned(), set.clone());
    }
    Ok(set)
}

/// Can unit `builder` build blueprint `target`? Its `BuildableCategory`,
/// minus the unit's and its army's build restrictions.
pub fn can_build(lua: &Lua, builder: crate::engine::sim::entity::EntityId, target: &str) -> LuaResult<bool> {
    can_build_as(lua, builder, None, target)
}

/// Could unit `builder` ever build blueprint `target`: [`can_build`] without
/// the unit's own build restrictions, which an upgrade takes away. FAF's
/// construction panel offers a commander what its running and queued
/// upgrades will allow (`ModifyBuildablesForACU`), to be queued behind them.
pub fn could_build(lua: &Lua, builder: crate::engine::sim::entity::EntityId, target: &str) -> LuaResult<bool> {
    allowed(lua, builder, None, target, false)
}

/// [`can_build`], by blueprint `as_bp`'s `BuildableCategory` in place of
/// the unit's own when given (what it will be once its queued upgrades are
/// done, [`queued_blueprint`]).
fn can_build_as(lua: &Lua, builder: crate::engine::sim::entity::EntityId, as_bp: Option<&str>, target: &str) -> LuaResult<bool> {
    allowed(lua, builder, as_bp, target, true)
}

/// [`can_build_as`], the unit's own build restrictions counted only with
/// `unit_restrictions`.
fn allowed(lua: &Lua, builder: crate::engine::sim::entity::EntityId, as_bp: Option<&str>, target: &str, unit_restrictions: bool) -> LuaResult<bool> {
    let Some(index) = crate::engine::api::categories::domain(lua)?.index_of(&target.to_lowercase()) else { return Ok(false) };
    let (bp_id, army, unit_restricted) = {
        let w = entity::world(lua);
        let Some(e) = w.get(builder).filter(|e| !e.destroyed) else { return Ok(false) };
        let restricted = unit_restrictions && e.unit.as_deref().and_then(|u| u.build_restrictions.as_ref()).is_some_and(|r| r.contains(index));
        (as_bp.map_or_else(|| e.cold.blueprint_id.clone(), str::to_owned), e.army, restricted)
    };
    if unit_restricted || !buildable(lua, &bp_id)?.contains(index) {
        return Ok(false);
    }
    let army_restricted = army.is_some_and(|a| {
        lua.app_data_ref::<crate::engine::sim::army::Armies>()
            .and_then(|armies| armies.get(a).and_then(|a| a.build_restrictions.as_ref().map(|r| r.contains(index))))
            .unwrap_or(false)
    });
    Ok(!army_restricted)
}

/// Is blueprint `target` an upgrade of a unit of blueprint `from`? FAF's
/// rule (`StructureUnit.OnStartBuild`, the same as its construction
/// panel's), where `'none'` or nothing means unset: `target`'s
/// `General.UpgradesFrom` is `from` or `from`'s `UpgradesTo`, or its
/// `UpgradesFromBase` is `from` or `from`'s own `UpgradesFromBase` (mods'
/// upgrades). Moho's order check (MohoEngine.dll 0x102caac7..0x102cacb1,
/// static read) compares the same fields (`UpgradesTo` +0x184,
/// `UpgradesFrom` +0x1a0, `UpgradesFromBase` +0x1bc, against the string
/// "none"); its exact branches (it also wants `from`'s `UpgradesTo` set,
/// and tests a field at +0x1d8 first) aren't confirmed, so ours is FAF's.
pub fn is_upgrade(lua: &Lua, from: &str, target: &str) -> LuaResult<bool> {
    let general = |id: &str| -> LuaResult<[Option<String>; 3]> {
        let Ok(bp) = entity::blueprint_table(lua, BlueprintKind::Unit, id) else { return Ok([None, None, None]) };
        let Some(g) = bp.get::<Option<LuaTable>>("General")? else { return Ok([None, None, None]) };
        let field = |k: &str| -> LuaResult<Option<String>> {
            Ok(g.get::<Option<String>>(k)?.map(|s| s.to_lowercase()).filter(|s| !s.is_empty() && s != "none"))
        };
        Ok([field("UpgradesFrom")?, field("UpgradesTo")?, field("UpgradesFromBase")?])
    };
    let from = from.to_lowercase();
    let [t_from, _, t_base] = general(&target.to_lowercase())?;
    let [_, f_to, f_base] = general(&from)?;
    let named = |field: &Option<String>, by: &Option<String>| field.is_some() && field == by;
    let from = Some(from);
    Ok(named(&t_from, &from) || named(&t_from, &f_to) || named(&t_base, &from) || named(&t_base, &f_base))
}

/// The blueprint unit `unit` will be when an order queued now comes up:
/// its last queued `Upgrade`'s, else its own (as moho's
/// `GetUnitCommandData` offers what the last queued upgrade builds,
/// MohoEngine.dll 0x10406b10; FAF's panel queues an extractor's T2 and T3
/// upgrades together, and a T2 factory's units behind its upgrade).
pub fn queued_blueprint(lua: &Lua, unit: crate::engine::sim::entity::EntityId) -> Option<String> {
    use crate::engine::sim::command::{CommandKind, Commands};
    let upgrade = lua.app_data_ref::<Commands>().and_then(|c| c.queue(unit).filter(|o| o.kind == CommandKind::Upgrade).filter_map(|o| o.blueprint.clone()).last());
    upgrade.or_else(|| entity::world(lua).get(unit).filter(|e| !e.destroyed).map(|e| e.cold.blueprint_id.clone()))
}

/// May unit `builder` take a factory build of `target` queued behind what
/// it has now: [`can_build`] as the blueprint it will be by then
/// ([`queued_blueprint`]).
pub fn can_build_queued(lua: &Lua, builder: crate::engine::sim::entity::EntityId, target: &str) -> LuaResult<bool> {
    let Some(from) = queued_blueprint(lua, builder) else { return Ok(false) };
    can_build_as(lua, builder, Some(&from), target)
}

/// May unit `builder` take an `Upgrade` order to blueprint `target`, queued
/// behind what it has now: as the blueprint it will be by then
/// ([`queued_blueprint`]), it can build it and `target` is an upgrade of it
/// ([`is_upgrade`]). Anything else run as an upgrade is built in place on
/// top of the unit, and FAF's script, not taking it for an upgrade, never
/// removes the old one (issue #189: two factories on one spot). As the
/// upgrade starts the unit is that blueprint (an upgrade done hands its
/// queue on), so the same check holds then.
pub fn can_upgrade(lua: &Lua, builder: crate::engine::sim::entity::EntityId, target: &str) -> LuaResult<bool> {
    let Some(from) = queued_blueprint(lua, builder) else { return Ok(false) };
    Ok(can_build_as(lua, builder, Some(&from), target)? && is_upgrade(lua, &from, target)?)
}

/// [`can_upgrade`] for the upgrade the unit is starting now, as its own
/// blueprint (the order is in its queue, so [`queued_blueprint`] would be
/// the target itself).
pub fn can_upgrade_now(lua: &Lua, builder: crate::engine::sim::entity::EntityId, target: &str) -> LuaResult<bool> {
    let Some(from) = entity::world(lua).get(builder).filter(|e| !e.destroyed).map(|e| e.cold.blueprint_id.clone()) else { return Ok(false) };
    Ok(can_build(lua, builder, target)? && is_upgrade(lua, &from, target)?)
}

/// What unit `builder` could build by its blueprint but may not now (its own
/// and its army's build restrictions), as sorted blueprint ids: the
/// interface subtracts these from `BuildableCategory` (locked tech tabs).
///
/// Takes the unit's blueprint, army and own restrictions rather than its id:
/// the snapshot calls this while holding the entity world.
pub fn restricted_buildable(lua: &Lua, bp_id: &str, army: Option<u32>, unit_restrictions: Option<crate::engine::sim::category::CategorySet>) -> LuaResult<Vec<String>> {
    let all = buildable(lua, bp_id)?;
    let army_restrictions = army.and_then(|a| lua.app_data_ref::<crate::engine::sim::army::Armies>().and_then(|armies| armies.get(a).and_then(|a| a.build_restrictions.clone())));
    let mut restricted = match (unit_restrictions, army_restrictions) {
        (Some(u), Some(a)) => u.union(&a),
        (Some(r), None) | (None, Some(r)) => r,
        (None, None) => return Ok(Vec::new()),
    };
    restricted = restricted.intersection(&all);
    let domain = crate::engine::api::categories::domain(lua)?;
    let mut ids: Vec<String> = restricted.iter().map(|i| domain.id(i).to_lowercase()).collect();
    ids.sort_unstable();
    Ok(ids)
}

/// Builder types that place on resource deposits instead of template points.
const RESOURCE_TYPES: &[&str] = &["Resource", "T1Resource", "T2Resource", "T3Resource", "T1HydroCarbon"];

/// `CAiBrain:FindPlaceToBuild`, following its engine annotation: candidate
/// points (template points with builder type `ty`, offset by the start
/// location when `relative`; or every matching deposit for resource types)
/// are tried nearest first, ties in template order; the first one the
/// structure can be built at (and, if `ignore_threat_over > 0`, with enemy
/// anti-surface threat below it) wins.
fn find_place_to_build(
    lua: &Lua,
    army: u32,
    ty: &str,
    structure: &str,
    templates: &LuaTable,
    relative: bool,
    builder: Option<crate::engine::sim::entity::EntityId>,
    over: Option<(f64, f64)>,
    ignore_threat_over: f64,
) -> LuaResult<Option<shapes::List<f64>>> {
    use crate::engine::sim::math::FxVec2;
    let start = match over {
        Some((x, z)) => FxVec2::from_f64(x, z),
        None => lua.app_data_ref::<crate::engine::sim::army::Armies>().and_then(|a| a.get(army).and_then(|a| a.start)).unwrap_or_default(),
    };
    let target = match (over, builder.and_then(|b| entity::world(lua).get(b).map(|e| e.position()))) {
        (Some((x, z)), _) => FxVec2::from_f64(x, z),
        (None, Some(p)) => FxVec2 { x: p.x, z: p.z },
        (None, None) => start,
    };
    let placement = Placement::of(lua, structure)?;
    // (Sites of the army's queued builds count as taken, as for
    // `CanBuildStructureAt`; inferred for this call.)
    let reserved = reserved_sites(lua, Some(army))?;
    let threat_ok = |p: FxVec3| -> LuaResult<bool> {
        if ignore_threat_over <= 0.0 {
            return Ok(true);
        }
        let mut map = match lua.app_data_mut::<crate::engine::sim::threat::ThreatMap>() {
            Some(m) => m,
            None => return Ok(true),
        };
        crate::engine::api::threat::refresh(lua, &mut map);
        let armies = lua.app_data_ref::<crate::engine::sim::army::Armies>().expect("Armies");
        let enemy = |a: u32| armies.alliance(army, a) == crate::engine::sim::army::Alliance::Enemy;
        let t = map.threat_at(p, 0, crate::engine::sim::threat::ThreatType::AntiSurface, army, &enemy);
        Ok(t < crate::engine::sim::math::from_lua(ignore_threat_over))
    };
    let dist2 = |x: Fx, z: Fx, from: FxVec2| {
        let (dx, dz) = (x - from.x, z - from.z);
        dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz))
    };
    let height = |x: Fx, z: Fx| lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().map_or(Fx::ZERO, |t| t.height_at(x, z));

    if RESOURCE_TYPES.contains(&ty) {
        let hydro = crate::engine::api::categories::domain(lua)?
            .named
            .get("HYDROCARBON")
            .zip(crate::engine::api::categories::domain(lua)?.index_of(&structure.to_lowercase()))
            .is_some_and(|(set, i)| set.contains(i));
        let kind = if hydro { DepositKind::Hydrocarbon } else { DepositKind::Mass };
        let mut spots: Vec<(Fx, usize, FxVec3)> = lua
            .app_data_ref::<Deposits>()
            .map(|d| d.list.iter().enumerate().filter(|(_, dep)| dep.kind == kind).map(|(i, dep)| (dist2(dep.position.x, dep.position.z, start), i, dep.position)).collect())
            .unwrap_or_default();
        spots.sort_by_key(|&(d, i, _)| (d, i));
        for (_, _, p) in spots {
            if placement.allows(lua, p, &reserved)? && threat_ok(p)? {
                let (x, z) = if relative { (p.x - start.x, p.z - start.z) } else { (p.x, p.z) };
                return location(lua, x, z).map(|t| Some(shapes::List::new(t)));
            }
        }
        return Ok(None);
    }

    // (distance, template order, template x/z, world position)
    let mut spots: Vec<(Fx, usize, (f64, f64), FxVec3)> = Vec::new();
    let mut order = 0;
    for tpl in templates.clone().sequence_values::<LuaTable>() {
        let tpl = tpl?;
        let Some(types) = tpl.raw_get::<Option<LuaTable>>(1)? else { continue };
        if !types.sequence_values::<String>().any(|t| t.is_ok_and(|t| t == ty)) {
            continue;
        }
        for point in tpl.sequence_values::<LuaValue>().skip(1) {
            let LuaValue::Table(point) = point? else { continue };
            let (px, pz) = (point.raw_get::<Option<f64>>(1)?.unwrap_or(0.0), point.raw_get::<Option<f64>>(2)?.unwrap_or(0.0));
            let mut x = crate::engine::sim::math::from_lua(px);
            let mut z = crate::engine::sim::math::from_lua(pz);
            if relative {
                x += start.x;
                z += start.z;
            }
            spots.push((dist2(x, z, target), order, (px, pz), FxVec3 { x, y: height(x, z), z }));
            order += 1;
        }
    }
    spots.sort_by_key(|&(d, i, ..)| (d, i));
    for (_, _, (px, pz), p) in spots {
        if placement.allows(lua, p, &reserved)? && threat_ok(p)? {
            // Template coordinates: relative to the start when `relative`.
            return location(lua, crate::engine::sim::math::from_lua(px), crate::engine::sim::math::from_lua(pz)).map(|t| Some(shapes::List::new(t)));
        }
    }
    Ok(None)
}

/// A `FindPlaceToBuild` result: `{x, z, 0}`. The third element is always 0
/// in the real game (dev/probes probe_ai_build, 17 positions), though
/// `aibuildstructures.lua` calls it `{x, z, dist}`; FAF's
/// `BuildToNormalLocation` reads `[1]`/`[2]` and adds the reference point
/// itself when `relative`.
fn location(lua: &Lua, x: Fx, z: Fx) -> LuaResult<LuaTable> {
    let t = lua.create_table_with_capacity(3, 0)?;
    t.raw_set(1, x.to_num::<f64>())?;
    t.raw_set(2, z.to_num::<f64>())?;
    t.raw_set(3, 0.0)?;
    Ok(t)
}

/// Growths of the square [`near_spot_offsets`] searches by default (to
/// 20 steps each way).
pub(crate) const NEAR_SPOT_RINGS: i32 = 20;
/// Gap [`create_unit_near_spot`] keeps between a new structure's footprint
/// and any unit's (inferred).
const NEAR_SPOT_CLEARANCE: i32 = 2;

/// Where moho's `CreateUnitNearSpot` search starts (`BuildStructure` snaps
/// by `construction::snap_site` instead, which agrees for the even points
/// probed but keeps an extractor on an odd deposit): `2 * floor(v / 2) + 0.5` on each axis (the real
/// game queues a generator asked at 0, 0.3 or 0.7 at 0.5, at 3 at 2.5, at -5
/// at -5.5, and makes one there: dev/probes probe_re2_build BS, NEAR).
pub(crate) fn near_spot_first(v: Fx) -> Fx {
    (v / 2).floor() * 2 + Fx::ONE / 2
}

/// The order moho's near-spot searches try spots in, as (x, z) steps from
/// the first: (0, 0), then a square grown a side at a time, the negative
/// side first ({-1, 0}, {-1..1}, {-2..1}, {-2..2}, ...), each growth's new
/// cells x-major (x ascending, then z). Fitted to the real game's choices
/// (dev/probes probe_re2_build NEAR, BS: the generators' -1,-1, -1,0, 0,-1,
/// -1,1, 0,1, 1,-1 ...; a blocked north-west goes to -1,1).
pub(crate) fn near_spot_offsets(rings: i32) -> Vec<(i32, i32)> {
    let side = (2 * rings + 1).max(1) as usize;
    let mut out = Vec::with_capacity(side * side);
    out.push((0, 0));
    let (mut lo, mut hi) = (0, 0);
    for g in 0..2 * rings {
        let (plo, phi) = (lo, hi);
        if g % 2 == 0 {
            lo -= 1;
        } else {
            hi += 1;
        }
        for x in lo..=hi {
            for z in lo..=hi {
                if !(plo..=phi).contains(&x) || !(plo..=phi).contains(&z) {
                    out.push((x, z));
                }
            }
        }
    }
    out
}

/// `CreateUnitNearSpot`'s step between spots: 2 for a mobile unit; for a
/// structure its skirt plus 2, rounded down to even, at most 8 (the real
/// game's steps: wall 2, T1 generator 4, land factory 8, tank 2; dev/probes
/// probe_re2_build NEAR). Fitted to those four; a request off the whole
/// numbers steps the skirt plus 1 instead (`create_unit_near_spot`).
fn near_spot_step(placement: &Placement) -> Fx {
    if placement.mobile.is_some() {
        return Fx::from_num(2);
    }
    let size = (placement.skirt.x1 - placement.skirt.x0).max(placement.skirt.z1 - placement.skirt.z0);
    (((size + Fx::from_num(2)) / 2).floor() * 2).clamp(Fx::from_num(2), Fx::from_num(8))
}

/// `CreateUnitNearSpot`'s first spot on one axis: `floor(v) + 0.5` for a
/// request off the whole numbers, else as [`near_spot_first`] (the real
/// game's generator asked at +1.25, +1.5 or +1.75 from an even point went
/// to +1.5, at +1.0 to +0.5, at +0.25..0.75 to +0.5: dev/probes probe_re3_ai
/// NS2; the near-spot rule had put all of them at +0.5).
fn near_unit_first(v: Fx) -> Fx {
    if v.frac() == Fx::ZERO { near_spot_first(v) } else { v.floor() + Fx::ONE / 2 }
}

/// `CreateUnitNearSpot`'s search for a request off the whole numbers: the
/// step is the structure's skirt plus 1 (2..8; a T1 generator 3, a wall 2,
/// a land factory and a T3 generator 8), and the spots go a ring at a time
/// round the first, each ring's cells x-major (x ascending, then z). The
/// real game's generator asked at (0.3, 0.7) went to 0.5,0.5 -2.5,-2.5
/// -2.5,0.5 -2.5,3.5 0.5,-2.5 0.5,3.5 (dev/probes probe_re3_ai NS). (An odd
/// whole-number request gives patterns not decoded; it keeps the on-grid
/// search.)
fn near_unit_ring_offsets(rings: i32) -> Vec<(i32, i32)> {
    let side = (2 * rings + 1).max(1) as usize;
    let mut out = Vec::with_capacity(side * side);
    out.push((0, 0));
    for r in 1..=rings {
        for x in -r..=r {
            for z in -r..=r {
                if x.abs() == r || z.abs() == r {
                    out.push((x, z));
                }
            }
        }
    }
    out
}

/// Spawns `bp` finished for `army` at `pos`, ground height, facing north.
fn spawn_at(lua: &Lua, bp: &str, army: u32, x: Fx, z: Fx) -> LuaResult<Obj<moho::Unit>> {
    let y = lua.app_data_ref::<crate::engine::sim::terrain::Terrain>().map_or(Fx::ZERO, |t| t.height_at(x, z));
    crate::engine::api::unit::spawn_unit(lua, bp, army, FxVec3 { x, y, z }, crate::engine::sim::math::FxQuat::IDENTITY)
}

/// `CAiBrain:CreateResourceBuildingNearest(bp, x, z)` (the prebuilt base's
/// extractors): `bp` finished on the free deposit of its kind (mass unless
/// it builds on hydrocarbon) nearest the point, ties in map order; nil if
/// none is free.
fn create_resource_building_nearest(lua: &Lua, army: u32, bp: &str, x: Fx, z: Fx) -> LuaResult<Option<Obj<moho::Unit>>> {
    let placement = Placement::of(lua, bp)?;
    let kind = placement.deposit.unwrap_or(DepositKind::Mass);
    let mut spots: Vec<(Fx, usize, FxVec3)> = lua
        .app_data_ref::<Deposits>()
        .map(|d| {
            d.list
                .iter()
                .enumerate()
                .filter(|(_, dep)| dep.kind == kind)
                .map(|(i, dep)| {
                    let (dx, dz) = (dep.position.x - x, dep.position.z - z);
                    (dx.saturating_mul(dx).saturating_add(dz.saturating_mul(dz)), i, dep.position)
                })
                .collect()
        })
        .unwrap_or_default();
    spots.sort_by_key(|&(d, i, _)| (d, i));
    for (_, _, p) in spots {
        if placement.allows(lua, p, &[])? {
            return spawn_at(lua, bp, army, p.x, p.z).map(Some);
        }
    }
    Ok(None)
}

/// Whether the entity is a STRUCTURE (placement already keeps skirts apart).
fn is_structure(lua: &Lua, e: &crate::engine::sim::entity::Entity) -> bool {
    crate::engine::api::categories::domain(lua).ok().and_then(|d| d.named.get("STRUCTURE").cloned()).zip(e.category_index).is_some_and(|(s, c)| s.contains(c))
}

/// `CAiBrain:CreateUnitNearSpot(bp, x, z)` (the prebuilt base's factory and
/// generators): `bp` finished at the first spot of moho's near-spot search
/// ([`near_spot_first`], [`near_spot_offsets`], [`near_spot_step`]) where
/// it can be built and no unit stands within [`NEAR_SPOT_CLEARANCE`] of its
/// footprint (so the commander isn't walled in at the start spot); nil if
/// none.
fn create_unit_near_spot(lua: &Lua, army: u32, bp: &str, x: Fx, z: Fx) -> LuaResult<Option<Obj<moho::Unit>>> {
    let placement = Placement::of(lua, bp)?;
    let (hx, hz) = placement.half;
    let off_grid = x.frac() != Fx::ZERO || z.frac() != Fx::ZERO;
    let (fx, fz) = (near_unit_first(x), near_unit_first(z));
    let (step, offsets) = if off_grid && placement.mobile.is_none() {
        let size = (placement.skirt.x1 - placement.skirt.x0).max(placement.skirt.z1 - placement.skirt.z0);
        ((size + Fx::ONE).clamp(Fx::from_num(2), Fx::from_num(8)), near_unit_ring_offsets(NEAR_SPOT_RINGS))
    } else {
        (near_spot_step(&placement), near_spot_offsets(NEAR_SPOT_RINGS))
    };
    let mut ids = Vec::new();
    for (dx, dz) in offsets {
        let (cx, cz) = (fx + step * Fx::from_num(dx), fz + step * Fx::from_num(dz));
        let p = FxVec3 { x: cx, y: Fx::ZERO, z: cz };
        if !placement.allows(lua, p, &[])? {
            continue;
        }
        let occupied = {
            let w = entity::world(lua);
            ids.clear();
            w.unit_candidates(cx - hx - Fx::from_num(4), cz - hz - Fx::from_num(4), cx + hx + Fx::from_num(4), cz + hz + Fx::from_num(4), &mut ids);
            ids.iter().filter_map(|&id| w.get(id)).any(|e| {
                let r = e.unit.as_deref().map_or(Fx::ZERO, |u| u.radius);
                let q = e.position();
                if e.destroyed || e.kind != EntityKind::Unit || is_structure(lua, e) {
                    return false;
                }
                // A mobile unit only keeps off another's centre: the real
                // tanks skip the spots 2 from one and take the diagonals,
                // 2.8 away (dev/probes probe_re2_build NEAR; the threshold
                // between is inferred).
                if placement.mobile.is_some() {
                    let (ex, ez) = (q.x - cx, q.z - cz);
                    return ex.saturating_mul(ex).saturating_add(ez.saturating_mul(ez)) < Fx::from_num(5);
                }
                let gap = r + Fx::from_num(NEAR_SPOT_CLEARANCE);
                (q.x - cx).abs() < hx + gap && (q.z - cz).abs() < hz + gap
            })
        };
        if !occupied {
            return spawn_at(lua, bp, army, cx, cz).map(Some);
        }
    }
    Ok(None)
}

pub fn register(lua: &Lua) -> LuaResult<()> {
    for (name, doc, f) in [
        (
            "CreateResourceBuildingNearest",
            "Creates blueprint `bp` for the brain's army at the free resource spot nearest `(x, z)`; the unit, or nil if there is none.",
            create_resource_building_nearest as fn(&Lua, u32, &str, Fx, Fx) -> LuaResult<Option<Obj<moho::Unit>>>,
        ),
        (
            "CreateUnitNearSpot",
            "Creates blueprint `bp` for the brain's army on the free spot nearest `(x, z)`; the unit, or nil if there is none.",
            create_unit_near_spot,
        ),
    ] {
        crate::lua_api::add_class_fn(
            lua,
            moho::AIBrain::CLASS,
            name,
            Some(&[Some("this"), Some("bp"), Some("x"), Some("z")]),
            doc,
            Status::Implemented,
            move |lua, (brain, bp, x, z): (Obj<moho::AIBrain>, String, f64, f64)| {
                let crate::engine::api::army::ArmyHandle(army) = crate::engine::api::script_object::handle(&brain)?;
                f(lua, army, &bp, crate::engine::sim::math::from_lua(x), crate::engine::sim::math::from_lua(z))
            },
        )?;
    }
    lua_fn!(lua, global,
        /// `ArmyInitializePrebuiltUnits(army)`: the army's brain spawns its
        /// prebuilt base (`OnSpawnPreBuiltUnits`). Moho calls simInit's
        /// `InitializePrebuiltUnits(name)`, which calls this, for each army when
        /// the `PrebuiltUnits` option is on (see `session::start`).
        ArmyInitializePrebuiltUnits = |lua, army: shapes::Army| {
            let index = crate::engine::api::army::resolve_army(lua, &army)?;
            if let LuaValue::Table(brain) = crate::engine::api::army::brain(lua, index)? {
                AIBrainCallbacks::on_spawn_pre_built_units(lua, &brain, "brain")?;
            }
            Ok(())
        })?;
    lua.set_app_data(BuildableCache::default());
    lua.set_app_data(SkirtCache::default());
    lua.set_app_data(PlacementCache::default());
    lua_method!(lua, moho::AIBrain,
        /// Finds a place to build structure `structure` from the faction's build templates; `builder`
        /// (a unit, a bool or nil) is what to stay close to.
        FindPlaceToBuild = |lua, (brain, ty, structure, templates, relative, builder, _ignore_alliance, ox, oz, ignore_threat_over): (Obj<moho::AIBrain>, String, String, shapes::List<shapes::List<LuaValue>>, Option<bool>, shapes::UnitOrBool, LuaValue, Option<f64>, Option<f64>, Option<f64>)| {
            let crate::engine::api::army::ArmyHandle(army) = crate::engine::api::script_object::handle(&brain)?;
            // `closeToBuilder`: FAF passes a unit, a bool or nil here.
            let builder = match &*builder {
                LuaValue::Table(t) => entity::entity_id(t).ok(),
                _ => None,
            };
            let over = oz.map(|z| (ox.unwrap_or(0.0), z));
            find_place_to_build(lua, army, &ty, &structure, &templates, relative.unwrap_or(false), builder, over, ignore_threat_over.unwrap_or(0.0))
        },
    )?;
    lua_method!(lua, moho::AIBrain,
        /// For each line of the template's squads (`{ name, plan, { unitId,
        /// min, max, squad, formation }, ... }`), the first factory of
        /// `factories` that can build its unit: one factory per line
        /// (dev/probes probe_ai_build: `{fac1, fac1}` for a two-line
        /// template both factories can build); nil if any line has none.
        /// A template that isn't a table gives nil (LOUD passes `false` for
        /// a faction's empty template), as moho's (MohoEngine.dll
        /// 0x1017d514: not `IsTable`, `PushNil`). `factories` is optional,
        /// as in the real game's binding (2..3 arguments, dev/probes
        /// probe_api_arity); without it, nil (inferred).
        CanBuildPlatoon = |lua, (_brain, template, factories): (Obj<moho::AIBrain>, shapes::Loose<shapes::PlatoonTemplate>, Option<shapes::List<Obj<moho::Unit>>>)| {
            let LuaValue::Table(template) = template.into_inner() else { return Ok(None) };
            let Some(factories) = factories else { return Ok(None) };
            let mut candidates = Vec::new();
            for f in factories.into_inner().sequence_values::<LuaTable>() {
                let f = f?;
                if let Ok(fid) = entity::entity_id(&f) {
                    candidates.push((fid, f));
                }
            }
            let out = lua.create_table()?;
            let mut n = 0;
            for line in template.sequence_values::<LuaValue>().skip(2) {
                let LuaValue::Table(line) = line? else { continue };
                let Some(id) = line.raw_get::<Option<String>>(1)? else { continue };
                let mut chosen = None;
                for (fid, f) in &candidates {
                    if can_build(lua, *fid, &id)? {
                        chosen = Some(f.clone());
                        break;
                    }
                }
                let Some(f) = chosen else { return Ok(None) };
                n += 1;
                out.raw_set(n, f)?;
            }
            Ok(if n == 0 { None } else { Some(shapes::List::<Obj<moho::Unit>>::new(out)) })
        },
    )?;
    lua_method!(lua, moho::Unit,
        /// Whether the unit can build blueprint `bp`.
        CanBuild = |lua, (this, bp): (Obj<moho::Unit>, String)| {
            can_build(lua, entity::entity_id(&this)?, &bp)
        })?;
    lua_method!(lua, moho::AIBrain,
        /// The first unit id listed for `buildingType` (ignoring case) in the (faction's)
        /// template that `builder` can build; nil if none, or with no template (dev/probes
        /// probe_ai_build / probe_ai_misc).
        DecideWhatToBuild = |lua, (_brain, builder, building_type, template): (Obj<moho::AIBrain>, Obj<moho::Unit>, String, Option<shapes::List<Vec<String>>>)| {
            let builder = entity::entity_id(&builder)?;
            let Some(template) = template else { return Ok(None) };
            for entry in template.into_inner().sequence_values::<LuaTable>() {
                let entry = entry?;
                if !entry.raw_get::<Option<String>>(1)?.is_some_and(|t| t.eq_ignore_ascii_case(&building_type)) {
                    continue;
                }
                for id in entry.sequence_values::<LuaValue>().skip(1) {
                    if let LuaValue::String(id) = id? {
                        let id = id.to_str()?.to_string();
                        if can_build(lua, builder, &id)? {
                            return Ok(Some(id));
                        }
                    }
                }
            }
            Ok(None)
        },
    )?;
    lua_method!(lua, moho::AIBrain,
        /// Whether blueprint `bp` can be placed at `pos`; the sites of the
        /// army's queued builds count as taken.
        CanBuildStructureAt = |lua, (brain, bp, pos): (Obj<moho::AIBrain>, String, shapes::Vector)| {
            let crate::engine::api::army::ArmyHandle(army) = crate::engine::api::script_object::handle(&brain)?;
            let p = FxVec3::from_f64(pos.raw_get(1)?, pos.raw_get::<Option<f64>>(2)?.unwrap_or(0.0), pos.raw_get(3)?);
            can_place_at(lua, Some(army), &bp, p)
        },
    )
}

#[cfg(test)]
mod near_spot_tests {
    use super::*;

    #[test]
    fn the_search_grows_negative_side_first_x_major() {
        let o = near_spot_offsets(2);
        assert_eq!(&o[..9], &[(0, 0), (-1, -1), (-1, 0), (0, -1), (-1, 1), (0, 1), (1, -1), (1, 0), (1, 1)]);
        assert_eq!(&o[9..14], &[(-2, -2), (-2, -1), (-2, 0), (-2, 1), (-1, -2)]);
        assert_eq!(o.len(), 25);
    }

    #[test]
    fn the_first_spot_is_on_the_two_grid_plus_a_half() {
        let f = |v: f64| near_spot_first(Fx::from_num(v)).to_num::<f64>();
        assert_eq!((f(0.0), f(0.3), f(0.7), f(3.0), f(-5.0), f(657.0)), (0.5, 0.5, 0.5, 2.5, -5.5, 656.5));
    }

    /// dev/probes probe_re3_ai NS2: offsets from an even point.
    #[test]
    fn create_unit_near_spot_starts_at_the_floor_plus_a_half_off_the_whole_numbers() {
        let f = |v: f64| near_unit_first(Fx::from_num(v)).to_num::<f64>();
        let got: Vec<f64> = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.5, 3.0, -1.0].into_iter().map(f).collect();
        assert_eq!(got, [0.5, 0.5, 0.5, 0.5, 1.5, 1.5, 1.5, 2.5, 2.5, -1.5]);
    }

    /// Off the whole numbers: rings x-major (the generator at (0.3, 0.7)
    /// went 0,0 -1,-1 -1,0 -1,1 0,-1 0,1 in steps of 3).
    #[test]
    fn create_unit_near_spot_off_the_grid_rings_x_major() {
        let o = near_unit_ring_offsets(2);
        assert_eq!(&o[..9], &[(0, 0), (-1, -1), (-1, 0), (-1, 1), (0, -1), (0, 1), (1, -1), (1, 0), (1, 1)]);
        assert_eq!(o[9], (-2, -2));
        assert_eq!(o.len(), 25);
    }
}
