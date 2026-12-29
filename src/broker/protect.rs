//! Takes the stops off a holding before it is sold, and puts back what is left.

use std::collections::{BTreeMap, BTreeSet};

use super::{Broker, Key, Kind, Known, Ticket};
use crate::{
    Fault,
    orders::{ByName, Side},
    stops::{self, Holdings, Stop},
};

/// Asks for the end of each open stop of ours on this name, and returns what is held once none is open.
pub fn free(broker: &mut dyn Broker, name: &str, pause: &mut dyn FnMut(), tries: usize) -> Result<u64, Fault> {
    let mut asked = BTreeSet::new();
    let open = open_stops(broker, name)?;
    if open.is_empty() {
        return Ok(broker.held()?.get(name).copied().unwrap_or(0));
    }
    for (key, text) in open {
        if asked.insert(text) {
            broker.cancel(&key)?;
        }
    }
    for _ in 0..tries {
        pause();
        let open = open_stops(broker, name)?;
        if open.is_empty() {
            return Ok(broker.held()?.get(name).copied().unwrap_or(0));
        }
        for (key, text) in open {
            if asked.insert(text) {
                broker.cancel(&key)?;
            }
        }
    }
    Err(Fault::Rule(format!("the stop of {name} is still open")))
}

fn open_stops(broker: &mut dyn Broker, name: &str) -> Result<Vec<(Key, String)>, Fault> {
    let orders = broker.orders()?;
    Ok(orders
        .into_iter()
        .filter_map(|known| {
            if !known.open {
                return None;
            }
            let key = Key::read(&known.key)?;
            (key.name == name && matches!(key.kind, Kind::Stop(_))).then_some((key, known.key))
        })
        .collect())
}

