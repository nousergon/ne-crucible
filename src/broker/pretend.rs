//! A broker that is only pretended: it keeps a book in memory and fills each order at the price it was told last. For
//! tests, and for days on which nothing may be sent.

use std::collections::{BTreeMap, BTreeSet};

use super::{Account, Broker, Key, Kind, Known, Ticket};
use crate::{
    Fault,
    orders::{ByName, Order, Side},
};

#[derive(Clone, Debug, Default)]
pub struct Pretend {
    pub id: String,
    pub cash: f64,
    pub held: ByName<u64>,
    /// Read only. `price` changes them, because stops look at them.
    prices: ByName<f64>,
    /// Orders for these names stay open until `fill`.
    pub slow: BTreeSet<String>,
    /// Orders for these names are refused.
    pub refused: BTreeSet<String>,
    /// Stops for these names stay open when asked to end.
    pub slow_cancel: BTreeSet<String>,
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
        usable(name, at)?;
        self.prices.insert(name.to_owned(), at);
        for i in 0..self.orders.len() {
            let of = &self.orders[i];
            if of.open && of.order.name == name && of.stop.is_some_and(|stop| at <= stop) {
                self.filled(i, of.order.shares - of.filled, at)?;
            }
        }
        Ok(())
    }

    /// So many shares more of the open order of a slow name that isn't a stop.
    pub fn fill(&mut self, name: &str, shares: u64) -> Result<(), Fault> {
        let waits = |of: &Known| of.open && of.stop.is_none() && of.order.name == name;
        let i = self.orders.iter().position(waits);
        let i = i.ok_or_else(|| Fault::Input(format!("no order of {name} is open")))?;
        let at = self.last(name)?;
        self.filled(i, shares, at)
    }

    /// The next trading day: what ended is no longer among the orders, and what is open stays.
    pub fn next_day(&mut self) {
        self.orders.retain(|of| of.open);
    }

    fn last(&self, name: &str) -> Result<f64, Fault> {
        let last = self.prices.get(name).copied();
        last.ok_or_else(|| Fault::Input(format!("{name} has no price")))
    }

    fn filled(&mut self, i: usize, shares: u64, at: f64) -> Result<(), Fault> {
        let of = &mut self.orders[i];
        let wrong = |what: &str| Fault::Input(format!("{}: {what}", of.key));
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
        self.held.insert(of.order.name.clone(), left);
        if left == 0 {
            self.held.remove(&of.order.name);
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

fn usable(name: &str, at: f64) -> Result<(), Fault> {
    if at.is_finite() && at > 0.0 {
        return Ok(());
    }
    Err(Fault::Input(format!("{name} can't cost {at}")))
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

    fn stop_numbers(&mut self, day: &str) -> Result<ByName<u32>, Fault> {
        self.up()?;
        let mut numbers = ByName::<u32>::new();
        for key in self.came.iter().filter_map(|text| Key::read(text)) {
            if let Kind::Stop(number) = key.kind
                && key.day == day
            {
                let last = numbers.entry(key.name).or_default();
                *last = (*last).max(number);
            }
        }
        Ok(numbers)
    }

    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
        self.up()?;
        let key = ticket.key.text();
        // A key that has already been accepted is refused, as the broker must.
        if self.came.contains(&key) {
            return Err(Fault::Input(format!("{key} went twice")));
        }
        if matches!(ticket.key.kind, Kind::Stop(_)) != ticket.stop.is_some() || ticket.shares == 0 {
            return Err(Fault::Input(format!("{key} is no order")));
        }
        let name = ticket.key.name.clone();
        if let Some(stop) = ticket.stop {
            usable(&name, stop)?;
        }
        let refused = self.refused.contains(&name);
        self.came.insert(key.clone());
        self.orders.push(Known {
            key: key.clone(),
            order: Order {
                name: name.clone(),
                side: ticket.side(),
                shares: ticket.shares,
            },
            stop: ticket.stop,
            filled: 0,
            average: 0.0,
            open: !refused,
        });
        let at = match ticket.stop {
            _ if refused => return Ok(()),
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
        let waits = matches!(key.kind, Kind::Stop(_)) && self.slow_cancel.contains(&key.name);
        let key = key.text();
        let known = self.orders.iter_mut().find(|known| known.key == key);
        let known = known.ok_or_else(|| Fault::Input(format!("{key} is unknown")))?;
        if !waits {
            known.open = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(name: &str, kind: Kind, shares: u64, stop: Option<f64>) -> Ticket {
        Ticket {
            key: Key {
                day: "2026-03-06".into(),
                name: name.into(),
                kind,
            },
            shares,
            stop,
        }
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
}
