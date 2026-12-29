//! Takes the stops off a holding before it is sold, and keeps one on what is held.
//!
//! Both look at orders and holdings of one moment, do one thing that is missing, and look again until nothing is. So
//! what happens meanwhile, such as a stop that is filled while it is being cancelled or a sell of somebody else, is seen
//! before the next step and needs no case of its own.

use std::collections::BTreeSet;

use super::{Broker, Key, Kind, Known, Ticket, settled};
use crate::{
    Fault,
    orders::{ByName, Side},
    stops::{Holdings, Stop, stops},
};

/// Ends each open stop of ours on `name` and returns what is held then and no other order sells. Has it a stop still, it
/// is a fault, and nothing may be sold: both could sell the same shares.
pub fn free(broker: &mut dyn Broker, name: &str, pause: &mut dyn FnMut(), tries: usize) -> Result<u64, Fault> {
    loop {
        let (answer, held) = look(broker, pause, tries)?;
        let Some(key) = open_stops(&answer, name).next() else {
            let sold = other_sells(&answer).get(name).copied().unwrap_or(0);
            return Ok(held.get(name).copied().unwrap_or(0).saturating_sub(sold));
        };
        end(broker, key, pause, tries)?;
    }
}

/// Asks a stop to end, and waits until the broker says that it has.
fn end(broker: &mut dyn Broker, key: &Key, pause: &mut dyn FnMut(), tries: usize) -> Result<(), Fault> {
    broker.cancel(key)?;
    for _ in 0..=tries {
        let (answer, _) = look(broker, pause, tries)?;
        if !open_stops(&answer, &key.name).any(|open| open == key) {
            return Ok(());
        }
        pause();
    }
    Err(Fault::Rule("a stop doesn't end".into()))
}

