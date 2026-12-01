//! Orders the player has just given, drawn at once from the local command
//! until the sim's snapshot shows them.
//!
//! A command reaches the sim a tick or more after the click (it is stamped
//! for a later tick: one in a local game, the lockstep input delay in a
//! networked one), and its line or build ghost then waits for that tick's
//! snapshot: 100-200 ms locally, more online. So the renderer draws each
//! order it sent (`player::Issued`) straight away: its build ghost, and with
//! the command graph shown its line and waypoint, as if the sim had it. An
//! order stops being drawn from here once the snapshot shows it (a queued
//! build at its site, a structure started there, or one of its units with a
//! waypoint there), or after [`SHOW_TICKS`] sim ticks if the sim never does
//! (it refused the order). Render-side only: the sim never sees any of it.

use crate::engine::sim::command::{CommandKind, CommandTarget};
use crate::engine::snapshot::{EntityView, OrderMarker, Snapshot, ViewKind};

/// Sim ticks an order is drawn from here at most while the snapshots don't
/// show it (a refused order; or one held back longer than this by a
/// networked game's input delay, which then shows when it arrives).
const SHOW_TICKS: u64 = 30;
/// How near (world units) the sim's waypoint or site must be to count as
/// this order's.
const NEAR: f32 = 0.5;
/// Command ids for drawn-ahead orders, counting down from the top (the
/// sim's count up from 1).
const FIRST_ID: u32 = u32::MAX;

/// An order given and not yet seen in a snapshot.
#[derive(Clone, Debug)]
struct Pending {
    marker: OrderMarker,
    /// Its structure (a build's), as a blueprint index.
    blueprint: Option<u32>,
    queue: bool,
    units: Vec<u32>,
    /// The latest snapshot's tick when it was given.
    since: u64,
}

#[derive(Clone, Default)]
pub struct PendingOrders {
    list: Vec<Pending>,
    next_id: u32,
}

impl PendingOrders {
    /// An order just sent: drawn from now on. `blueprints` and `skirts` are
    /// the snapshot's blueprint list and build skirts; `entities` the
    /// latest entities (an order on a unit starts at it).
    #[allow(clippy::too_many_arguments)]
    pub fn add(&mut self, kind: CommandKind, target: CommandTarget, queue: bool, blueprint: Option<&str>, units: &[u32], tick: u64, blueprints: Option<&[String]>, skirts: Option<&[Option<[f32; 4]>]>, entities: &[EntityView]) {
        if units.is_empty() || matches!(kind, CommandKind::Stop | CommandKind::Script) {
            return;
        }
        let (node, on) = match target {
            CommandTarget::Ground(p) => {
                let (x, y, z) = p.to_f64();
                ([x as f32, y as f32, z as f32], None)
            }
            CommandTarget::Entity(id) => match entities.binary_search_by_key(&id, |e| e.id) {
                Ok(i) => (entities[i].position, Some(id)),
                Err(_) => return,
            },
            CommandTarget::None => return,
        };
        let index = blueprint.filter(|_| kind == CommandKind::BuildMobile).and_then(|bp| {
            let bp = bp.to_lowercase();
            blueprints?.iter().position(|b| *b == bp).map(|i| i as u32)
        });
        let site = index.and_then(|i| *skirts?.get(i as usize)?).map(|[x0, z0, x1, z1]| [node[0] + x0, node[2] + z0, node[0] + x1, node[2] + z1]);
        if self.next_id == 0 {
            self.next_id = FIRST_ID;
        }
        let command = self.next_id;
        self.next_id -= 1;
        // (No ETA until the sim works it out: no label.)
        let marker = OrderMarker { kind: kind as u8, command, at: node, node, site, blueprint: index.and(blueprint.map(str::to_lowercase)), eta: -1.0, target: on, movable: false };
        self.list.push(Pending { marker, blueprint: index, queue, units: units.to_vec(), since: tick });
    }

