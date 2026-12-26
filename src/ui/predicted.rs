//! Orders the player has given that the sim hasn't run yet, on their units'
//! queues as the interface sees them (moho's `UserUnit` queue has an order
//! at once; ours comes a snapshot or a lockstep turn later, and not at all
//! while the game is paused).
//!
//! Each unit's unconfirmed orders are kept in the order given and replayed
//! over the sim's queue whenever either changes ([`queue`]), so the build
//! queue the construction panel shows, a factory's or an engineer's, has
//! them until a snapshot says the sim has run each one
//! (`Snapshot::local_acked`), whatever it made of it. Not by time, nor all
//! at once when the queue changes: the sim confirms the first of two
//! upgrades clicked in turn while the second is still on its way; FAF's
//! panel drops for good every upgrade it doesn't find an order for (#325).
//! Interface only: the sim never sees any of it.

use std::collections::BTreeMap;

use crate::engine::sim::command::{CommandKind, build_groups};

/// One order of a queue, as `UnitDetail::commands` has it: (`CommandKind`
/// number, blueprint, count, where).
pub type Order = (u8, Option<String>, u32, [f32; 3]);

/// Something the player did to a unit's queue.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// An order given: in place of the queue (`clear`) or after it. Stop
    /// only clears.
    Order { order: Order, clear: bool },
    /// The construction panel's queue edit: `delta` more (or fewer) of
    /// build entry `index` (`Toggle::BuildCount`).
    Count { index: usize, delta: i32 },
}

#[derive(Clone, Debug)]
struct Pending {
    change: Change,
    /// Commands sent by then, this one's included (`OrderSender::sent`).
    sent: u64,
}

/// The changes the sim hasn't run yet, by unit, oldest first.
#[derive(Default)]
pub struct PredictedOrders(BTreeMap<u32, Vec<Pending>>);

impl PredictedOrders {
    pub fn add(&mut self, unit: u32, change: Change, sent: u64) {
        self.0.entry(unit).or_default().push(Pending { change, sent });
    }

    /// Drops `unit`'s changes the sim has run (or refused), having run
    /// `acked` commands; whether there were any.
    pub fn settle(&mut self, unit: u32, acked: u64) -> bool {
        let Some(list) = self.0.get_mut(&unit) else { return false };
        let before = list.len();
        list.retain(|p| p.sent > acked);
        let settled = list.len() != before;
        if list.is_empty() {
            self.0.remove(&unit);
        }
        settled
    }

    /// The orders sent as `sent` to `unit` were cancelled before the sim had
    /// them: one that was to replace its queue still clears it.
    pub fn withdraw(&mut self, unit: u32, sent: u64) {
        let Some(list) = self.0.get_mut(&unit) else { return };
        list.retain_mut(|p| match &mut p.change {
            Change::Order { order, clear } if p.sent == sent => {
                order.0 = CommandKind::Stop as u8;
                *clear
            }
            _ => true,
        });
        if list.is_empty() {
            self.0.remove(&unit);
        }
    }

