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
//!
//! An order's waypoint dragged elsewhere is kept here the same way. One the
//! sim has moves when a command of its own runs: until then it draws where
//! it was let go ([`PendingOrders::order_moved`]). One drawn from here isn't
//! the sim's yet: the command itself is changed on its way
//! ([`PendingOrders::move_pending`], `OrderSender::amend`), so orders given
//! while the game is paused can be put right before it goes on. One
//! cancelled stops being drawn at once, the same two ways
//! ([`PendingOrders::order_cancelled`], [`PendingOrders::cancel_pending`]).

use crate::engine::sim::command::{CommandKind, CommandTarget};
use crate::engine::snapshot::{OrderMarker, QueuedBuild, Snapshot};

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
    /// Commands sent by then, this one's included; the last so many are it.
    sent: u64,
    commands: u64,
    /// Cancelled before the sim took it.
    withdrawn: bool,
}

/// An order of the sim's let go elsewhere, until the sim has moved it.
#[derive(Clone, Debug)]
struct Moved {
    command: u32,
    node: [f32; 3],
    /// The unit it is on now, for an order on one.
    on: Option<u32>,
    /// Commands sent by then, the move included.
    sent: u64,
}

#[derive(Clone, Default)]
pub struct PendingOrders {
    list: Vec<Pending>,
    moved: Vec<Moved>,
    /// Orders of the sim's cancelled, until it has: (command, commands sent
    /// by then, the cancel included).
    cancelled: Vec<(u32, u64)>,
    next_id: u32,
}

