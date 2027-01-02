//! A broker that is only pretended: it keeps a book in memory and fills each order at the price it was told last. For
//! tests, and for days on which nothing may be sent.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{Account, Broker, Key, Known, Ticket};
use crate::{
    Fault,
    orders::{ByName, Order, Side, is_price},
};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Pretend {
    pub id: String,
    pub cash: f64,
    pub held: ByName<u64>,
    /// The mean price that was paid for a share of what is held, where that is known. A sale doesn't change it.
    pub paid: ByName<f64>,
    /// Read only. `price` changes them, because stops look at them.
    prices: ByName<f64>,
    /// Orders for these names stay open until `fill`.
    pub slow: BTreeSet<String>,
    /// Nobody knows the prices of these names now. Their orders and stops are taken, and wait for `awake`.
    pub asleep: BTreeSet<String>,
    /// Orders for these names are refused.
    pub refused: BTreeSet<String>,
    /// While it is set, nothing answers.
    pub down: bool,
    orders: Vec<Known>,
    /// The keys of all orders that ever came.
    came: BTreeSet<String>,
}

impl Pretend {
    pub fn new(id: &str, cash: f64, held: ByName<u64>) -> Self {
        Self {
            id: id.to_owned(),
            cash,
            held,
            ..Self::default()
        }
    }

    /// A new price. Stops that it reaches are filled at it, as at a real broker, where a stop promises no price.
    pub fn price(&mut self, name: &str, at: f64) -> Result<(), Fault> {
        if !is_price(at) {
            return Err(Fault::Input("nothing can cost this".into()));
        }
        self.prices.insert(name.to_owned(), at);
        for i in 0..self.orders.len() {
            let of = &self.orders[i];
            if of.open && of.order.name == name && of.stop.is_some_and(|stop| at <= stop) {
                self.filled(i, of.order.shares - of.filled, at)?;
            }
        }
        Ok(())
    }

    /// The name has a price of now again. An order that waited for it is filled at it, as at a real broker.
    pub fn awake(&mut self, name: &str, at: f64) -> Result<(), Fault> {
        self.price(name, at)?;
        self.asleep.remove(name);
        let waits = self
            .orders
            .iter()
            .find(|of| of.open && of.stop.is_none() && of.order.name == name);
        match waits.map(|of| of.order.shares - of.filled) {
            Some(shares) => self.fill(name, shares),
            None => Ok(()),
        }
    }

    /// So many shares more of the open order of a slow name that isn't a stop.
    pub fn fill(&mut self, name: &str, shares: u64) -> Result<(), Fault> {
        let waits = |of: &Known| of.open && of.stop.is_none() && of.order.name == name;
        let i = self.orders.iter().position(waits);
        let i = i.ok_or_else(|| Fault::Input("no order of this name is open".into()))?;
        let at = self.last(name)?;
        self.filled(i, shares, at)
    }

    /// The next trading day: what ended is no longer among the orders, and what is open stays.
    pub fn next_day(&mut self) {
        self.orders.retain(|of| of.open);
    }

    fn last(&self, name: &str) -> Result<f64, Fault> {
        let last = self.prices.get(name).copied();
        last.ok_or_else(|| Fault::Input("a name has no price".into()))
    }

    fn filled(&mut self, i: usize, shares: u64, at: f64) -> Result<(), Fault> {
        let of = &mut self.orders[i];
        let wrong = |what: &str| Fault::Input(what.into());
        if shares > of.order.shares - of.filled {
            return Err(wrong("more is filled than ordered"));
        }
        let held = self.held.get(&of.order.name).copied().unwrap_or(0);
        let paid = shares as f64 * at;
        let left = match of.order.side {
            Side::Buy => held
                .checked_add(shares)
                .ok_or_else(|| wrong("is more than can be held"))?,
            // This would sell short.
            Side::Sell => held
                .checked_sub(shares)
                .ok_or_else(|| wrong("sells more than is held"))?,
        };
        self.cash += match of.order.side {
            Side::Buy => -paid,
            Side::Sell => paid,
        };
        let mean = self.paid.get(&of.order.name).copied().filter(|_| held > 0);
        let mean = match of.order.side {
            Side::Buy if held == 0 => Some(at),
            Side::Buy => mean.map(|mean| (mean * held as f64 + paid) / left as f64),
            Side::Sell => mean,
        };
        self.held.insert(of.order.name.clone(), left);
        if let Some(mean) = mean {
            self.paid.insert(of.order.name.clone(), mean);
        }
        if left == 0 {
            self.held.remove(&of.order.name);
            self.paid.remove(&of.order.name);
        }
        if shares > 0 {
            let before = of.average * of.filled as f64;
            of.filled += shares;
            of.average = (before + paid) / of.filled as f64;
        }
        of.open = of.filled < of.order.shares;
        Ok(())
    }

