//! What the interface reads of the world each beat ([`UiWorld`]): the
//! renderer's last two snapshots, as they are. A unit's data is made from
//! them only when Lua asks for it (`GetUnitById`, a held `UserUnit`'s
//! methods, the selection queries), so a beat costs what the interface
//! touches, not the number of units on the map.

use std::sync::Arc;

use crate::engine::snapshot::{EntityView, Sighting, Snapshot, UnitDetail, ViewKind};

use super::UnitInfo;

/// The world as the interface sees it this beat: the latest snapshot (and
/// the one before, for positions blended as the frame drew them) with the
/// blueprint tables to read its entities by. Cheap to clone (all shared).
#[derive(Clone, Default)]
pub struct UiWorld {
    pub latest: Option<Arc<Snapshot>>,
    pub previous: Option<Arc<Snapshot>>,
    /// How far between the two the units are drawn (0..1): positions are
    /// blended by it, the rest is the latest's.
    pub alpha: f32,
    /// Blueprint ids by index (`EntityView::blueprint`), shared out one by
    /// one so a unit's data doesn't copy its name.
    pub names: Option<Arc<Vec<Arc<str>>>>,
    /// Per blueprint (same index): `UNSELECTABLE`.
    pub unselectable: Option<Arc<Vec<bool>>>,
}

impl UiWorld {
    /// A world of just `units` (tests and tools): one snapshot of them as
    /// finished, seen units, their details in its debug data.
    pub fn from_units(units: Vec<UnitInfo>) -> Self {
        let mut names: Vec<Arc<str>> = Vec::new();
        let mut snap = Snapshot::default();
        for u in units {
            let blueprint = match names.iter().position(|n| *n == u.blueprint) {
                Some(i) => i,
                None => {
                    names.push(u.blueprint.clone());
                    names.len() - 1
                }
            } as u32;
            snap.entities.push(EntityView {
                id: u.id,
                kind: ViewKind::Unit,
                army: u.army,
                position: u.position,
                rotation: [0.0, 0.0, 0.0, 1.0],
                center: [0.0; 3],
                half: [0.0; 3],
                health: u.health,
                max_health: u.max_health,
                build_rate: u.build_rate,
                build: u.build,
                work: u.work,
                shield: u.shield,
                fuel: -1.0,
                blueprint,
                mesh: u32::MAX,
                scale: [1.0; 3],
                pose_start: 0,
                pose_len: 0,
                sighting: Sighting::Seen,
                in_builder: false,
                attached: false,
                scroll: [0.0; 4],
                order_flags: 0,
            });
            if u.econ != [0.0; 6] {
                snap.debug.econ.push((u.id, u.econ));
            }
            let (focus, paused) = u.detail.as_ref().map_or((u.focus, u.paused), |d| (d.focus, d.paused));
            if focus.is_some() || paused {
                snap.debug.jobs.push((u.id, focus, paused));
            }
            snap.debug.units.extend(u.detail);
        }
        snap.entities.sort_unstable_by_key(|e| e.id);
        snap.debug.econ.sort_unstable_by_key(|&(id, _)| id);
        snap.debug.jobs.sort_unstable_by_key(|&(id, ..)| id);
        Self { latest: Some(Arc::new(snap)), previous: None, alpha: 1.0, names: Some(Arc::new(names)), unselectable: None }
    }

    /// A world of one snapshot of `entities` (tests and tools), their
    /// blueprints indices into `names`.
    pub fn from_views(mut entities: Vec<EntityView>, names: Vec<Arc<str>>) -> Self {
        entities.sort_unstable_by_key(|e| e.id);
        let snap = Snapshot { entities, ..Default::default() };
        Self { latest: Some(Arc::new(snap)), previous: None, alpha: 1.0, names: Some(Arc::new(names)), unselectable: None }
    }

    /// The latest snapshot's entities (id order).
    pub fn entities(&self) -> &[EntityView] {
        self.latest.as_ref().map_or(&[], |s| s.entities.as_slice())
    }

    /// Units with orders this tick (sorted): the rest are idle.
    pub fn busy(&self) -> &[u32] {
        self.latest.as_ref().map_or(&[], |s| s.busy.as_slice())
    }

    /// What carries unit `id` now (a transport, carrier or air staging
    /// platform), if anything.
    pub fn carrier(&self, id: u32) -> Option<u32> {
        let c = self.latest.as_ref().map_or(&[][..], |s| s.carriers.as_slice());
        c.binary_search_by_key(&id, |&(u, _)| u).ok().map(|i| c[i].1)
    }