/// Cancels and replaces the stops of what is held, and returns the names that stay without a stop.
pub fn protect(
    broker: &mut dyn Broker,
    day: &str,
    below: f64,
    prices: &ByName<f64>,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<Vec<String>, Fault> {
    let mut highest: BTreeMap<String, u32> = BTreeMap::new();
    let changes = loop {
        let (held, orders) = snapshot(broker, day, &mut highest, pause, tries)?;
        let changes = stops::stops(&holdings(day, below, &held, &orders, prices))?;
        if changes.cancel.is_empty() {
            break changes;
        }
        let mut cancelled = BTreeSet::new();
        for id in &changes.cancel {
            let key = Key::read(id).ok_or_else(|| Fault::Input(format!("{id} is not an order of ours")))?;
            if !matches!(key.kind, Kind::Stop(_)) {
                return Err(Fault::Input(format!("{id} is not a stop")));
            }
            broker.cancel(&key)?;
            cancelled.insert(id.clone());
        }
        wait_clear(broker, &cancelled, day, &mut highest, pause, tries)?;
    };

    let mut placed = Vec::new();
    for place in &changes.place {
        let top = highest.entry(place.name.clone()).or_insert(0);
        let number = top
            .checked_add(1)
            .ok_or_else(|| Fault::Rule(format!("too many stops for {}", place.name)))?;
        *top = number;
        let key = Key {
            day: day.to_owned(),
            name: place.name.clone(),
            kind: Kind::Stop(number),
        };
        broker.place(&Ticket {
            key: key.clone(),
            shares: place.shares,
            stop: Some(place.price),
        })?;
        placed.push((place.name.clone(), key));
    }
    let mut without = changes.without;
    if !placed.is_empty() {
        let orders = broker.orders()?;
        for (name, key) in placed {
            let text = key.text();
            let known = orders.iter().find(|known| known.key == text);
            let protected = known.is_some_and(|known| known.open);
            let ended = known.is_some_and(|known| known.filled >= known.order.shares);
            if !protected && !ended {
                without.push(name);
            }
        }
    }
    Ok(without)
}

/// Reads holdings and orders that agree, taking both again if an order filled between the two.
fn snapshot(
    broker: &mut dyn Broker,
    day: &str,
    highest: &mut BTreeMap<String, u32>,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<(ByName<u64>, Vec<Known>), Fault> {
    for attempt in 0..=tries {
        let mut orders = broker.orders()?;
        note_highest(highest, day, &orders);
        let held = broker.held()?;
        let mut after = broker.orders()?;
        note_highest(highest, day, &after);
        // The broker may list the same orders in any order.
        orders.sort_by(|a, b| a.key.cmp(&b.key));
        after.sort_by(|a, b| a.key.cmp(&b.key));
        if orders == after {
            return Ok((held, after));
        }
        if attempt < tries {
            pause();
        }
    }
    Err(Fault::Rule("orders changed between two questions".into()))
}

fn note_highest(highest: &mut BTreeMap<String, u32>, day: &str, orders: &[Known]) {
    for known in orders {
        let Some(key) = Key::read(&known.key) else {
            continue;
        };
        if key.day != day {
            continue;
        }
        if let Kind::Stop(number) = key.kind {
            let top = highest.entry(key.name).or_insert(0);
            *top = (*top).max(number);
        }
    }
}

fn holdings(day: &str, below: f64, held: &ByName<u64>, orders: &[Known], prices: &ByName<f64>) -> Holdings {
    let mut other_sells: ByName<u64> = ByName::new();
    let mut stops = Vec::new();
    for known in orders
        .iter()
        .filter(|known| known.open && known.order.side == Side::Sell)
    {
        let shares = known.order.shares.saturating_sub(known.filled);
        match Key::read(&known.key) {
            Some(key) if matches!(key.kind, Kind::Stop(_)) => stops.push(Stop {
                id: known.key.clone(),
                name: key.name,
                day: key.day,
                shares,
            }),
            _ => {
                let sold = other_sells.entry(known.order.name.clone()).or_insert(0);
                *sold = sold.saturating_add(shares);
            }
        }
    }
    Holdings {
        day: day.to_owned(),
        below,
        held: held.clone(),
        prices: prices.clone(),
        other_sells,
        stops,
    }
}

fn wait_clear(
    broker: &mut dyn Broker,
    cancelled: &BTreeSet<String>,
    day: &str,
    highest: &mut BTreeMap<String, u32>,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<(), Fault> {
    for _ in 0..tries {
        pause();
        let orders = broker.orders()?;
        note_highest(highest, day, &orders);
        if !orders.iter().any(|known| known.open && cancelled.contains(&known.key)) {
            return Ok(());
        }
    }
    Err(Fault::Rule("a cancelled stop is still open".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{Account, pretend::Pretend};
    use crate::orders::Order;
    use std::{cell::Cell, rc::Rc};

    fn ticket(day: &str, name: &str, kind: Kind, shares: u64, stop: Option<f64>) -> Ticket {
        Ticket {
            key: Key {
                day: day.to_owned(),
                name: name.to_owned(),
                kind,
            },
            shares,
            stop,
        }
    }

    fn prices(name: &str, at: f64) -> ByName<f64> {
        [(name.to_owned(), at)].into()
    }

    fn is_stop(known: &Known) -> bool {
        matches!(Key::read(&known.key).map(|key| key.kind), Some(Kind::Stop(_)))
    }

    #[test]
    fn a_sell_beside_an_open_stop_leaves_a_stop_for_what_is_left() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        broker.price("AAA", 100.0)?;
        broker.slow.insert("AAA".into());
        broker.place(&ticket("2026-03-06", "AAA", Kind::Sell, 4, None))?;
        broker.place(&ticket("2026-03-06", "AAA", Kind::Stop(1), 10, Some(80.0)))?;
        let without = protect(&mut broker, "2026-03-06", 0.2, &prices("AAA", 100.0), &mut || {}, 3)?;
        assert!(without.is_empty());
        let orders = broker.orders()?;
        let open: Vec<&Known> = orders.iter().filter(|known| known.open).collect();
        assert!(open.iter().any(|known| known.key == "ne-crucible/2026-03-06/AAA/sell"));
        let stops: Vec<&&Known> = open.iter().filter(|known| is_stop(known)).collect();
        assert_eq!(stops.len(), 1);
        assert_eq!(stops[0].key, "ne-crucible/2026-03-06/AAA/stop/2");
        assert_eq!(stops[0].order.shares, 6);
        Ok(())
    }

    #[test]
    fn a_stop_that_does_not_end_is_a_fault_and_nothing_new_is_placed() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        broker.price("AAA", 100.0)?;
        broker.place(&ticket("2026-03-05", "AAA", Kind::Stop(1), 10, Some(80.0)))?;
        broker.stuck.insert("AAA".into());
        let mut pauses = 0;
        let result = protect(
            &mut broker,
            "2026-03-06",
            0.2,
            &prices("AAA", 100.0),
            &mut || pauses += 1,
            3,
        );
        assert!(result.is_err());
        assert_eq!(pauses, 3, "one pause before each question");
        let orders = broker.orders()?;
        assert_eq!(orders.len(), 1, "no new stop is placed");
        assert!(orders[0].open);
        assert_eq!(broker.held()?, [("AAA".to_owned(), 10)].into());
        Ok(())
    }

    #[test]
    fn free_asks_until_the_stop_has_ended() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        broker.price("AAA", 100.0)?;
        broker.place(&ticket("2026-03-06", "AAA", Kind::Stop(1), 10, Some(80.0)))?;
        let mut pauses = 0;
        let held = free(&mut broker, "AAA", &mut || pauses += 1, 3)?;
        assert_eq!(held, 10);
        assert_eq!(pauses, 1);
        assert!(broker.orders()?.iter().all(|known| !known.open));
        Ok(())
    }

    #[test]
    fn yesterdays_stop_is_replaced_and_todays_stays() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10), ("BBB".to_owned(), 5)].into());
        broker.price("AAA", 100.0)?;
        broker.price("BBB", 100.0)?;
        broker.place(&ticket("2026-03-05", "AAA", Kind::Stop(1), 10, Some(80.0)))?;
        broker.place(&ticket("2026-03-06", "BBB", Kind::Stop(1), 5, Some(80.0)))?;
        let all = [("AAA".to_owned(), 100.0), ("BBB".to_owned(), 100.0)].into();
        let without = protect(&mut broker, "2026-03-06", 0.2, &all, &mut || {}, 3)?;
        assert!(without.is_empty());
        let orders = broker.orders()?;
        let open: Vec<&Known> = orders.iter().filter(|known| known.open).collect();
        assert_eq!(open.len(), 2);
        assert!(
            open.iter()
                .any(|known| { known.key == "ne-crucible/2026-03-06/AAA/stop/1" && known.order.shares == 10 })
        );
        assert!(
            open.iter()
                .any(|known| known.key == "ne-crucible/2026-03-06/BBB/stop/1" && known.order.shares == 5)
        );
        assert!(
            orders
                .iter()
                .any(|known| known.key == "ne-crucible/2026-03-05/AAA/stop/1" && !known.open)
        );
        Ok(())
    }

    struct WithForeign {
        inner: Pretend,
        foreign: Vec<Known>,
        touched: bool,
    }

    impl Broker for WithForeign {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.inner.held()
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.inner.prices(names)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            let mut orders = self.inner.orders()?;
            orders.extend(self.foreign.clone());
            Ok(orders)
        }

        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            self.inner.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            if self.foreign.iter().any(|known| known.key == key.text()) {
                self.touched = true;
                return Ok(());
            }
            self.inner.cancel(key)
        }
    }

    #[test]
    fn somebody_elses_order_is_not_touched() -> Result<(), Fault> {
        let mut inner = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        inner.price("AAA", 100.0)?;
        let foreign = Known {
            key: "another-broker/2026-03-06/AAA/stop/1".into(),
            order: Order {
                name: "AAA".into(),
                side: Side::Sell,
                shares: 4,
            },
            stop: Some(80.0),
            filled: 0,
            average: 0.0,
            open: true,
        };
        let mut broker = WithForeign {
            inner,
            foreign: vec![foreign],
            touched: false,
        };
        let without = protect(&mut broker, "2026-03-06", 0.2, &prices("AAA", 100.0), &mut || {}, 3)?;
        assert!(without.is_empty());
        assert!(!broker.touched, "somebody else's stop is not cancelled");
        let orders = broker.orders()?;
        assert!(
            orders
                .iter()
                .any(|known| known.key == "another-broker/2026-03-06/AAA/stop/1" && known.open)
        );
        let ours: Vec<&Known> = orders
            .iter()
            .filter(|known| known.open && Key::read(&known.key).is_some())
            .collect();
        assert_eq!(ours.len(), 1);
        assert_eq!(ours[0].order.shares, 6);
        Ok(())
    }

    #[test]
    fn a_second_stop_on_one_day_gets_the_next_number() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        broker.price("AAA", 100.0)?;
        broker.place(&ticket("2026-03-06", "AAA", Kind::Stop(1), 5, Some(80.0)))?;
        let without = protect(&mut broker, "2026-03-06", 0.2, &prices("AAA", 100.0), &mut || {}, 3)?;
        assert!(without.is_empty());
        let orders = broker.orders()?;
        let open: Vec<&Known> = orders.iter().filter(|known| known.open).collect();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].key, "ne-crucible/2026-03-06/AAA/stop/2");
        assert_eq!(open[0].order.shares, 10);
        assert!(
            orders
                .iter()
                .any(|known| known.key == "ne-crucible/2026-03-06/AAA/stop/1" && !known.open)
        );
        Ok(())
    }

    struct FillingCancel {
        inner: Pretend,
        at: f64,
    }

    impl Broker for FillingCancel {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.inner.held()
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.inner.prices(names)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            self.inner.orders()
        }

        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            self.inner.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            self.inner.price(&key.name, self.at)?;
            self.inner.cancel(key)
        }
    }

    #[test]
    fn a_stop_filled_while_it_is_cancelled_leaves_no_stop_for_gone_shares() -> Result<(), Fault> {
        let mut inner = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        inner.price("AAA", 100.0)?;
        inner.place(&ticket("2026-03-05", "AAA", Kind::Stop(1), 10, Some(80.0)))?;
        let mut broker = FillingCancel { inner, at: 70.0 };
        let without = protect(&mut broker, "2026-03-06", 0.2, &prices("AAA", 100.0), &mut || {}, 3)?;
        assert!(without.is_empty());
        assert_eq!(broker.held()?, ByName::new());
        let orders = broker.orders()?;
        assert_eq!(orders.len(), 1);
        assert!(!orders[0].open);
        Ok(())
    }

    struct LateCancel {
        inner: Pretend,
        delay: usize,
        pending: Vec<(Key, usize)>,
    }

    impl Broker for LateCancel {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.inner.held()
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.inner.prices(names)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            let mut still = Vec::new();
            for (key, left) in self.pending.drain(..) {
                if left == 0 {
                    self.inner.cancel(&key)?;
                } else {
                    still.push((key, left - 1));
                }
            }
            self.pending = still;
            self.inner.orders()
        }

        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            self.inner.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            self.pending.push((key.clone(), self.delay));
            Ok(())
        }
    }

    #[test]
    fn free_checks_the_stop_with_one_try() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        broker.price("AAA", 100.0)?;
        broker.place(&ticket("2026-03-06", "AAA", Kind::Stop(1), 10, Some(80.0)))?;
        let held = free(&mut broker, "AAA", &mut || {}, 1)?;
        assert_eq!(held, 10);
        assert!(broker.orders()?.iter().all(|known| !known.open));
        Ok(())
    }

    #[test]
    fn a_stop_that_ends_on_the_last_question_is_freed() -> Result<(), Fault> {
        let mut inner = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        inner.price("AAA", 100.0)?;
        inner.place(&ticket("2026-03-06", "AAA", Kind::Stop(1), 10, Some(80.0)))?;
        let mut broker = LateCancel {
            inner,
            delay: 2,
            pending: Vec::new(),
        };
        let mut pauses = 0;
        let held = free(&mut broker, "AAA", &mut || pauses += 1, 3)?;
        assert_eq!(held, 10);
        assert_eq!(pauses, 3, "one pause between each two questions");
        Ok(())
    }

    struct FillsOnOrders {
        inner: Pretend,
        once: bool,
    }

    impl Broker for FillsOnOrders {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.inner.held()
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.inner.prices(names)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            if !self.once {
                self.once = true;
                self.inner.price("AAA", 70.0)?;
            }
            self.inner.orders()
        }

        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            self.inner.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            self.inner.cancel(key)
        }
    }

    #[test]
    fn a_stop_filled_between_holdings_and_orders_places_nothing() -> Result<(), Fault> {
        let mut inner = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        inner.price("AAA", 100.0)?;
        inner.place(&ticket("2026-03-05", "AAA", Kind::Stop(1), 10, Some(80.0)))?;
        let mut broker = FillsOnOrders { inner, once: false };
        let without = protect(&mut broker, "2026-03-06", 0.2, &prices("AAA", 100.0), &mut || {}, 3)?;
        assert!(without.is_empty());
        assert_eq!(broker.held()?, ByName::new());
        let orders = broker.orders()?;
        assert_eq!(orders.len(), 1);
        assert!(!orders[0].open);
        Ok(())
    }

    #[test]
    fn a_refused_stop_is_reported_without_a_stop() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        broker.price("AAA", 100.0)?;
        broker.refused.insert("AAA".into());
        let without = protect(&mut broker, "2026-03-06", 0.2, &prices("AAA", 100.0), &mut || {}, 3)?;
        assert_eq!(without, vec!["AAA".to_owned()]);
        let orders = broker.orders()?;
        assert_eq!(orders.len(), 1);
        assert!(!orders[0].open);
        Ok(())
    }

    struct AlternatingOrders {
        inner: Pretend,
        flip: bool,
    }

    impl Broker for AlternatingOrders {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.inner.held()
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.inner.prices(names)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            let mut orders = self.inner.orders()?;
            if self.flip {
                orders.reverse();
            }
            self.flip = !self.flip;
            Ok(orders)
        }

        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            self.inner.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            self.inner.cancel(key)
        }
    }

    #[test]
    fn orders_in_another_order_do_not_keep_protection_waiting() -> Result<(), Fault> {
        let mut inner = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10), ("BBB".to_owned(), 5)].into());
        inner.price("AAA", 100.0)?;
        inner.price("BBB", 100.0)?;
        inner.place(&ticket("2026-03-05", "AAA", Kind::Stop(1), 10, Some(80.0)))?;
        inner.place(&ticket("2026-03-05", "BBB", Kind::Stop(1), 5, Some(80.0)))?;
        let mut broker = AlternatingOrders { inner, flip: false };
        let all = [("AAA".to_owned(), 100.0), ("BBB".to_owned(), 100.0)].into();
        let without = protect(&mut broker, "2026-03-06", 0.2, &all, &mut || {}, 3)?;
        assert!(without.is_empty());
        let orders = broker.orders()?;
        let open: Vec<&Known> = orders.iter().filter(|known| known.open && is_stop(known)).collect();
        assert_eq!(open.len(), 2);
        Ok(())
    }

    struct RollsDayAfterCancel {
        inner: Pretend,
    }

    impl Broker for RollsDayAfterCancel {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.inner.held()
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.inner.prices(names)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            self.inner.orders()
        }

        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            self.inner.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            self.inner.cancel(key)?;
            self.inner.next_day();
            Ok(())
        }
    }

    #[test]
    fn a_stop_number_is_not_used_again_after_the_day_rolls() -> Result<(), Fault> {
        let mut inner = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        inner.price("AAA", 100.0)?;
        inner.place(&ticket("2026-03-06", "AAA", Kind::Stop(1), 5, Some(80.0)))?;
        let mut broker = RollsDayAfterCancel { inner };
        let without = protect(&mut broker, "2026-03-06", 0.2, &prices("AAA", 100.0), &mut || {}, 3)?;
        assert!(without.is_empty());
        let orders = broker.orders()?;
        let open: Vec<&Known> = orders.iter().filter(|known| known.open).collect();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].key, "ne-crucible/2026-03-06/AAA/stop/2");
        assert_eq!(open[0].order.shares, 10);
        Ok(())
    }

    struct ClearsOnPause {
        inner: Pretend,
        pending: Option<Key>,
        paused: Rc<Cell<bool>>,
    }

    impl Broker for ClearsOnPause {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.inner.held()
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.inner.prices(names)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            if self.paused.replace(false)
                && let Some(key) = self.pending.take()
            {
                self.inner.cancel(&key)?;
            }
            self.inner.orders()
        }

        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            self.inner.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            self.pending = Some(key.clone());
            Ok(())
        }
    }

    #[test]
    fn protect_pauses_before_asking_with_one_try() -> Result<(), Fault> {
        let mut inner = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        inner.price("AAA", 100.0)?;
        inner.place(&ticket("2026-03-06", "AAA", Kind::Stop(1), 5, Some(80.0)))?;
        let paused = Rc::new(Cell::new(false));
        let mut broker = ClearsOnPause {
            inner,
            pending: None,
            paused: Rc::clone(&paused),
        };
        let mut pauses = 0;
        let without = protect(
            &mut broker,
            "2026-03-06",
            0.2,
            &prices("AAA", 100.0),
            &mut || {
                pauses += 1;
                paused.set(true);
            },
            1,
        )?;
        assert!(without.is_empty());
        assert_eq!(pauses, 1);
        let orders = broker.orders()?;
        let open: Vec<&Known> = orders.iter().filter(|known| known.open && is_stop(known)).collect();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].key, "ne-crucible/2026-03-06/AAA/stop/2");
        assert_eq!(open[0].order.shares, 10);
        Ok(())
    }
}