    fn up(&self) -> Result<(), Fault> {
        if self.down {
            return Err(Fault::Input("the broker doesn't answer".into()));
        }
        Ok(())
    }
}

impl Broker for Pretend {
    fn account(&mut self) -> Result<Account, Fault> {
        self.up()?;
        let mut worth = self.cash;
        for (name, shares) in &self.held {
            worth += *shares as f64 * self.last(name)?;
        }
        Ok(Account {
            id: self.id.clone(),
            cash: self.cash,
            worth,
        })
    }

    fn held(&mut self) -> Result<ByName<u64>, Fault> {
        self.up()?;
        Ok(self.held.clone())
    }

    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
        self.up()?;
        let found = names.iter().filter_map(|name| self.prices.get_key_value(name));
        Ok(found.map(|(name, at)| (name.clone(), *at)).collect::<BTreeMap<_, _>>())
    }

    fn orders(&mut self) -> Result<Vec<Known>, Fault> {
        self.up()?;
        Ok(self.orders.clone())
    }

    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
        self.up()?;
        let key = ticket.key.text();
        // A real broker would take it. Here it shows the mistake.
        if self.came.contains(&key) {
            return Err(Fault::Input("an order went twice".into()));
        }
        ticket.check()?;
        let name = ticket.key.name.clone();
        let refused = self.refused.contains(&name);
        self.came.insert(key.clone());
        self.orders.push(Known {
            key: key.clone(),
            order: Order {
                name: name.clone(),
                side: ticket.key.kind.side(),
                shares: ticket.shares,
            },
            stop: ticket.stop,
            filled: 0,
            average: 0.0,
            open: !refused,
            confirmed: true,
            ending: false,
        });
        let at = match ticket.stop {
            _ if refused || self.asleep.contains(&name) => return Ok(()),
            // A stop that the price has reached already doesn't wait for the next price.
            Some(stop) => match self.prices.get(&name) {
                Some(at) if *at <= stop => Ok(*at),
                _ => return Ok(()),
            },
            None if self.slow.contains(&name) => return Ok(()),
            None => self.last(&name),
        };
        let done = at.and_then(|at| self.filled(self.orders.len() - 1, ticket.shares, at));
        if done.is_err() {
            // After a mistake it is as if the order had never come.
            self.orders.pop();
            self.came.remove(&key);
        }
        done
    }

    fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
        self.up()?;
        let key = key.text();
        let known = self.orders.iter_mut().find(|known| known.key == key);
        known.ok_or_else(|| Fault::Input("the order is unknown".into()))?.open = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::Kind;

    fn ticket(name: &str, kind: Kind, shares: u64, stop: Option<f64>) -> Ticket {
        Ticket {
            key: Key {
                day: "2026-03-06".into(),
                name: name.into(),
                kind,
            },
            shares,
            stop,
            sized: 100.0,
        }
    }

    #[test]
    fn a_share_has_the_price_of_one_that_was_sold_before_it() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("OLD".to_owned(), 10)].into());
        broker.paid.insert("OLD".into(), 8.0);
        broker.price("OLD", 12.0)?;
        broker.place(&ticket("OLD", Kind::Buy, 30, None))?;
        assert_eq!(broker.paid["OLD"], 11.0);
        // A stop sells all of it, and then some are bought again.
        broker.place(&ticket("OLD", Kind::Stop(1), 40, Some(9.0)))?;
        broker.price("OLD", 9.0)?;
        assert!(broker.held.is_empty() && broker.paid.is_empty());
        let again = Ticket {
            key: Key {
                day: "2026-03-09".into(),
                ..ticket("OLD", Kind::Buy, 5, None).key
            },
            ..ticket("OLD", Kind::Buy, 5, None)
        };
        broker.place(&again)?;
        assert_eq!(broker.paid["OLD"], 9.0);
        Ok(())
    }

    #[test]
    fn the_book_doesnt_follow_the_fills() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("OLD".to_owned(), 10)].into());
        broker.slow.insert("NEW".into());
        broker.refused.insert("BAD".into());
        for (name, at) in [("OLD", 50.0), ("NEW", 20.0), ("BAD", 5.0)] {
            broker.price(name, at)?;
        }
        broker.place(&ticket("OLD", Kind::Stop(1), 10, Some(45.0)))?;
        broker.place(&ticket("NEW", Kind::Buy, 30, None))?;
        broker.place(&ticket("BAD", Kind::Buy, 1, None))?;
        broker.fill("NEW", 10)?;
        broker.price("NEW", 23.0)?;
        broker.fill("NEW", 5)?;
        broker.price("OLD", 44.0)?;
        assert_eq!(broker.held()?, [("NEW".to_owned(), 15)].into());
        assert_eq!(
            broker.account()?,
            Account {
                id: "PAPER".into(),
                cash: 1000.0 + 440.0 - 200.0 - 115.0,
                worth: 1000.0 + 440.0 - 200.0 - 115.0 + 15.0 * 23.0,
            }
        );
        let state = |known: &Known| (known.filled, known.average, known.open);
        let states: Vec<_> = broker.orders()?.iter().map(state).collect();
        assert_eq!(states, [(10, 44.0, false), (15, 21.0, true), (0, 0.0, false)]);
        broker.next_day();
        let states: Vec<_> = broker.orders()?.iter().map(state).collect();
        assert_eq!(states, [(15, 21.0, true)], "what ended yesterday is still there");
        Ok(())
    }

    #[test]
    fn an_order_goes_at_a_price_of_yesterday() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("OLD".to_owned(), 10)].into());
        broker.price("OLD", 40.0)?;
        broker.price("NEW", 5.0)?;
        broker.asleep.extend(["OLD".into(), "NEW".into()]);
        broker.place(&ticket("OLD", Kind::Stop(1), 10, Some(45.0)))?;
        broker.place(&ticket("NEW", Kind::Buy, 10, None))?;
        assert!(broker.orders()?.iter().all(|of| of.open));
        // The stop sells at it, and there is no order beside it that waits.
        broker.awake("OLD", 44.0)?;
        broker.awake("NEW", 6.0)?;
        assert_eq!((broker.cash, broker.held.len()), (1000.0 + 440.0 - 60.0, 1));
        assert!(broker.asleep.is_empty() && broker.orders()?.iter().all(|of| !of.open));
        Ok(())
    }

    #[test]
    fn a_mistake_in_a_test_goes_unseen() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 0.0, [("OLD".to_owned(), 10)].into());
        broker.price("OLD", 50.0)?;
        let sell = ticket("OLD", Kind::Sell, 4, None);
        broker.place(&sell)?;
        assert!(broker.place(&sell).is_err(), "the same order went twice");
        broker.next_day();
        assert!(broker.place(&sell).is_err(), "the same order went twice, a day later");
        assert!(
            broker.place(&ticket("OLD", Kind::Stop(1), 6, None)).is_err(),
            "a stop without a price"
        );
        broker.place(&ticket("OLD", Kind::Stop(2), 7, Some(45.0)))?;
        assert!(broker.price("OLD", 44.0).is_err(), "sold short");
        for at in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(broker.price("OLD", at).is_err(), "a price of {at}");
        }
        Ok(())
    }

    #[test]
    fn an_order_that_failed_is_still_there() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 0.0, [("OLD".to_owned(), 10)].into());
        let sell = ticket("OLD", Kind::Sell, 10, None);
        assert!(broker.place(&sell).is_err(), "there is no price yet");
        broker.price("OLD", 50.0)?;
        assert!(broker.place(&ticket("NEW", Kind::Buy, 1, None)).is_err(), "no price");
        broker.price("NEW", 5.0)?;
        assert!(
            broker.place(&ticket("NEW", Kind::Sell, 1, None)).is_err(),
            "nothing held"
        );
        assert!(
            broker.place(&ticket("OLD", Kind::Buy, u64::MAX, None)).is_err(),
            "too many"
        );
        assert_eq!(broker.held()?, [("OLD".to_owned(), 10)].into());
        assert_eq!(broker.orders()?, []);
        broker.place(&sell)
    }

    #[test]
    fn a_stop_that_the_price_has_passed_waits_for_the_next_price() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 0.0, [("OLD".to_owned(), 10)].into());
        broker.price("OLD", 44.0)?;
        broker.place(&ticket("OLD", Kind::Stop(1), 10, Some(45.0)))?;
        assert_eq!(broker.held()?, [].into());
        assert_eq!(broker.account()?.cash, 440.0);
        Ok(())
    }

    #[test]
    fn an_order_that_is_not_whole_is_not_taken_and_not_repeated_in_the_error() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, ByName::new());
        broker.price("AAA", 10.0)?;
        let whole = ticket("AAA", Kind::Buy, 5, None);
        whole.check()?;
        for bad in [
            ticket("", Kind::Buy, 5, None),
            ticket("AAA", Kind::Buy, 0, None),
            ticket("AAA", Kind::Buy, 5, Some(9.0)),
            ticket("AAA", Kind::Stop(1), 5, None),
            ticket("AAA", Kind::Stop(1), 5, Some(f64::NAN)),
            ticket("AAA", Kind::Stop(1), 5, Some(0.0)),
        ] {
            let fault = broker.place(&bad).unwrap_err().to_string();
            assert!(!fault.contains("AAA"), "{fault}");
        }
        assert!(broker.orders()?.is_empty());
        Ok(())
    }
}