    fn find(&self, id: u32) -> Option<&EntityView> {
        let e = self.entities();
        e.binary_search_by_key(&id, |e| e.id).ok().map(|i| &e[i])
    }

    /// Blueprint `index`'s id, shared (empty when unknown).
    pub fn name(&self, index: u32) -> Arc<str> {
        self.names.as_ref().and_then(|n| n.get(index as usize).cloned()).unwrap_or_else(|| Arc::from(""))
    }

    /// The units the interface can look up (`GetUnitById`, the selection
    /// queries): of an army, interface units (live, not blips).
    pub fn units(&self) -> impl Iterator<Item = &EntityView> {
        self.entities().iter().filter(|e| e.army != 0 && e.is_interface_unit())
    }

    /// Can't be selected now: cargo in a transport, a unit still being built
    /// inside its factory, an upgrade's unfinished structure, or an
    /// `UNSELECTABLE` blueprint's.
    pub fn unselectable(&self, e: &EntityView) -> bool {
        e.attached || e.in_builder || self.unselectable.as_ref().and_then(|u| u.get(e.blueprint as usize)).copied().unwrap_or(false)
    }

    /// Where unit `e` is drawn (blended from the previous snapshot).
    pub fn position(&self, e: &EntityView) -> [f32; 3] {
        let before = self.previous.as_ref().and_then(|p| p.entities.binary_search_by_key(&e.id, |v| v.id).ok().map(|i| &p.entities[i]));
        before.map_or(e.position, |p| [0, 1, 2].map(|k| p.position[k] + (e.position[k] - p.position[k]) * self.alpha))
    }

    fn info(&self, e: &EntityView) -> UnitInfo {
        let (focus, paused) = self.job(e.id);
        UnitInfo { position: self.position(e), econ: self.econ(e.id), focus, paused, ..UnitInfo::from_view(e, self.name(e.blueprint)) }
    }

    /// Unit `id`'s economy a second (`GetEconData`): zeros for none, or one
    /// the player doesn't see.
    fn econ(&self, id: u32) -> [f32; 6] {
        let econ = self.latest.as_ref().map_or(&[][..], |s| s.debug.econ.as_slice());
        econ.binary_search_by_key(&id, |&(u, _)| u).map_or([0.0; 6], |i| econ[i].1)
    }

    /// What unit `id` works on, and whether it's paused: neither for one the
    /// player doesn't see the orders of.
    fn job(&self, id: u32) -> (Option<u32>, bool) {
        let jobs = self.latest.as_ref().map_or(&[][..], |s| s.debug.jobs.as_slice());
        jobs.binary_search_by_key(&id, |&(u, ..)| u).map_or((None, false), |i| (jobs[i].1, jobs[i].2))
    }

    /// Unit `id`'s data (no details), if the interface can look it up
    /// ([`Self::units`]).
    pub fn unit(&self, id: u32) -> Option<UnitInfo> {
        self.find(id).filter(|e| e.army != 0 && e.is_interface_unit()).map(|e| self.info(e))
    }

    /// Unit `id`'s data (no details) if it is still an interface unit: what
    /// a unit the interface holds reads.
    pub fn held(&self, id: u32) -> Option<UnitInfo> {
        self.find(id).filter(|e| e.is_interface_unit()).map(|e| self.info(e))
    }

    /// Whether unit `id` is still an interface unit.
    pub fn is_held(&self, id: u32) -> bool {
        self.find(id).is_some_and(|e| e.is_interface_unit())
    }

    /// The selected units' (and the shown factory's) details this snapshot
    /// carries.
    pub fn details(&self) -> &[UnitDetail] {
        self.latest.as_ref().map_or(&[], |s| s.debug.units.as_slice())
    }

    /// The data of the units `ids` (sorted) that are interface units now,
    /// with their details when the snapshot carries them. The details are
    /// looked up by id (a selection of thousands has as many details: a
    /// scan per unit was quadratic).
    pub fn interface_units(&self, ids: &[u32]) -> Vec<UnitInfo> {
        let details: std::collections::BTreeMap<u32, &UnitDetail> = self.details().iter().map(|u| (u.id, u)).collect();
        ids.iter()
            .filter_map(|&id| self.find(id))
            .filter(|e| e.is_interface_unit())
            .map(|e| UnitInfo { detail: details.get(&e.id).map(|&d| d.clone()), ..self.info(e) })
            .collect()
    }
}
