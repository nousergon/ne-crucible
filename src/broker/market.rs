//! A trading day that is over, played once more: a clock that jumps from minute to minute, and a broker that is only
//! pretended and has the price of that minute. So a whole day at the broker takes a second, and nothing is sent.

use std::{cell::Cell, collections::BTreeSet};

use super::{Account, Broker, Key, Known, Ticket, pretend::Pretend, run::World};
use crate::{
    Fault,
    orders::{ByName, is_price},
    timing::Time,
};

const MINUTE: Time = 60;

/// What is known of a name's prices on a day that is over.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Path {
    pub first: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
}

impl Path {
    /// It goes straight from each of these to the next, a third of the day each: from the first price to the low, so that
    /// a stop goes before the price can rise, to the high, and to the close. Nobody knows the real way, but this one touches every
    /// price that somebody waits for.
    fn turns(&self) -> [f64; 4] {
        [self.first, self.low, self.high, self.close]
    }

    /// The price after so many thirds of the day.
    fn at(&self, thirds: f64) -> f64 {
        let turns = self.turns();
        let i = (thirds as usize).min(2);
        turns[i] + (turns[i + 1] - turns[i]) * (thirds - i as f64)
    }
}

/// The time of day in New York, which the broker and whoever trades at it share.
#[derive(Debug)]
pub struct Clock {
    now: Cell<Time>,
    open: Time,
    close: Time,
}

impl Clock {
    pub fn new(open: Time, close: Time) -> Self {
        let now = Cell::new(open);
        Self { now, open, close }
    }
}

impl World for &Clock {
    fn time(&mut self) -> Option<Time> {
        Some(self.now.get()).filter(|now| *now < self.close)
    }

    fn minute(&mut self) {
        self.now.set(self.now.get() + MINUTE);
    }

    /// The pretended broker does everything at once.
    fn pause(&mut self) {}

    /// Nothing is sent, so there is nothing to stop.
    fn halted(&mut self) -> Result<bool, Fault> {
        Ok(false)
    }
}

/// The pretended broker at the prices of the clock's time.
#[derive(Debug)]
pub struct Market<'a> {
    inner: Pretend,
    paths: ByName<Path>,
    clock: &'a Clock,
    /// The broker has the prices after so many thirds of the day.
    told: f64,
}

impl<'a> Market<'a> {
    /// An account at the open. What has no path has no price, and nobody can hold or trade it.
    pub fn new(id: &str, cash: f64, held: ByName<u64>, paths: ByName<Path>, clock: &'a Clock) -> Result<Self, Fault> {
        let whole = |of: &Path| {
            let inside = |price: f64| is_price(price) && (of.low..=of.high).contains(&price);
            [of.first, of.high, of.low, of.close].into_iter().all(inside)
        };
        if !paths.values().all(whole) || clock.open >= clock.close {
            return Err(Fault::Input("a day that can't have been".into()));
        }
        let mut inner = Pretend::new(id, cash, held);
        for (name, path) in &paths {
            inner.price(name, path.first)?;
        }
        Ok(Self {
            inner,
            paths,
            clock,
            told: 0.0,
        })
    }

    /// An account that holds something also knows what it paid for it.
    pub fn with_paid(mut self, paid: ByName<f64>) -> Self {
        self.inner.paid = paid;
        self
    }

    /// The mean price that was paid for a share of each name held.
    pub fn paid(&self) -> &ByName<f64> {
        &self.inner.paid
    }

    /// Lets the rest of the day go by, minute by minute, for the stops that are open.
    pub fn rest(&mut self) -> Result<(), Fault> {
        let mut clock = self.clock;
        while clock.time().is_some() {
            clock.minute();
            self.now()?;
        }
        Ok(())
    }

