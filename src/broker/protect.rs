//! Takes the stops off a holding before it is sold, and keeps one on what is held.
//!
//! Both ask what there is, do what is missing, and ask again until nothing is. So what happens meanwhile, such as a stop
//! that is filled while it is being cancelled, is seen in the next answer and needs no case of its own.

use std::collections::{BTreeMap, BTreeSet};

use super::{Broker, Key, Kind, Known, Ticket};
use crate::{
    Fault,
    orders::{ByName, Side},
    stops::{Holdings, Stop, stops},
};

/// Ends each open stop of ours on `name` and returns what is held then. Has it a stop still, it is a fault, and nothing
/// may be sold: both could sell the same shares.
pub fn free(broker: &mut dyn Broker, name: &str, pause: &mut dyn FnMut(), tries: usize) -> Result<u64, Fault> {
    for _ in 0..=tries {
        let open: Vec<Key> = broker.orders()?.iter().filter_map(open_stop).collect();
        let open: Vec<&Key> = open.iter().filter(|key| key.name == name).collect();
        if open.is_empty() {
            return Ok(broker.held()?.get(name).copied().unwrap_or(0));
        }
        for key in open {
            broker.cancel(key)?;
        }
        pause();
    }
    Err(Fault::Rule(format!("the stop of {name} is still open")))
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
        let orders = broker.orders()?;
        // After the orders: a sell filled between the two answers then counts twice, so a stop is never for too many.
        let held = broker.held()?;
        let changes = stops(&holdings(day, below, held, prices, &orders))?;
        // A stop placed a moment ago that isn't open has ended by itself, so the broker doesn't want it.
        let (refused, place): (Vec<_>, Vec<_>) = changes
            .place
            .into_iter()
            .partition(|of| placed.contains(&of.name) && !waits(&orders, &of.name));
        if changes.cancel.is_empty() && place.is_empty() {
            let refused = refused.into_iter().map(|of| of.name);
            return Ok(changes.without.into_iter().chain(refused).collect());
        }
        for text in &changes.cancel {
            let key = Key::read(text).ok_or_else(|| Fault::Input(format!("{text} is no key of ours")))?;
            broker.cancel(&key)?;
            placed.remove(&key.name);
        }
        // Where a stop is still open, the next one waits until it has ended.
        for of in place.into_iter().filter(|of| !waits(&orders, &of.name)) {
            let key = Key {
                day: day.to_owned(),
                kind: Kind::Stop(last(&orders, day, &of.name) + 1),
                name: of.name.clone(),
            };
            broker.place(&Ticket {
                key,
                shares: of.shares,
                stop: Some(of.price),
            })?;
            placed.insert(of.name);
        }
        pause();
    }
    Err(Fault::Rule("the stops don't become what they should be".into()))
}

fn waits(orders: &[Known], name: &str) -> bool {
    orders.iter().filter_map(open_stop).any(|key| key.name == name)
}

fn open_stop(of: &Known) -> Option<Key> {
    Key::read(&of.key).filter(|key| of.open && matches!(key.kind, Kind::Stop(_)))
}

/// The highest number of a stop on this day. The broker's answer also has those that ended, so no key goes twice.
fn last(orders: &[Known], day: &str, name: &str) -> u32 {
    let keys = orders.iter().filter_map(|of| Key::read(&of.key));
    let numbers = keys.filter_map(|key| match key.kind {
        Kind::Stop(number) if key.day == day && key.name == name => Some(number),
        _ => None,
    });
    numbers.max().unwrap_or(0)
}

fn holdings(day: &str, below: f64, held: ByName<u64>, prices: &ByName<f64>, orders: &[Known]) -> Holdings {
    let mut of = Holdings {
        day: day.to_owned(),
        below,
        held,
        prices: prices.clone(),
        other_sells: BTreeMap::new(),
        stops: Vec::new(),
    };
    for known in orders.iter().filter(|of| of.open && of.order.side == Side::Sell) {
        let shares = known.order.shares.saturating_sub(known.filled);
        match open_stop(known) {
            Some(key) => of.stops.push(Stop {
                id: known.key.clone(),
                name: key.name,
                day: key.day,
                shares,
            }),
            None => *of.other_sells.entry(known.order.name.clone()).or_default() += shares,
        }
    }
    of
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
        /// So many shares of the open sell are filled after the first answer of `orders`.
        sold: u64,
        others: Vec<Known>,
    }

    impl Broker for Busy {
        fn account(&mut self) -> Result<Account, Fault> {
            self.inner.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            let sold = std::mem::take(&mut self.sold);
            if sold > 0 {
                self.inner.fill("AAA", sold)?;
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
            let name = &ticket.key.name;
            assert!(!waits(&self.inner.orders()?, name), "two stops of {name} at once");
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
            sold: 0,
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
            stop: matches!(kind, Kind::Stop(_)).then_some(80.0),
        })
    }

    fn protected(broker: &mut Busy) -> Result<Vec<String>, Fault> {
        protect(broker, DAY, 0.2, &[("AAA".to_owned(), 100.0)].into(), &mut || {}, 5)
    }

    /// The open stops, each with its shares.
    fn open(broker: &mut Busy) -> Result<Vec<(String, u64)>, Fault> {
        let orders = broker.inner.orders()?;
        let stops = orders.iter().filter(|of| open_stop(of).is_some());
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
        place(&mut broker, DAY, Kind::Sell, 4)?;
        broker.sold = 4;
        assert!(protected(&mut broker)?.is_empty());
        assert_eq!(open(&mut broker)?, stop(DAY, 2, 6));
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
