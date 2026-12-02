//! Orders the player has just given, drawn at once from the local command
//! until the snapshot from the tick it runs on arrives.
//!
//! A command reaches the sim a tick or more after the click (it is stamped
//! for a later tick: one in a local game, the lockstep input delay in a
//! networked one), and its line or build ghost then waits for that tick's
//! snapshot: 100-200 ms locally, more online. So the renderer draws each
//! order it sent (`player::Issued`) straight away: its build ghost, and with
//! the command graph shown its line and waypoint, as if the sim had it.
//!
//! Each order knows how many commands had been sent with it
//! (`OrderSender::sent`); each snapshot says how many of them have had
//! their tick run (`Snapshot::local_acked`, counted by the sim's
//! `InputLink` in the same order). Once a snapshot covers it, the order is
//! in that snapshot (the real one draws in the same frame) or the sim
//! refused it (nothing draws): either way it stops being drawn from here.
//! No timeout: a paused game keeps it until the tick runs, a laggy
//! networked game until its turn's tick does; a session ending clears it.
//! Render-side only: the sim never sees any of it.

use crate::engine::sim::command::{CommandKind, CommandTarget};
use crate::engine::snapshot::{EntityView, OrderMarker, Snapshot};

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
    /// Commands sent by then, this one's included.
    sent: u64,
}

#[derive(Clone, Default)]
pub struct PendingOrders {
    list: Vec<Pending>,
    next_id: u32,
}

impl PendingOrders {
    /// An order just sent (`sent`: `OrderSender::sent` just after): drawn
    /// from now on. `blueprints` and `skirts` are
    /// the snapshot's blueprint list and build skirts; `entities` the
    /// latest entities (an order on a unit starts at it).
    #[allow(clippy::too_many_arguments)]
    pub fn add(&mut self, kind: CommandKind, target: CommandTarget, queue: bool, blueprint: Option<&str>, units: &[u32], sent: u64, blueprints: Option<&[String]>, skirts: Option<&[Option<[f32; 4]>]>, entities: &[EntityView]) {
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
        self.list.push(Pending { marker, blueprint: index, queue, units: units.to_vec(), sent });
    }

    /// Drops the orders the latest snapshot covers: their tick has run.
    pub fn resolve(&mut self, latest: Option<&Snapshot>) {
        let Some(latest) = latest else { return };
        self.list.retain(|p| p.sent > latest.local_acked);
    }

    /// The session ended: its commands never run.
    pub fn clear(&mut self) {
        self.list.clear();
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
    /// in place of them when not), until a snapshot has had its tick run.
    #[test]
    fn a_move_shows_until_its_tick_runs() {
        let mut p = PendingOrders::default();
        p.add(CommandKind::Move, ground(10.0, 20.0), true, None, &[3, 5], 1, None, None, &[]);
        let old = OrderMarker { kind: CommandKind::Move as u8, command: 1, at: [0.0; 3], node: [0.0; 3], site: None, blueprint: None, eta: 0.0, target: None, movable: true };
        let drawn = p.apply(&[(3, vec![old.clone()])]);
        assert_eq!(drawn.iter().map(|(u, m)| (*u, m.len())).collect::<Vec<_>>(), vec![(3, 2), (5, 1)], "queued after unit 3's move; unit 5 gets one");
        p.add(CommandKind::Move, ground(30.0, 20.0), false, None, &[3], 2, None, None, &[]);
        let drawn = p.apply(&[(3, vec![old])]);
        assert_eq!(drawn[0].1.len(), 1, "not queued: in place of the rest");
        assert_eq!(drawn[0].1[0].node, [30.0, 0.0, 20.0]);
        // However long the snapshots take (a paused game, a networked
        // game's delay), each stays until one covers it.
        let mut snap = Snapshot { tick: 1000, ..Default::default() };
        p.resolve(Some(&snap));
        assert_eq!(p.list.len(), 2);
        snap.local_acked = 1;
        p.resolve(Some(&snap));
        assert_eq!(p.list.len(), 1, "the first's tick has run");
        snap.local_acked = 2;
        p.resolve(Some(&snap));
        assert!(p.is_empty());
    }

    /// A build's ghost shows at once, until its tick runs.
    #[test]
    fn a_build_ghost_shows_until_its_tick_runs() {
        let blueprints = vec!["uel0105".to_owned(), "ueb1101".to_owned()];
        let mut p = PendingOrders::default();
        p.add(CommandKind::BuildMobile, ground(40.0, 50.0), false, Some("UEB1101"), &[2], 7, Some(&blueprints), None, &[]);
        assert_eq!(p.builds().collect::<Vec<_>>(), vec![(1, [40.0, 0.0, 50.0])]);
        p.resolve(Some(&Snapshot { local_acked: 6, ..Default::default() }));
        assert_eq!(p.builds().count(), 1);
        p.resolve(Some(&Snapshot { local_acked: 7, ..Default::default() }));
        assert!(p.is_empty());
    }
}
