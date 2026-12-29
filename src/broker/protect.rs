//! Takes the stops off a holding before it is sold, and keeps one on what is held.
//!
//! Both look at orders and holdings of one moment, do one thing that is missing, and look again until nothing is. All that
//! they know is in that look: which stops are open, confirmed or about to end. So what happens meanwhile, or what an
//! earlier call left behind, needs no memory and no case of its own.

use std::collections::BTreeSet;

use super::{Broker, Key, Kind, Known, Orders, Ticket, settled};
use crate::{
    Fault,
    orders::{ByName, Side},
    stops::{Holdings, Stop, stops},
};

/// Ends each open stop of ours on `name` and returns what is held then and no other order sells. Has it a stop still, it
/// is a fault, and nothing may be sold: both could sell the same shares.
pub fn free(broker: &mut dyn Broker, name: &str, pause: &mut dyn FnMut(), tries: usize) -> Result<u64, Fault> {
    let mut left = tries;
    loop {
        let (orders, held) = settled(broker, |broker| broker.held(), pause, tries)?;
        let mut open = open_stops(&orders).filter(|(key, _)| key.name == name).peekable();
        if open.peek().is_none() {
            let sold = other_sells(&orders).get(name).copied().unwrap_or(0);
            return Ok(held.get(name).copied().unwrap_or(0).saturating_sub(sold));
        }
        if let Some((key, _)) = open.find(|(_, of)| !of.ending) {
            broker.cancel(key)?;
            left = tries;
        } else if left > 0 {
            pause();
            left -= 1;
        } else {
            return Err(Fault::Rule("a stop doesn't end".into()));
        }
    }
}

/// What the last look of `protect` showed.
#[derive(Debug)]
pub struct Protected {
    pub orders: Orders,
    /// The names that were held at that moment without a stop that surely covers them.
    pub lacking: Vec<String>,
}