    /// Drops the orders the latest snapshot shows, or that it has gone
    /// [`SHOW_TICKS`] without showing.
    pub fn resolve(&mut self, latest: Option<&Snapshot>, entities: &[EntityView]) {
        let Some(latest) = latest else { return };
        if self.list.is_empty() {
            return;
        }
        let near = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).abs() < NEAR && (a[2] - b[2]).abs() < NEAR;
        self.list.retain(|p| {
            if latest.tick > p.since + SHOW_TICKS {
                return false;
            }
            let shown = match p.blueprint {
                // A build: queued at its site, or its structure started there.
                Some(bp) => {
                    latest.debug.queued_builds.iter().any(|q| q.blueprint == bp && near(q.position, p.marker.node))
                        || entities.iter().any(|e| e.kind == ViewKind::Structure && e.blueprint == bp && near(e.position, p.marker.node))
                }
                // Else one of its units has an order of its kind there.
                None => latest.debug.orders.iter().filter(|(u, _)| p.units.binary_search(u).is_ok()).flat_map(|(_, marks)| marks).any(|m| {
                    m.kind == p.marker.kind
                        && match p.marker.target {
                            Some(id) => m.target == Some(id),
                            None => near(m.node, p.marker.node),
                        }
                }),
            };
            !shown
        });
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The builds' ghosts: (blueprint index, site).
    pub fn builds(&self) -> impl Iterator<Item = (u32, [f32; 3])> + '_ {
        self.list.iter().filter_map(|p| Some((p.blueprint?, p.marker.node)))
    }

    /// `orders` (a snapshot's, by unit, ascending) with these orders on
    /// their units: after what they have when shift-queued, else in its
    /// place.
    pub fn apply(&self, orders: &[(u32, Vec<OrderMarker>)]) -> Vec<(u32, Vec<OrderMarker>)> {
        let mut out: Vec<(u32, Vec<OrderMarker>)> = orders.to_vec();
        for p in &self.list {
            for &unit in &p.units {
                let i = match out.binary_search_by_key(&unit, |(u, _)| *u) {
                    Ok(i) => i,
                    Err(i) => {
                        out.insert(i, (unit, Vec::new()));
                        i
                    }
                };
                let marks = &mut out[i].1;
                if !p.queue {
                    marks.clear();
                }
                marks.push(p.marker.clone());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::sim::math::FxVec3;

    fn ground(x: f64, z: f64) -> CommandTarget {
        CommandTarget::Ground(FxVec3::from_f64(x, 0.0, z))
    }

    /// A move shows on its units at once (after their orders when queued,
    /// in place of them when not), and goes once the snapshot has it there.
    #[test]
    fn a_move_shows_until_the_snapshot_has_it() {
        let mut p = PendingOrders::default();
        p.add(CommandKind::Move, ground(10.0, 20.0), true, None, &[3, 5], 7, None, None, &[]);
        let old = OrderMarker { kind: CommandKind::Move as u8, command: 1, at: [0.0; 3], node: [0.0; 3], site: None, blueprint: None, eta: 0.0, target: None, movable: true };
        let drawn = p.apply(&[(3, vec![old.clone()])]);
        assert_eq!(drawn.iter().map(|(u, m)| (*u, m.len())).collect::<Vec<_>>(), vec![(3, 2), (5, 1)], "queued after unit 3's move; unit 5 gets one");
        p.add(CommandKind::Move, ground(30.0, 20.0), false, None, &[3], 7, None, None, &[]);
        let drawn = p.apply(&[(3, vec![old.clone()])]);
        assert_eq!(drawn[0].1.len(), 1, "not queued: in place of the rest");
        assert_eq!(drawn[0].1[0].node, [30.0, 0.0, 20.0]);
        // The snapshot shows the first: it goes; the second waits.
        let mut snap = Snapshot { tick: 8, ..Default::default() };
        snap.debug.orders = vec![(5, vec![OrderMarker { node: [10.1, 0.0, 19.9], ..old.clone() }])];
        p.resolve(Some(&snap), &[]);
        assert_eq!(p.list.len(), 1);
        // Never shown: gone after `SHOW_TICKS`.
        snap.tick = 7 + SHOW_TICKS + 1;
        p.resolve(Some(&snap), &[]);
        assert!(p.is_empty());
    }

    /// A build's ghost shows at once and goes once queued in the snapshot.
    #[test]
    fn a_build_ghost_shows_until_queued() {
        let blueprints = vec!["uel0105".to_owned(), "ueb1101".to_owned()];
        let mut p = PendingOrders::default();
        p.add(CommandKind::BuildMobile, ground(40.0, 50.0), false, Some("UEB1101"), &[2], 3, Some(&blueprints), None, &[]);
        assert_eq!(p.builds().collect::<Vec<_>>(), vec![(1, [40.0, 0.0, 50.0])]);
        let mut snap = Snapshot { tick: 4, ..Default::default() };
        p.resolve(Some(&snap), &[]);
        assert_eq!(p.builds().count(), 1, "not in the snapshot yet");
        snap.debug.queued_builds = vec![crate::engine::snapshot::QueuedBuild { command: 9, blueprint: 1, position: [40.0, 0.0, 50.0] }];
        p.resolve(Some(&snap), &[]);
        assert!(p.is_empty());
    }
}