    /// The broker, once it knows the prices of now. Between two turns a price only rises or only falls, so with each turn
    /// since the last time no stop is missed that the price has passed.
    fn now(&mut self) -> Result<&mut Pretend, Fault> {
        let (open, close) = (self.clock.open, self.clock.close);
        let now = self.clock.now.get().min(close);
        let thirds = f64::from(now - open) * 3.0 / f64::from(close - open);
        if thirds > self.told {
            for (name, path) in &self.paths {
                for (turn, at) in path.turns().into_iter().enumerate() {
                    if self.told < turn as f64 && turn as f64 <= thirds {
                        self.inner.price(name, at)?;
                    }
                }
                self.inner.price(name, path.at(thirds))?;
            }
            self.told = thirds;
        }
        Ok(&mut self.inner)
    }
}

impl Broker for Market<'_> {
    fn account(&mut self) -> Result<Account, Fault> {
        self.now()?.account()
    }

    fn held(&mut self) -> Result<ByName<u64>, Fault> {
        self.now()?.held()
    }

    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
        self.now()?.prices(names)
    }

    fn orders(&mut self) -> Result<Vec<Known>, Fault> {
        self.now()?.orders()
    }

    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
        self.now()?.place(ticket)
    }

    fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
        self.now()?.cancel(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::Kind;

    const NAME: &str = "AAA";

    fn path(first: f64, close: f64) -> Path {
        Path {
            first,
            high: 12.0,
            low: 9.0,
            close,
        }
    }

    fn market(paths: Path, clock: &Clock) -> Result<Market<'_>, Fault> {
        Market::new(
            "PAPER",
            0.0,
            [(NAME.to_owned(), 1)].into(),
            [(NAME.to_owned(), paths)].into(),
            clock,
        )
    }

    #[test]
    fn a_price_that_an_order_waits_for_never_comes_or_comes_at_another_time() -> Result<(), Fault> {
        for close in [11.0, 9.5] {
            let clock = Clock::new(0, 180 * MINUTE);
            let mut market = market(path(10.0, close), &clock)?;
            let mut seen = Vec::new();
            for minute in 0..=180 {
                let price = market.prices(&[NAME.to_owned()].into())?[NAME];
                if minute % 60 == 0 {
                    seen.push(price);
                }
                assert_eq!((&clock).time().is_some(), minute < 180);
                (&clock).minute();
            }
            assert_eq!(seen, [10.0, 9.0, 12.0, close]);
        }
        Ok(())
    }

    #[test]
    fn a_stop_that_the_price_passed_between_two_looks_stays_open() -> Result<(), Fault> {
        let stop = Ticket {
            key: Key {
                day: "2026-03-04".into(),
                name: NAME.into(),
                kind: Kind::Stop(1),
            },
            shares: 1,
            stop: Some(9.0),
            sized: 10.0,
        };
        // The low is between two minutes, or everything is.
        for minutes in [100, 1] {
            let clock = Clock::new(0, minutes * MINUTE);
            let mut market = market(path(10.0, 11.0), &clock)?;
            market.place(&stop)?;
            assert_eq!(market.held()?.len(), 1);
            while (&clock).time().is_some() {
                (&clock).minute();
                market.prices(&BTreeSet::new())?;
            }
            assert_eq!((market.held()?.len(), market.account()?.cash), (0, 9.0));
        }
        Ok(())
    }

    #[test]
    fn a_day_whose_prices_do_not_fit_is_traded() {
        let clock = Clock::new(0, MINUTE);
        let of = |path| market(path, &clock).is_ok();
        assert!(of(path(10.0, 11.0)));
        assert!(!of(path(8.0, 11.0)) && !of(path(10.0, 13.0)) && !of(path(f64::NAN, 11.0)));
        assert!(!of(Path {
            low: 0.0,
            ..path(10.0, 11.0)
        }));
        // Nobody knows what it is worth.
        let other = [("BBB".to_owned(), 1)].into();
        assert!(Market::new("PAPER", 0.0, other, ByName::new(), &clock).is_ok_and(|mut of| of.account().is_err()));
    }
}