/// Gives each holding one stop of `day` for the shares that no other order sells. Returns the names without it: there is
/// no price for it, or the broker didn't confirm it, or the one of this call is gone again. It was refused, or it sold and
/// the broker may be slow to say so, and another one could sell the same shares again. The next call looks anew.
///
/// Stops that could sell shares twice end first. A harmless old one ends only while every holding has a stop, old or new,
/// and each one that this call placed is still there. So a broker which takes none leaves one more without at most.
pub fn protect(
    broker: &mut dyn Broker,
    day: &str,
    below: f64,
    prices: &ByName<f64>,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<Vec<String>, Fault> {
    let mut placed: Vec<Key> = Vec::new();
    loop {
        let (answer, held) = look(broker, pause, tries)?;
        let changes = stops(&holdings(day, below, held, prices, &answer))?;
        let had = |name: &str| placed.iter().any(|key| key.name == name);
        let in_place = |key: &Key| {
            let mut same = answer.iter().filter(|(of, _)| of.as_ref() == Some(key));
            same.any(|(_, of)| of.open && of.confirmed)
        };
        if let Some(text) = changes.cancel.first() {
            let key = Key::read(text).ok_or_else(|| Fault::Input("a stop has no key of ours".into()))?;
            end(broker, &key, pause, tries)?;
            continue;
        }
        // Where a stop is still open, the next one waits until it has ended.
        let free = |name: &str| !had(name) && open_stops(&answer, name).next().is_none();
        if let Some(of) = changes.place.iter().find(|of| free(&of.name)) {
            let key = Key {
                day: day.to_owned(),
                kind: Kind::Stop(last(&answer, day, &of.name) + 1),
                name: of.name.clone(),
            };
            broker.place(&Ticket {
                key: key.clone(),
                shares: of.shares,
                stop: Some(of.price),
                sized: of.price,
            })?;
            placed.push(key);
            continue;
        }
        let doubtful = answer
            .iter()
            .filter(|(_, of)| of.open && !of.confirmed && of.stop.is_some());
        let mut lacking: BTreeSet<String> = doubtful.map(|(_, of)| of.order.name.clone()).collect();
        let wanted = changes.place.iter().map(|of| &of.name).chain(&changes.without);
        let mut bare = wanted.clone().filter(|name| !open_stops(&answer, name).any(in_place));
        if lacking.is_empty() && bare.next().is_none() && placed.iter().all(in_place) {
            let mut old = changes.replace.iter().filter_map(|text| Key::read(text));
            if let Some(key) = old.find(|key| !had(&key.name)) {
                end(broker, &key, pause, tries)?;
                continue;
            }
        }
        lacking.extend(wanted.cloned());
        return Ok(lacking.into_iter().collect());
    }
}

/// Each order that the broker knows, with its key if it is ours.
type Answer = Vec<(Option<Key>, Known)>;

fn look(broker: &mut dyn Broker, pause: &mut dyn FnMut(), tries: usize) -> Result<(Answer, ByName<u64>), Fault> {
    let (orders, held) = settled(broker, |broker| broker.held(), pause, tries)?;
    let answer: Result<Answer, Fault> = orders.into_iter().map(|of| Ok((of.ours()?, of))).collect();
    Ok((answer?, held))
}

fn open_stops<'a>(answer: &'a Answer, name: &'a str) -> impl Iterator<Item = &'a Key> {
    let open = answer.iter().filter(|(_, of)| of.open);
    let ours = open.filter_map(|(key, _)| key.as_ref());
    ours.filter(move |key| key.name == name && key.kind.is_stop())
}

/// The number of the day's last stop, or 0. The answer also has those that ended, so no key goes twice.
fn last(answer: &Answer, day: &str, name: &str) -> u32 {
    let ours = answer.iter().filter_map(|(key, _)| key.as_ref());
    let numbers = ours.filter_map(|key| match key.kind {
        Kind::Stop(number) if key.day == day && key.name == name => Some(number),
        _ => None,
    });
    numbers.max().unwrap_or(0)
}

fn holdings(day: &str, below: f64, held: ByName<u64>, prices: &ByName<f64>, answer: &Answer) -> Holdings {
    let ours = answer.iter().filter(|(_, of)| of.open);
    let ours = ours.filter_map(|(key, of)| Some((key.as_ref().filter(|key| key.kind.is_stop())?, of)));
    let stops = ours.map(|(key, of)| Stop {
        id: of.key.clone(),
        name: key.name.clone(),
        day: key.day.clone(),
        shares: of.order.shares - of.filled,
    });
    Holdings {
        day: day.to_owned(),
        below,
        held,
        prices: prices.clone(),
        other_sells: other_sells(answer),
        stops: stops.collect(),
    }
}

/// The shares of each name that open orders still sell, without our stops.
fn other_sells(answer: &Answer) -> ByName<u64> {
    let mut all = ByName::new();
    for (key, of) in answer {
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
        /// With each answer of `held`, so many shares of the open order that isn't a stop are filled just before it.
        fills: Vec<u64>,
        others: Vec<Known>,
        /// It joins the others once we have placed something or asked it to end.
        joins: Option<Known>,
        /// `held` never changes.
        stuck: bool,
        /// It takes no new order.
        deaf: bool,
    }

    impl Broker for Busy {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            if !self.fills.is_empty() && self.fills[0] > 0 {
                self.inner.fill("AAA", self.fills[0])?;
            }
            self.fills = self.fills.split_off(1.min(self.fills.len()));
            if self.stuck {
                return Ok([("AAA".to_owned(), 10)].into());
            }
            self.inner.held()
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.inner.prices(names)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            for (key, left) in &mut self.ending {
                if *left == 0 {
                    self.inner.cancel(key)?;
                }
                *left = left.saturating_sub(1);
            }
            let mut orders = self.inner.orders()?;
            orders.extend(self.others.clone());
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
            others: Vec::new(),
            joins: None,
            stuck: false,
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
        protect(broker, DAY, 0.2, &[("AAA".to_owned(), 100.0)].into(), &mut || {}, 5)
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
        assert!(protect(&mut broker, DAY, 0.2, &prices, &mut || {}, 5)?.is_empty());
        let shares: Vec<u64> = open(&mut broker)?.into_iter().map(|(_, shares)| shares).collect();
        assert_eq!(shares, [10, 6]);
        Ok(())
    }

    #[test]
    fn stops_are_filled_one_after_the_other_for_the_same_shares() -> Result<(), Fault> {
        let mut broker = busy()?;
        // The price is under each stop, and the broker goes on saying that 10 are held.
        broker.inner.held.insert("AAA".into(), 100);
        broker.inner.price("AAA", 70.0)?;
        broker.stuck = true;
        assert_eq!(protected(&mut broker)?, ["AAA"]);
        assert_eq!(broker.inner.held["AAA"], 90);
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
        let prices = [("AAA".to_owned(), 100.0), ("BBB".to_owned(), 100.0)].into();
        protect(broker, DAY, 0.2, &prices, &mut || {}, 5)
    }

    #[test]
    fn two_holdings_are_without_a_stop_at_once() -> Result<(), Fault> {
        // The first old stop doesn't end.
        let mut broker = two()?;
        broker.late = 100;
        assert!(both(&mut broker).is_err());
        assert_eq!(broker.ending.len(), 1);
        // The first new stop is refused.
        let mut broker = two()?;
        broker.inner.refused.insert("AAA".into());
        assert_eq!(both(&mut broker)?, ["AAA", "BBB"]);
        assert_eq!(open(&mut broker)?.len(), 1);
        // And there is no price for another one in the next call.
        let prices = [("BBB".to_owned(), 100.0)].into();
        assert_eq!(protect(&mut broker, DAY, 0.2, &prices, &mut || {}, 5)?, ["AAA", "BBB"]);
        assert_eq!(open(&mut broker)?.len(), 1);
        // It sells at once, so the holding is gone.
        let mut broker = two()?;
        broker.falls = Some(70.0);
        broker.late = 1;
        broker.inner.held.insert("AAA".into(), 20);
        assert_eq!(both(&mut broker)?, ["BBB"]);
        assert!(!broker.inner.held.contains_key("AAA"));
        assert_eq!(open(&mut broker)?.len(), 1);
        // There is no price for a new one.
        let mut broker = two()?;
        let lacking = protect(&mut broker, DAY, 0.2, &ByName::new(), &mut || {}, 5)?;
        assert_eq!(lacking, ["AAA", "BBB"]);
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
    fn a_sell_filled_between_two_answers_leaves_no_share_without_a_stop() -> Result<(), Fault> {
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
        for (name, stop, filled) in [("BBB", Some(80.0), 0), ("AAA", None, 0), ("AAA", Some(80.0), 5)] {
            let mut broker = busy()?;
            broker.others.push(Known {
                key: key.into(),
                order: Order {
                    name: name.into(),
                    side: Side::Sell,
                    shares: 4,
                },
                stop,
                filled,
                average: 80.0,
                open: true,
                confirmed: true,
            });
            assert!(protected(&mut broker).is_err());
            assert!(broker.ending.is_empty() && open(&mut broker)?.is_empty());
        }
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