impl PendingOrders {
    /// An order just sent (`sent`: `OrderSender::sent` just after): drawn
    /// from now on. `blueprints` and `skirts` are
    /// the snapshot's blueprint list and build skirts; `position_of` where
    /// an entity is drawn (an order on a unit starts at it) and whether it
    /// is a unit (an order on a prop can't be moved). `commands`: how many
    /// commands it went as.
    #[allow(clippy::too_many_arguments)]
    pub fn add(&mut self, kind: CommandKind, target: CommandTarget, queue: bool, blueprint: Option<&str>, units: &[u32], sent: u64, commands: u64, blueprints: Option<&[String]>, skirts: Option<&[Option<[f32; 4]>]>, position_of: impl Fn(u32) -> Option<([f32; 3], bool)>) {
        if units.is_empty() || matches!(kind, CommandKind::Stop | CommandKind::Script) {
            return;
        }
        let (node, on, movable) = match target {
            CommandTarget::Ground(p) => {
                let (x, y, z) = p.to_f64();
                ([x as f32, y as f32, z as f32], None, true)
            }
            CommandTarget::Entity(id) => match position_of(id) {
                Some((at, unit)) => (at, Some(id), unit),
                None => return,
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
        let marker = OrderMarker { kind: kind as u8, command, at: node, node, site, blueprint: index.and(blueprint.map(str::to_lowercase)), eta: -1.0, target: on, movable };
        self.list.push(Pending { marker, blueprint: index, queue, units: units.to_vec(), sent, commands, withdrawn: false });
    }

    /// Drops the orders the latest snapshot covers: their tick has run.
    pub fn resolve(&mut self, latest: Option<&Snapshot>) {
        let Some(latest) = latest else { return };
        self.list.retain(|p| p.sent > latest.local_acked);
        self.moved.retain(|m| m.sent > latest.local_acked);
        self.cancelled.retain(|&(_, sent)| sent > latest.local_acked);
    }

    /// Whether `command` is one drawn from here, not (or not known by that
    /// number to be) one of the sim's.
    pub fn drawn_ahead(&self, command: u32) -> bool {
        self.next_id != 0 && command > self.next_id
    }

    /// The order drawn from here as `command`, the sim having run it now:
    /// what it is in `orders` (a snapshot's), on its unit `owner`. `None`:
    /// still drawn from here, or the sim refused it.
    pub fn now_known(&self, owner: u32, marker: &OrderMarker, orders: &[(u32, Vec<OrderMarker>)]) -> Option<OrderMarker> {
        if self.list.iter().any(|p| p.marker.command == marker.command) {
            return None;
        }
        let (_, marks) = orders.iter().find(|(u, _)| *u == owner)?;
        // (The last such, as the newest: it went on the end.)
        marks.iter().rev().find(|m| m.kind == marker.kind && m.blueprint == marker.blueprint && m.target == marker.target && (m.target.is_some() || ((m.node[0] - marker.node[0]).abs() < 1.0 && (m.node[2] - marker.node[2]).abs() < 1.0))).cloned()
    }

    /// The order drawn from here as `command` let go at `target`, `node`
    /// there: `amend` changes the commands it went as, if the sim hasn't
    /// taken them. Whether it moved.
    pub fn move_pending(&mut self, command: u32, target: CommandTarget, node: [f32; 3], amend: impl FnOnce(std::ops::RangeInclusive<u64>) -> bool) -> bool {
        let Some(p) = self.list.iter_mut().find(|p| p.marker.command == command) else { return false };
        // (An order on one of its own units is refused, as the sim does.)
        let on = match target {
            CommandTarget::Entity(id) if p.units.contains(&id) => return false,
            CommandTarget::Entity(id) => Some(id),
            _ => None,
        };
        if p.commands == 0 || !amend(p.sent + 1 - p.commands..=p.sent) {
            return false;
        }
        p.marker = OrderMarker { target: on, ..super::player::moved_marker(&p.marker, node) };
        true
    }

    /// Order `command` of the sim's let go at `target`, `node` there, and
    /// the move sent (`sent`: `OrderSender::sent` with it).
    pub fn order_moved(&mut self, command: u32, target: CommandTarget, node: [f32; 3], sent: u64) {
        self.moved.retain(|m| m.command != command);
        let on = if let CommandTarget::Entity(id) = target { Some(id) } else { None };
        self.moved.push(Moved { command, node, on, sent });
    }

    /// Where order `command` of the sim's was let go, while the sim hasn't
    /// moved it.
    pub fn moved_to(&self, command: u32) -> Option<[f32; 3]> {
        self.moved.iter().find(|m| m.command == command).map(|m| m.node)
    }

    /// The order drawn from here as `command` cancelled: `withdraw` takes
    /// back the commands it went as, if the sim hasn't taken them. Its units
    /// and number (`OrderSender::sent` with it) if so.
    pub fn cancel_pending(&mut self, command: u32, withdraw: impl FnOnce(std::ops::RangeInclusive<u64>) -> bool) -> Option<(Vec<u32>, u64)> {
        let i = self.list.iter().position(|p| p.marker.command == command)?;
        let p = &self.list[i];
        if p.commands == 0 || !withdraw(p.sent + 1 - p.commands..=p.sent) {
            return None;
        }
        // (One that replaced its units' orders still does.)
        self.list[i].withdrawn = true;
        let p = &self.list[i];
        Some((p.units.clone(), p.sent))
    }

    /// Order `command` of the sim's cancelled, and that sent (`sent`:
    /// `OrderSender::sent` with it).
    pub fn order_cancelled(&mut self, command: u32, sent: u64) {
        self.cancelled.push((command, sent));
    }

    /// The session ended: its commands never run.
    pub fn clear(&mut self) {
        self.list.clear();
        self.moved.clear();
        self.cancelled.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty() && self.moved.is_empty() && self.cancelled.is_empty()
    }

    /// Every build whose structure isn't started, as the player sees them:
    /// `queued` (a snapshot's) where they were let go, less those cancelled,
    /// then those just ordered.
    pub fn plans<'a>(&'a self, queued: &'a [QueuedBuild]) -> impl Iterator<Item = QueuedBuild> + 'a {
        let sims = queued.iter().filter(|q| !self.cancelled.iter().any(|&(c, _)| c == q.command));
        let sims = sims.map(|q| QueuedBuild { position: self.moved_to(q.command).unwrap_or(q.position), ..*q });
        sims.chain(self.builds().map(|(command, blueprint, position)| QueuedBuild { command, blueprint, position }))
    }

    /// The builds' ghosts: (command, blueprint index, site).
    pub fn builds(&self) -> impl Iterator<Item = (u32, u32, [f32; 3])> + '_ {
        self.list.iter().filter(|p| !p.withdrawn).filter_map(|p| Some((p.marker.command, p.blueprint?, p.marker.node)))
    }

    /// `orders` (a snapshot's, by unit, ascending), those moved since where
    /// they were let go, with these orders on their units: after what they have when shift-queued, else in its
    /// place.
    pub fn apply(&self, orders: &[(u32, Vec<OrderMarker>)]) -> Vec<(u32, Vec<OrderMarker>)> {
        let mut out: Vec<(u32, Vec<OrderMarker>)> = orders.to_vec();
        for m in out.iter_mut().flat_map(|(_, marks)| marks).filter(|_| !self.moved.is_empty()) {
            if let Some(to) = self.moved.iter().find(|to| to.command == m.command) {
                *m = OrderMarker { target: to.on, ..super::player::moved_marker(m, to.node) };
            }
        }
        if !self.cancelled.is_empty() {
            for (_, marks) in &mut out {
                marks.retain(|m| !self.cancelled.iter().any(|&(c, _)| c == m.command));
            }
        }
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
                if !p.withdrawn {
                    marks.push(p.marker.clone());
                }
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
        p.add(CommandKind::Move, ground(10.0, 20.0), true, None, &[3, 5], 1, 1, None, None, |_| None);
        let old = OrderMarker { kind: CommandKind::Move as u8, command: 1, at: [0.0; 3], node: [0.0; 3], site: None, blueprint: None, eta: 0.0, target: None, movable: true };
        let drawn = p.apply(&[(3, vec![old.clone()])]);
        assert_eq!(drawn.iter().map(|(u, m)| (*u, m.len())).collect::<Vec<_>>(), vec![(3, 2), (5, 1)], "queued after unit 3's move; unit 5 gets one");
        p.add(CommandKind::Move, ground(30.0, 20.0), false, None, &[3], 2, 1, None, None, |_| None);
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
        p.add(CommandKind::BuildMobile, ground(40.0, 50.0), false, Some("UEB1101"), &[2], 7, 1, Some(&blueprints), None, |_| None);
        assert_eq!(p.builds().collect::<Vec<_>>(), vec![(FIRST_ID, 1, [40.0, 0.0, 50.0])]);
        p.resolve(Some(&Snapshot { local_acked: 6, ..Default::default() }));
        assert_eq!(p.builds().count(), 1);
        p.resolve(Some(&Snapshot { local_acked: 7, ..Default::default() }));
        assert!(p.is_empty());
    }

    /// A cancelled order stops drawing, and being in the way, at once: the
    /// sim's until its cancel has run, one still on its way for good (it
    /// still replaces its units' orders if it was to).
    #[test]
    fn cancelled_orders_draw_no_more() {
        let blueprints = vec!["ueb1101".to_owned()];
        let mut p = PendingOrders::default();
        let queued = [1, 2, 3].map(|command| QueuedBuild { command, blueprint: 0, position: [command as f32 * 10.0, 0.0, 0.0] });
        let mark = |command: u32| OrderMarker { kind: CommandKind::BuildMobile as u8, command, at: [0.0; 3], node: [0.0; 3], site: None, blueprint: None, eta: 0.0, target: None, movable: true };
        let orders = [(7, vec![mark(1), mark(2), mark(3)])];
        let at = |p: &PendingOrders| p.plans(&queued).map(|q| q.position[0]).collect::<Vec<_>>();
        p.order_cancelled(1, 5);
        p.order_moved(2, ground(25.0, 0.0), [25.0, 0.0, 0.0], 6);
        p.add(CommandKind::BuildMobile, ground(40.0, 0.0), true, Some("ueb1101"), &[7], 7, 1, Some(&blueprints), None, |_| None);
        p.add(CommandKind::BuildMobile, ground(50.0, 0.0), false, Some("ueb1101"), &[8], 8, 1, Some(&blueprints), None, |_| None);
        assert_eq!(at(&p), [25.0, 30.0, 40.0, 50.0]);
        assert_eq!(p.apply(&orders)[0].1.len(), 3, "2, 3 and the one on its way");
        let ids: Vec<u32> = p.builds().map(|b| b.0).collect();
        assert_eq!(p.cancel_pending(ids[0], |_| false), None, "the sim has it");
        assert_eq!(p.cancel_pending(ids[0], |n| n == (7..=7)), Some((vec![7], 7)));
        assert_eq!(p.cancel_pending(ids[1], |_| true), Some((vec![8], 8)));
        assert_eq!(at(&p), [25.0, 30.0]);
        let drawn = p.apply(&[orders[0].clone(), (8, vec![mark(4)])]);
        assert_eq!(drawn.iter().map(|(_, m)| m.len()).collect::<Vec<_>>(), [2, 0], "unit 8's own order was replaced");
        p.resolve(Some(&Snapshot { local_acked: 8, ..Default::default() }));
        assert!(p.is_empty());
    }

    /// Orders given while paused can be dragged: the command still on its
    /// way changes, and it draws where it was let go. One the sim has
    /// draws there too until its move has run, however many are moved.
    #[test]
    fn orders_dragged_while_paused_draw_where_they_went() {
        let blueprints = vec!["ueb1101".to_owned()];
        let mut p = PendingOrders::default();
        let site = |x: f64| ground(x, 50.0);
        p.add(CommandKind::BuildMobile, site(40.0), true, Some("ueb1101"), &[2, 9], 6, 2, Some(&blueprints), Some(&[Some([-1.0, -1.0, 1.0, 1.0])]), |_| None);
        let sims = |command, x: f32| OrderMarker { kind: CommandKind::Move as u8, command, at: [x, 0.0, 0.0], node: [x, 0.0, 0.0], site: None, blueprint: None, eta: 0.0, target: None, movable: true };
        let orders = [(2, vec![sims(1, 5.0), sims(2, 6.0)])];
        let drawn = p.apply(&orders)[0].1[2].clone();
        assert!(drawn.movable && p.drawn_ahead(drawn.command) && !p.drawn_ahead(1));
        let mut amended = None;
        assert!(p.move_pending(drawn.command, site(60.0), [60.0, 0.0, 50.0], |n| { amended = Some(n); true }));
        assert_eq!(amended, Some(5..=6), "both armies' commands");
        assert!(!p.move_pending(drawn.command, site(70.0), [70.0, 0.0, 50.0], |_| false), "the sim has it");
        p.order_moved(1, ground(15.0, 0.0), [15.0, 0.0, 0.0], 7);
        p.order_moved(2, ground(16.0, 0.0), [16.0, 0.0, 0.0], 8);
        let marks = p.apply(&orders)[0].1.clone();
        assert_eq!(marks.iter().map(|m| m.node[0]).collect::<Vec<_>>(), [15.0, 16.0, 60.0]);
        assert_eq!(marks[2].site, Some([59.0, 49.0, 61.0, 51.0]), "its outline too");
        assert_eq!(p.builds().map(|b| b.2[0]).collect::<Vec<_>>(), [60.0]);
        assert_eq!(p.now_known(2, &marks[2], &orders), None, "not the sim's yet");
        // The sim runs the build, then the moves: a drag that began before
        // goes on with the sim's order.
        p.resolve(Some(&Snapshot { local_acked: 6, ..Default::default() }));
        let mut build = sims(12, 60.0);
        (build.kind, build.blueprint, build.node[2]) = (CommandKind::BuildMobile as u8, Some("ueb1101".into()), 50.0);
        assert_eq!(p.now_known(2, &marks[2], &[(2, vec![sims(1, 5.0), build])]).map(|m| m.command), Some(12));
        assert_eq!((p.moved_to(1), p.moved_to(2)), (Some([15.0, 0.0, 0.0]), Some([16.0, 0.0, 0.0])));
        p.resolve(Some(&Snapshot { local_acked: 7, ..Default::default() }));
        assert_eq!((p.moved_to(1), p.moved_to(2)), (None, Some([16.0, 0.0, 0.0])));
        p.resolve(Some(&Snapshot { local_acked: 8, ..Default::default() }));
        assert!(p.is_empty());
    }
}