/// Gives each holding one stop of `day` for the shares that no other order sells. Without it stays a name if there is
/// no price for it, or the broker didn't take or confirm it, or an old one is still about to end.
///
/// Stops that could sell shares twice end first. A harmless old one ends only while every holding has a stop, old or new,
/// that the broker confirmed and that isn't about to end. So a broker which takes none leaves one more without at most.
pub fn protect(
    broker: &mut dyn Broker,
    day: &str,
    below: f64,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<Protected, Fault> {
    // One new stop for a name in a call, so that a broker which refuses it isn't asked for ever.
    let mut placed = BTreeSet::new();
    let mut left = tries;
    loop {
        // The prices too, because an order may come or be filled while they are asked for.
        let ask = |broker: &mut dyn Broker| {
            let held = broker.held()?;
            let prices = broker.prices(&held.keys().cloned().collect())?;
            Ok((held, prices))
        };
        let (orders, (held, prices)) = settled(broker, ask, pause, tries)?;
        let changes = stops(&holdings(day, below, held, prices, &orders))?;
        // The broker can't end what it doesn't know.
        let key = |id: &String| {
            let mut same = open_stops(&orders).filter(|(key, of)| of.confirmed && key.text() == *id);
            same.next().map(|(key, _)| key)
        };
        if let Some(key) = changes.cancel.iter().find_map(key) {
            broker.cancel(key)?;
            left = tries;
            continue;
        }
        // Where a stop is still open, the next one waits until it has ended.
        let free = |name: &String| !placed.contains(name) && !open_stops(&orders).any(|(key, _)| key.name == *name);
        if let Some(of) = changes.place.iter().find(|of| free(&of.name)) {
            let key = Key {
                day: day.to_owned(),
                kind: Kind::Stop(last(&orders, day, &of.name) + 1),
                name: of.name.clone(),
            };
            broker.place(&Ticket {
                key,
                shares: of.shares,
                stop: Some(of.price),
                sized: of.price,
            })?;
            placed.insert(of.name.clone());
            left = tries;
            continue;
        }
        let (sure, doubtful): (Vec<_>, Vec<_>) = open_stops(&orders).partition(|(_, of)| of.confirmed && !of.ending);
        let mut lacking: BTreeSet<String> = doubtful.into_iter().map(|(key, _)| key.name.clone()).collect();
        let wanted = changes.place.iter().map(|of| &of.name).chain(&changes.without);
        let mut bare = wanted
            .clone()
            .filter(|name| !sure.iter().any(|(key, _)| key.name == **name));
        if lacking.is_empty() && bare.next().is_none() {
            let mut old = changes.replace.iter().filter_map(key);
            if let Some(key) = old.find(|key| !placed.contains(&key.name)) {
                broker.cancel(key)?;
                left = tries;
                continue;
            }
        }
        if left > 0 && open_stops(&orders).any(|(_, of)| of.ending) {
            pause();
            left -= 1;
            continue;
        }
        lacking.extend(wanted.cloned());
        let lacking = lacking.into_iter().collect();
        return Ok(Protected { orders, lacking });
    }
}

/// Our stops that can still be filled.
fn open_stops(orders: &Orders) -> impl Iterator<Item = (&Key, &Known)> {
    let ours = orders.iter().filter_map(|(key, of)| Some((key.as_ref()?, of)));
    ours.filter(|(key, of)| of.open && key.kind.is_stop())
}

/// The number of the day's last stop, or 0. The orders also have those that ended, so no key goes twice.
fn last(orders: &Orders, day: &str, name: &str) -> u32 {
    let ours = orders.iter().filter_map(|(key, _)| key.as_ref());
    let numbers = ours.filter_map(|key| match key.kind {
        Kind::Stop(number) if key.day == day && key.name == name => Some(number),
        _ => None,
    });
    numbers.max().unwrap_or(0)
}

fn holdings(day: &str, below: f64, held: ByName<u64>, prices: ByName<f64>, orders: &Orders) -> Holdings {
    let stops = open_stops(orders).map(|(key, of)| Stop {
        id: of.key.clone(),
        name: key.name.clone(),
        day: key.day.clone(),
        shares: of.order.shares - of.filled,
        ending: of.ending,
    });
    Holdings {
        day: day.to_owned(),
        below,
        held,
        prices,
        other_sells: other_sells(orders),
        stops: stops.collect(),
    }
}

/// The shares of each name that open orders still sell, without our stops.
fn other_sells(orders: &Orders) -> ByName<u64> {
    let mut all = ByName::new();
    for (key, of) in orders {
        let stop = key.as_ref().is_some_and(|key| key.kind.is_stop());
        if of.open && of.order.side == Side::Sell && !stop {
            let shares: &mut u64 = all.entry(of.order.name.clone()).or_default();
            *shares = shares.saturating_add(of.order.shares - of.filled);
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{Account, journal::Journal, logged::Logged, pretend::Pretend},
        orders::Order,
    };

    const DAY: &str = "2026-03-06";

    /// A broker at which things happen between two questions.
    struct Busy {
        inner: Pretend,
        /// How many times `orders` still shows a stop open after it was asked to end.
        late: usize,
        ending: Vec<(Key, usize)>,
        /// The price falls to this when a stop is asked to end.
        falls: Option<f64>,
        /// With each orders of `held`, so many shares of the open order that isn't a stop are filled just before it.
        fills: Vec<u64>,
        /// After so many more questions about orders, holdings and prices, that order is filled.
        whole_after: Option<usize>,
        /// After so many more, somebody else sells four shares of AAA.
        sells_after: Option<usize>,
        others: Vec<Known>,
        /// What it says a name costs, if it isn't the price at which it fills orders. `None` if it has no price.
        quotes: ByName<Option<f64>>,
        /// Only the first answer has them.
        once: bool,
        /// It joins the others once we have placed something or asked it to end.
        joins: Option<Known>,
        /// It takes no new order.
        deaf: bool,
    }

    impl Busy {
        fn asked(&mut self) -> Result<(), Fault> {
            if self.whole_after == Some(0) {
                self.inner.fill("AAA", 5)?;
            }
            if self.sells_after == Some(0) {
                self.others.push(sells("AAA", None));
            }
            for left in [&mut self.whole_after, &mut self.sells_after] {
                *left = left.and_then(|left| left.checked_sub(1));
            }
            Ok(())
        }
    }

    impl Broker for Busy {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.asked()?;
            if !self.fills.is_empty() && self.fills[0] > 0 {
                self.inner.fill("AAA", self.fills[0])?;
            }
            self.fills = self.fills.split_off(1.min(self.fills.len()));
            self.inner.held()
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.asked()?;
            let mut prices = self.inner.prices(names)?;
            for (name, quote) in &self.quotes {
                prices.remove(name);
                prices.extend(quote.map(|at| (name.clone(), at)));
            }
            Ok(prices)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            self.asked()?;
            for (key, left) in &mut self.ending {
                if *left == 0 {
                    self.inner.cancel(key)?;
                }
                *left = left.saturating_sub(1);
            }
            let mut orders = self.inner.orders()?;
            for of in &mut orders {
                of.ending = self.ending.iter().any(|(key, _)| key.text() == of.key);
            }
            orders.extend(self.others.clone());
            if self.once {
                self.others.clear();
            }
            Ok(orders)
        }

        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            if self.deaf {
                return Err(Fault::Rule("the broker takes no order".into()));
            }
            let name = &ticket.key.name;
            let orders = self.inner.orders()?;
            let mut stops = orders.iter().filter(|of| of.open && of.stop.is_some());
            assert!(!stops.any(|of| of.order.name == *name), "two stops of {name} at once");
            self.others.extend(self.joins.take());
            self.inner.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            if let Some(at) = self.falls {
                self.inner.price(&key.name, at)?;
            }
            self.others.extend(self.joins.take());
            self.ending.push((key.clone(), self.late));
            Ok(())
        }
    }

    /// Ten shares of AAA at 100.
    fn busy() -> Result<Busy, Fault> {
        let mut inner = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        inner.price("AAA", 100.0)?;
        Ok(Busy {
            inner,
            late: 0,
            ending: Vec::new(),
            falls: None,
            fills: Vec::new(),
            whole_after: None,
            sells_after: None,
            others: Vec::new(),
            quotes: ByName::new(),
            once: false,
            joins: None,
            deaf: false,
        })
    }

    fn place(broker: &mut Busy, day: &str, kind: Kind, shares: u64) -> Result<(), Fault> {
        broker.inner.place(&Ticket {
            key: Key {
                day: day.to_owned(),
                name: "AAA".into(),
                kind,
            },
            shares,
            stop: kind.is_stop().then_some(80.0),
            sized: 100.0,
        })
    }

    fn protected(broker: &mut Busy) -> Result<Vec<String>, Fault> {
        protect(broker, DAY, 0.2, &mut || {}, 5).map(|of| of.lacking)
    }

    /// The open stops, each with its shares.
    fn open(broker: &mut Busy) -> Result<Vec<(String, u64)>, Fault> {
        let orders = broker.inner.orders()?;
        let stops = orders.iter().filter(|of| of.open && of.stop.is_some());
        Ok(stops.map(|of| (of.key.clone(), of.order.shares)).collect())
    }

    fn stop(day: &str, number: u32, shares: u64) -> Vec<(String, u64)> {
        vec![(format!("ne-crucible/{day}/AAA/stop/{number}"), shares)]
    }

    #[test]
    fn nothing_is_sold_beside_a_stop_that_does_not_end() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.late = 100;
        place(&mut broker, DAY, Kind::Stop(1), 10)?;
        assert!(free(&mut broker, "AAA", &mut || {}, 3).is_err());
        Ok(())
    }

    #[test]
    fn shares_that_the_stop_sold_while_it_ended_are_not_sold_again() -> Result<(), Fault> {
        let mut broker = busy()?;
        (broker.late, broker.falls) = (2, Some(70.0));
        place(&mut broker, DAY, Kind::Stop(1), 6)?;
        assert_eq!(free(&mut broker, "AAA", &mut || {}, 3)?, 4);
        Ok(())
    }

    #[test]
    fn yesterdays_stop_is_replaced_once_it_ended_and_todays_stays() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.late = 2;
        place(&mut broker, "2026-03-05", Kind::Stop(1), 10)?;
        for _ in 0..2 {
            assert!(protected(&mut broker)?.is_empty());
            assert_eq!(open(&mut broker)?, stop(DAY, 1, 10));
        }
        Ok(())
    }

    /// An order of somebody else.
    fn sells(name: &str, stop: Option<f64>) -> Known {
        Known {
            key: "somebody".into(),
            order: Order {
                name: name.into(),
                side: Side::Sell,
                shares: 4,
            },
            stop,
            filled: 0,
            average: 0.0,
            open: true,
            confirmed: true,
            ending: false,
        }
    }

    #[test]
    fn shares_that_somebody_else_sells_are_sold_twice() -> Result<(), Fault> {
        let mut broker = busy()?;
        place(&mut broker, DAY, Kind::Stop(1), 6)?;
        broker.others.push(sells("AAA", None));
        assert_eq!(free(&mut broker, "AAA", &mut || {}, 3)?, 6);
        // One that comes while the stop of another name is placed.
        let mut broker = busy()?;
        broker.inner = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10), ("BBB".to_owned(), 10)].into());
        let prices: ByName<f64> = [("AAA".to_owned(), 100.0), ("BBB".to_owned(), 100.0)].into();
        for name in prices.keys() {
            broker.inner.price(name, 100.0)?;
        }
        broker.joins = Some(sells("BBB", None));
        assert!(protect(&mut broker, DAY, 0.2, &mut || {}, 5)?.lacking.is_empty());
        let shares: Vec<u64> = open(&mut broker)?.into_iter().map(|(_, shares)| shares).collect();
        assert_eq!(shares, [10, 6]);
        Ok(())
    }

    const BEFORE: &str = "2026-03-05";

    fn stop_of(name: &str, number: u32, shares: u64) -> Ticket {
        Ticket {
            key: Key {
                day: BEFORE.into(),
                name: name.into(),
                kind: Kind::Stop(number),
            },
            shares,
            stop: Some(80.0),
            sized: 100.0,
        }
    }

    /// Ten shares each of AAA and BBB at 100, each with a stop of the day before.
    fn two() -> Result<Busy, Fault> {
        let mut broker = busy()?;
        for name in ["AAA", "BBB"] {
            broker.inner.held.insert(name.into(), 10);
            broker.inner.price(name, 100.0)?;
            broker.inner.place(&stop_of(name, 1, 10))?;
        }
        Ok(broker)
    }

    fn both(broker: &mut dyn Broker) -> Result<Vec<String>, Fault> {
        protect(broker, DAY, 0.2, &mut || {}, 5).map(|of| of.lacking)
    }

    #[test]
    fn two_holdings_are_without_a_stop_at_once() -> Result<(), Fault> {
        // The first old stop doesn't end.
        let mut broker = two()?;
        broker.late = 100;
        assert_eq!(both(&mut broker)?, ["AAA", "BBB"]);
        assert_eq!(broker.ending.len(), 1);
        // The next call finds it like that, and there is no price for a new one any more.
        broker.quotes.insert("AAA".into(), None);
        assert_eq!(both(&mut broker)?, ["AAA", "BBB"]);
        assert_eq!(broker.ending.len(), 1);
        // The first new stop is refused.
        let mut broker = two()?;
        broker.inner.refused.insert("AAA".into());
        assert_eq!(both(&mut broker)?, ["AAA", "BBB"]);
        assert_eq!(open(&mut broker)?.len(), 1);
        // And there is no price for another one in the next call.
        broker.quotes.insert("AAA".into(), None);
        assert_eq!(both(&mut broker)?, ["AAA", "BBB"]);
        assert_eq!(open(&mut broker)?.len(), 1);
        // There is no price for a new one.
        let mut broker = two()?;
        broker.quotes = [("AAA".to_owned(), None), ("BBB".to_owned(), None)].into();
        assert_eq!(both(&mut broker)?, ["AAA", "BBB"]);
        assert_eq!(open(&mut broker)?.len(), 2);
        Ok(())
    }

    #[test]
    fn a_stop_that_nobody_confirmed_counts_as_one() -> Result<(), Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-protect-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder)?;
        let journal = Journal::open(&folder, DAY)?;
        let mut broker = two()?;
        broker.deaf = true;
        for _ in 0..2 {
            let mut logged = Logged {
                broker: &mut broker,
                journal: &journal,
                run: "run",
            };
            assert_eq!(both(&mut logged)?, ["AAA", "BBB"]);
            assert_eq!(open(&mut broker)?.len(), 1);
        }
        // It would sell too many by now. The broker can't end it, but it ends the one of the other holding.
        broker.inner.held = [("AAA".to_owned(), 5), ("BBB".to_owned(), 5)].into();
        let mut logged = Logged {
            broker: &mut broker,
            journal: &journal,
            run: "run",
        };
        assert_eq!(both(&mut logged)?, ["AAA", "BBB"]);
        assert!(open(&mut broker)?.is_empty());
        Ok(())
    }

    #[test]
    fn a_stop_that_fits_again_while_it_ends_is_not_replaced() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.late = 2;
        place(&mut broker, DAY, Kind::Stop(1), 6)?;
        broker.joins = Some(sells("AAA", None));
        assert!(protected(&mut broker)?.is_empty());
        assert_eq!(open(&mut broker)?, stop(DAY, 2, 6));
        Ok(())
    }

    #[test]
    fn stops_that_sell_shares_twice_stay_because_no_new_one_can_go() -> Result<(), Fault> {
        let mut broker = two()?;
        broker.deaf = true;
        broker.inner.held.insert("BBB".into(), 4);
        broker.inner.held.insert("CCC".into(), 10);
        broker.inner.price("CCC", 100.0)?;
        for number in [1, 2] {
            broker.inner.place(&stop_of("CCC", number, 5))?;
        }
        assert!(both(&mut broker).is_err(), "the broker takes no order");
        let left: Vec<u64> = open(&mut broker)?.into_iter().map(|(_, shares)| shares).collect();
        assert_eq!(left, [10, 5]);
        // One that doesn't end doesn't keep the others either.
        let mut broker = two()?;
        broker.late = 100;
        broker.inner.held.clear();
        assert_eq!(both(&mut broker)?, ["AAA", "BBB"]);
        assert_eq!(broker.ending.len(), 2);
        Ok(())
    }

    #[test]
    fn a_stop_of_somebody_else_stays_and_its_shares_are_not_sold_twice() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.others.push(sells("AAA", Some(80.0)));
        assert!(protected(&mut broker)?.is_empty());
        assert_eq!(open(&mut broker)?, stop(DAY, 1, 6));
        assert!(broker.ending.is_empty());
        Ok(())
    }

    #[test]
    fn a_second_stop_on_one_day_gets_a_key_of_its_own() -> Result<(), Fault> {
        let mut broker = busy()?;
        place(&mut broker, DAY, Kind::Stop(1), 5)?;
        assert!(protected(&mut broker)?.is_empty());
        assert_eq!(open(&mut broker)?, stop(DAY, 2, 10));
        Ok(())
    }

    #[test]
    fn a_stop_filled_while_it_ends_leaves_none_for_shares_that_are_gone() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.falls = Some(70.0);
        place(&mut broker, "2026-03-05", Kind::Stop(1), 10)?;
        assert!(protected(&mut broker)?.is_empty());
        assert!(open(&mut broker)?.is_empty());
        Ok(())
    }

    #[test]
    fn a_sell_filled_between_two_orderss_leaves_no_share_without_a_stop() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.inner.slow.insert("AAA".into());
        place(&mut broker, DAY, Kind::Sell, 8)?;
        broker.fills = vec![8];
        assert!(protected(&mut broker)?.is_empty());
        assert_eq!(open(&mut broker)?, stop(DAY, 1, 2));
        Ok(())
    }

    #[test]
    fn shares_bought_after_the_new_stop_sold_get_a_stop_of_their_own() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.inner.slow.insert("AAA".into());
        place(&mut broker, DAY, Kind::Buy, 5)?;
        // The price is under the stop already, so it sells all 10 at once. Then the buy is filled.
        broker.inner.price("AAA", 70.0)?;
        broker.quotes.insert("AAA".into(), Some(100.0));
        broker.fills = vec![0, 5];
        // They get it with the next call.
        assert_eq!(protected(&mut broker)?, ["AAA"]);
        assert!(protected(&mut broker)?.is_empty());
        let stops: Vec<u64> = broker
            .inner
            .orders()?
            .iter()
            .filter(|of| of.stop.is_some())
            .map(|of| of.filled)
            .collect();
        assert_eq!(stops, [10, 5]);
        Ok(())
    }

    #[test]
    fn an_order_that_does_not_fit_its_key_changes_nothing() -> Result<(), Fault> {
        let key = "ne-crucible/2026-03-05/AAA/stop/1";
        for (name, stop, filled, average) in [
            ("BBB", Some(80.0), 0, 0.0),
            ("AAA", None, 0, 0.0),
            ("AAA", Some(80.0), 5, 80.0),
            ("AAA", Some(80.0), 3, 0.0),
            ("AAA", Some(80.0), 3, f64::NAN),
        ] {
            for once in [false, true] {
                let mut broker = busy()?;
                broker.once = once;
                broker.others.push(Known {
                    key: key.into(),
                    filled,
                    average,
                    ..sells(name, stop)
                });
                assert!(protected(&mut broker).is_err(), "{name} {stop:?} {filled} {once}");
                assert!(broker.ending.is_empty() && open(&mut broker)?.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn a_fill_is_shown_and_its_holding_without_a_stop_is_not() -> Result<(), Fault> {
        // One look asks for orders, holdings, prices and orders again. The buy is filled before one of these, or after all.
        for (after, filled) in [(0, true), (1, true), (2, true), (3, true), (4, false)] {
            let mut broker = busy()?;
            broker.inner.held.clear();
            broker.inner.slow.insert("AAA".into());
            place(&mut broker, DAY, Kind::Buy, 5)?;
            broker.inner.refused.insert("AAA".into());
            broker.whole_after = Some(after);
            let seen = protect(&mut broker, DAY, 0.2, &mut || {}, 5)?;
            assert_eq!(seen.orders.iter().any(|(_, of)| of.filled == 5), filled, "{after}");
            assert_eq!(!seen.lacking.is_empty(), filled, "{after}");
        }
        Ok(())
    }

    #[test]
    fn a_sell_that_comes_while_prices_are_asked_sells_the_shares_of_the_new_stop() -> Result<(), Fault> {
        for after in 0..4 {
            let mut broker = busy()?;
            broker.sells_after = Some(after);
            assert!(protected(&mut broker)?.is_empty());
            assert_eq!(open(&mut broker)?, stop(DAY, 1, 6), "{after}");
        }
        Ok(())
    }

    #[test]
    fn a_name_bought_while_another_gets_its_stop_has_no_price_and_stays_without() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.inner.held = [("BBB".to_owned(), 10)].into();
        broker.inner.price("BBB", 100.0)?;
        broker.inner.slow.insert("AAA".into());
        place(&mut broker, DAY, Kind::Buy, 5)?;
        // After the first look.
        broker.whole_after = Some(4);
        assert!(both(&mut broker)?.is_empty());
        assert_eq!(broker.inner.held.get("AAA"), Some(&5));
        assert_eq!(open(&mut broker)?.len(), 2);
        Ok(())
    }

    #[test]
    fn a_holding_whose_stop_is_refused_is_reported() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.inner.refused.insert("AAA".into());
        assert_eq!(protected(&mut broker)?, ["AAA"]);
        Ok(())
    }
}