    pub fn has(&self, unit: u32) -> bool {
        self.0.contains_key(&unit)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The units with any, ascending.
    pub fn units(&self) -> Vec<u32> {
        self.0.keys().copied().collect()
    }

    pub fn remove(&mut self, unit: u32) {
        self.0.remove(&unit);
    }

    /// `unit`'s queue with its changes made: `sim`, the snapshot's, then
    /// each change in turn, as the sim will make it.
    pub fn queue(&self, unit: u32, sim: &[Order]) -> Vec<Order> {
        let mut queue = sim.to_vec();
        for p in self.0.get(&unit).into_iter().flatten() {
            match &p.change {
                Change::Order { order, clear } => give(&mut queue, order, *clear),
                Change::Count { index, delta } => change_count(&mut queue, *index, *delta),
            }
        }
        queue
    }
}

fn give(queue: &mut Vec<Order>, order: &Order, clear: bool) {
    if clear {
        queue.clear();
    }
    let kind = CommandKind::from_u8(order.0);
    // (An upgrade already queued isn't taken twice: `player_input`.)
    let again = kind == Some(CommandKind::Upgrade) && queue.iter().any(|o| o.0 == order.0 && o.1 == order.1);
    if kind != Some(CommandKind::Stop) && !again {
        queue.push(order.clone());
    }
}

/// `Commands::change_build_count`, on the interface's copy.
fn change_count(queue: &mut Vec<Order>, index: usize, delta: i32) {
    let groups = build_groups(queue.iter().enumerate().filter_map(|(i, o)| Some((i, CommandKind::from_u8(o.0)?, o.1.as_deref()))));
    let Some(entry) = index.checked_sub(1).and_then(|i| groups.get(i)) else { return };
    if delta > 0 {
        if let Some(o) = entry.last().map(|&i| &mut queue[i]).filter(|o| o.0 == CommandKind::BuildFactory as u8) {
            o.2 = o.2.max(1).saturating_add(delta as u32);
        }
        return;
    }
    let mut remove = delta.unsigned_abs();
    // (From the back, so the indices before stay good.)
    for &i in entry.iter().rev() {
        let have = queue[i].2.max(1);
        let take = remove.min(have);
        remove -= take;
        if take == have {
            queue.remove(i);
        } else {
            queue[i].2 = have - take;
        }
        if remove == 0 {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CommandKind as K;

    fn order(kind: K, bp: &str, count: u32) -> Order {
        (kind as u8, (!bp.is_empty()).then(|| bp.to_owned()), count, [0.0; 3])
    }

    fn shape(q: &[Order]) -> String {
        q.iter().map(|o| format!("{:?} {} {}", K::from_u8(o.0).unwrap(), o.1.as_deref().unwrap_or("-"), o.2)).collect::<Vec<_>>().join(", ")
    }

    /// Orders given stand on the sim's queue until it has run each.
    #[test]
    fn orders_stand_until_the_sim_has_run_them() {
        let mut p = PredictedOrders::default();
        let given = |k, bp: &str, clear| Change::Order { order: order(k, bp, 1), clear };
        p.add(7, given(K::BuildMobile, "ueb1101", false), 1);
        p.add(7, given(K::BuildMobile, "ueb1103", false), 2);
        let sim = [order(K::Move, "", 0)];
        assert_eq!(shape(&p.queue(7, &sim)), "Move - 0, BuildMobile ueb1101 1, BuildMobile ueb1103 1");
        assert_eq!(shape(&p.queue(8, &sim)), "Move - 0", "another unit's");
        assert!(!p.settle(7, 0));
        assert!(p.settle(7, 1));
        assert_eq!(shape(&p.queue(7, &[order(K::BuildMobile, "ueb1101", 1)])), "BuildMobile ueb1101 1, BuildMobile ueb1103 1");
        p.add(7, given(K::Stop, "", true), 3);
        assert_eq!(shape(&p.queue(7, &sim)), "", "Stop clears and adds nothing");
        assert!(p.settle(7, 3) && !p.has(7));
        // Cancelled before the sim had them.
        p.add(7, given(K::BuildMobile, "ueb1101", true), 4);
        p.add(7, given(K::BuildMobile, "ueb1103", false), 5);
        p.withdraw(7, 4);
        assert_eq!(shape(&p.queue(7, &sim)), "BuildMobile ueb1103 1", "it still replaced the move");
        p.withdraw(7, 5);
        assert_eq!(shape(&p.queue(7, &sim)), "");
    }

    /// The panel's edits on what is still on its way: FAF's drag to reorder
    /// takes entries off and orders them again, all in one go.
    #[test]
    fn queue_edits_replay_in_the_order_made() {
        let mut p = PredictedOrders::default();
        let sim = [order(K::BuildFactory, "tank", 3), order(K::BuildFactory, "tank", 2), order(K::BuildFactory, "scout", 1)];
        p.add(1, Change::Count { index: 1, delta: -3 }, 1);
        assert_eq!(shape(&p.queue(1, &sim)), "BuildFactory tank 2, BuildFactory scout 1", "from the back");
        p.add(1, Change::Count { index: 1, delta: -9 }, 2);
        p.add(1, Change::Order { order: order(K::BuildFactory, "tank", 2), clear: false }, 3);
        p.add(1, Change::Count { index: 1, delta: 4 }, 4);
        assert_eq!(shape(&p.queue(1, &sim)), "BuildFactory scout 5, BuildFactory tank 2");
        p.add(1, Change::Count { index: 9, delta: -1 }, 5);
        assert_eq!(p.queue(1, &sim).len(), 2, "no such entry: nothing");
    }

    /// An upgrade already queued isn't queued twice (FAF's panel sends the
    /// whole chain again).
    #[test]
    fn an_upgrade_is_queued_once() {
        let mut p = PredictedOrders::default();
        for (sent, bp) in ["ueb1202", "ueb1302"].into_iter().enumerate() {
            p.add(1, Change::Order { order: order(K::Upgrade, bp, 1), clear: false }, sent as u64 + 1);
        }
        assert_eq!(shape(&p.queue(1, &[order(K::Upgrade, "ueb1202", 1)])), "Upgrade ueb1202 1, Upgrade ueb1302 1");
    }
}
