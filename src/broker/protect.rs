//! Takes the stops off a holding before it is sold, and keeps one on what is held.
//!
//! Both look at orders and holdings of one moment, do what is missing, and look again until nothing is. So what happens
//! meanwhile, such as a stop that is filled while it is being cancelled, is seen in the next look and needs no case of
//! its own.

use std::collections::{BTreeMap, BTreeSet};

use super::{Broker, Key, Kind, Known, Ticket, settled};
use crate::{
    Fault,
    orders::{ByName, Side},
    stops::{Holdings, Stop, stops},
};

/// Ends each open stop of ours on `name` and returns what is held then. Has it a stop still, it is a fault, and nothing
/// may be sold: both could sell the same shares.
pub fn free(broker: &mut dyn Broker, name: &str, pause: &mut dyn FnMut(), tries: usize) -> Result<u64, Fault> {
    for _ in 0..=tries {
        let (answer, held) = look(broker, pause, tries)?;
        let mut open = open_stops(&answer, name).peekable();
        if open.peek().is_none() {
            return Ok(held.get(name).copied().unwrap_or(0));
        }
        for key in open {
            broker.cancel(key)?;
        }
        pause();
    }
    Err(Fault::Rule("a stop is still open".into()))
}

/// Gives each holding one stop of `day` for the shares that no other order sells. Returns the names without one: there is
/// no price for it, or the broker refused it.
pub fn protect(
    broker: &mut dyn Broker,
    day: &str,
    below: f64,
    prices: &ByName<f64>,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<Vec<String>, Fault> {
    // Names whose last stop we placed and didn't ask to end.
    let mut placed = BTreeSet::new();
    for _ in 0..=tries {
        let (answer, held) = look(broker, pause, tries)?;
        let changes = stops(&holdings(day, below, held, prices, &answer))?;
        let (refused, place): (Vec<_>, Vec<_>) = changes
            .place
            .into_iter()
            .partition(|of| placed.contains(&of.name) && refused(&answer, day, &of.name));
        let old: Vec<String> = changes.cancel.into_iter().chain(changes.replace).collect();
        if old.is_empty() && place.is_empty() {
            let refused = refused.into_iter().map(|of| of.name);
            return Ok(changes.without.into_iter().chain(refused).collect());
        }
        for text in &old {
            let key = Key::read(text).ok_or_else(|| Fault::Input("a stop has no key of ours".into()))?;
            broker.cancel(&key)?;
            placed.remove(&key.name);
        }
        // Where a stop is still open, the next one waits until it has ended.
        for of in place {
            if open_stops(&answer, &of.name).next().is_some() {
                continue;
            }
            let key = Key {
                day: day.to_owned(),
                kind: Kind::Stop(last(&answer, day, &of.name).map_or(0, |(number, _)| number) + 1),
                name: of.name.clone(),
            };
            broker.place(&Ticket {
                key,
                shares: of.shares,
                stop: Some(of.price),
                sized: of.price,
            })?;
            placed.insert(of.name);
        }
        pause();
    }
    Err(Fault::Rule("the stops don't become what they should be".into()))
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

/// The last stop of this day and its number. The answer also has those that ended, so no key goes twice.
fn last<'a>(answer: &'a Answer, day: &str, name: &str) -> Option<(u32, &'a Known)> {
    let ours = answer.iter().filter_map(|(key, of)| Some((key.as_ref()?, of)));
    let numbers = ours.filter_map(|(key, of)| match key.kind {
        Kind::Stop(number) if key.day == day && key.name == name => Some((number, of)),
        _ => None,
    });
    numbers.max_by_key(|(number, _)| *number)
}

/// Whether the last stop ended without having sold anything. One that sold may be followed by another.
fn refused(answer: &Answer, day: &str, name: &str) -> bool {
    last(answer, day, name).is_none_or(|(_, of)| !of.open && of.filled == 0)
}

fn holdings(day: &str, below: f64, held: ByName<u64>, prices: &ByName<f64>, answer: &Answer) -> Holdings {
    let mut all = Holdings {
        day: day.to_owned(),
        below,
        held,
        prices: prices.clone(),
        other_sells: BTreeMap::new(),
        stops: Vec::new(),
    };
    for (key, of) in answer {
        if !of.open || of.order.side != Side::Sell {
            continue;
        }
        let shares = of.order.shares - of.filled;
        match key {
            Some(key) if key.kind.is_stop() => all.stops.push(Stop {
                id: of.key.clone(),
                name: key.name.clone(),
                day: key.day.clone(),
                shares,
            }),
            _ => {
                let others = all.other_sells.entry(of.order.name.clone()).or_default();
                *others = others.saturating_add(shares);
            }
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{Account, pretend::Pretend},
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
            let name = &ticket.key.name;
            let orders = self.inner.orders()?;
            let mut stops = orders.iter().filter(|of| of.open && of.stop.is_some());
            assert!(!stops.any(|of| of.order.name == *name), "two stops of {name} at once");
            self.inner.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            if let Some(at) = self.falls {
                self.inner.price(&key.name, at)?;
            }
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

    #[test]
    fn a_stop_of_somebody_else_stays_and_its_shares_are_not_sold_twice() -> Result<(), Fault> {
        let mut broker = busy()?;
        broker.others.push(Known {
            key: "somebody".into(),
            order: Order {
                name: "AAA".into(),
                side: Side::Sell,
                shares: 4,
            },
            stop: Some(80.0),
            filled: 0,
            average: 0.0,
            open: true,
            confirmed: true,
        });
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
