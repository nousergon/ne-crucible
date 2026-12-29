//! A whole trading day at a broker: what goes, when, and what is there at the end. A start in the middle of the day goes
//! on where the last run stopped, by what the broker knows and by what is written down.

use std::collections::BTreeSet;

use tracing::{info, warn};

use super::{
    Broker, Key, Kind, Known, Ticket,
    follow::Follow,
    journal::{Journal, Written},
    protect::{free, protect},
    settled,
    summary::{self, Row},
};
use crate::{
    Fault,
    orders::{ByName, Order, Side},
    timing::{Reason, Time, Timing},
    trading_day::{TradingDay, Waiting},
};

/// What the day needs beside a broker.
pub trait World {
    /// Waits for the next minute of trading. `None` once the market has closed.
    fn minute(&mut self) -> Option<Time>;
    /// A few seconds, in which the broker can do what it was asked for.
    fn pause(&mut self);
    /// Whether somebody stopped all buying and selling. If that can't be known, it is a fault.
    fn halted(&mut self) -> Result<bool, Fault>;
}

#[derive(Clone, Debug)]
pub struct Settings {
    /// Such as 2026-03-06.
    pub day: String,
    /// The only account that this may trade in.
    pub account: String,
    pub timing: Timing,
    pub max_order: f64,
    pub max_session: f64,
    /// How far under the price a stop is, as a share of it.
    pub stop_below: f64,
    /// How many pauses the broker has for what it was asked for.
    pub tries: usize,
    /// Written down with each order.
    pub run: String,
}

/// What there is at the end of a run.
#[derive(Clone, Debug, PartialEq)]
pub struct End {
    pub rows: Vec<Row>,
    /// Keys of orders that are written down and that the broker doesn't know. They may have gone or not, and never go
    /// again. A person must look.
    pub unknown: Vec<String>,
    /// Names held without a stop.
    pub without_stop: Vec<String>,
    /// Planned, and not one share went.
    pub unsent: Vec<String>,
    pub halted: bool,
}

struct Desk<'a> {
    broker: &'a mut dyn Broker,
    world: &'a mut dyn World,
    journal: &'a Journal,
    set: &'a Settings,
}

/// Trades one day. `orders` in the order of the plan, and the first `at_once` of them don't wait for a good moment. The
/// market must be open. A name that has an order of today already gets no second one, also if the plan has changed.
pub fn run(
    broker: &mut dyn Broker,
    world: &mut dyn World,
    journal: &Journal,
    set: &Settings,
    orders: Vec<Waiting>,
    at_once: usize,
) -> Result<End, Fault> {
    if broker.account()?.id != set.account {
        return Err(Fault::Rule("the broker has another account than the settings".into()));
    }
    let mut desk = Desk {
        broker,
        world,
        journal,
        set,
    };
    let end = desk.trade(orders, at_once);
    if let Err(fault) = &end {
        warn!(step = "the day broke off", fault = %fault);
        // A stop may have made way for a sell that never went.
        if let Err(fault) = desk.protect() {
            warn!(step = "stops are unsure", fault = %fault);
        }
    }
    end
}

impl Desk<'_> {
    fn trade(&mut self, orders: Vec<Waiting>, at_once: usize) -> Result<End, Fault> {
        let written = self.journal.read()?;
        let gone = written.iter().map(order).collect::<Result<Vec<_>, _>>()?;
        let (cash, known) = self.start(&written)?;
        let planned: ByName<f64> = orders.iter().map(|of| (of.order.name.clone(), of.sized)).collect();
        let mut first = orders;
        let mut later = first.split_off(at_once.min(first.len()));
        let new = |of: &Waiting| gone.iter().all(|gone| gone.name != of.order.name);
        first.retain(new);
        later.retain(new);
        let mut waits: BTreeSet<String> = later.iter().map(|of| of.order.name.clone()).collect();

        let set = self.set;
        let mut day = TradingDay::new(set.timing.clone(), cash, set.max_order, set.max_session, later)?;
        for (order, of) in gone.into_iter().zip(&written) {
            // Also one that the broker doesn't know: it may have gone, so its money isn't free.
            day.sent(order, of.sized)?;
        }
        let mut follow = Follow::new(&set.day);
        follow.tell(&known, &mut day)?;

        let mut goes = true;
        for of in first {
            day.sent(of.order.clone(), of.sized)?;
            goes = goes && self.send(&of.order, of.sized, None, &mut day)?;
        }
        self.protect()?;
        while goes && (!waits.is_empty() || self.open()?) {
            let Some(at) = self.world.minute() else { break };
            let mut names = waits.clone();
            names.extend(self.broker.held()?.into_keys());
            let prices = self.broker.prices(&names)?;
            let mut new = follow.tell(&self.broker.orders()?, &mut day)?;
            for side in [Side::Sell, Side::Buy] {
                let now = match side {
                    Side::Sell => day.sells(at, prices.clone()),
                    // The money of a sell that was filled just now is there already.
                    Side::Buy => day.buys()?,
                };
                for go in now {
                    waits.remove(&go.order.name);
                    let sized = planned.get(&go.order.name).copied().unwrap_or(0.0);
                    goes = goes && self.send(&go.order, sized, Some(go.reason), &mut day)?;
                }
                new |= follow.tell(&self.broker.orders()?, &mut day)?;
            }
            if new {
                self.protect()?;
            }
        }
        self.end(planned, !goes)
    }

    /// The cash before today's first order, and the orders of the same moment.
    fn start(&mut self, written: &[Written]) -> Result<(f64, Vec<Known>), Fault> {
        let mut pause = || self.world.pause();
        let (known, account) = settled(self.broker, |broker| broker.account(), &mut pause, self.set.tries)?;
        let mut cash = account.cash;
        for of in known.iter().filter(|of| self.traded(of)) {
            if written.iter().all(|written| written.key != of.key) {
                return Err(Fault::Rule(format!("{} went and isn't written down", of.key)));
            }
            if of.filled > 0 && !(of.average.is_finite() && of.average > 0.0) {
                return Err(Fault::Input(format!("nobody knows what {} cost", of.key)));
            }
            let paid = of.filled as f64 * of.average;
            cash += match of.order.side {
                Side::Buy => paid,
                Side::Sell => -paid,
            };
        }
        Ok((cash, known))
    }

    /// Whether it is a buy or a sell of ours of this day. Stops aren't.
    fn traded(&self, of: &Known) -> bool {
        Key::read(&of.key).is_some_and(|key| key.day == self.set.day && !matches!(key.kind, Kind::Stop(_)))
    }

    fn open(&mut self) -> Result<bool, Fault> {
        let known = self.broker.orders()?;
        Ok(known.iter().any(|of| of.open && self.traded(of)))
    }

    /// Writes the order down and sends it. `false` if somebody stopped all orders.
    fn send(&mut self, of: &Order, sized: f64, why: Option<Reason>, day: &mut TradingDay) -> Result<bool, Fault> {
        if self.world.halted()? {
            warn!(step = "halted", name = of.name);
            return Ok(false);
        }
        let mut shares = of.shares;
        if of.side == Side::Sell && shares > 0 {
            // At the broker a stop holds the shares that it would sell. One may have sold them a moment ago.
            shares = shares.min(free(self.broker, &of.name, &mut || self.world.pause(), self.set.tries)?);
        }
        if shares == 0 {
            warn!(step = "nothing to send", name = of.name, planned = of.shares);
            day.ended(&of.name)?;
            return Ok(true);
        }
        let ticket = Ticket {
            key: Key::of(&self.set.day, of),
            shares,
            stop: None,
        };
        self.journal.write(&ticket, sized, &self.set.run)?;
        self.broker.place(&ticket)?;
        info!(step = "sent", key = ticket.key.text(), shares, sized, why = ?why);
        Ok(true)
    }

    /// Stops go also while all other orders are stopped, because they only protect. Answers with the names that have none.
    fn protect(&mut self) -> Result<Vec<String>, Fault> {
        let held = self.broker.held()?.into_keys().collect();
        let prices = self.broker.prices(&held)?;
        let (day, below, tries) = (&self.set.day, self.set.stop_below, self.set.tries);
        let without = protect(self.broker, day, below, &prices, &mut || self.world.pause(), tries)?;
        if !without.is_empty() {
            warn!(step = "without a stop", names = ?without);
        }
        Ok(without)
    }

    fn end(&mut self, mut sized: ByName<f64>, halted: bool) -> Result<End, Fault> {
        let without_stop = self.protect()?;
        let known = self.broker.orders()?;
        let written = self.journal.read()?;
        let mut unsent: BTreeSet<String> = sized.keys().cloned().collect();
        for of in &written {
            let name = order(of)?.name;
            unsent.remove(&name);
            sized.insert(name, of.sized);
        }
        Ok(End {
            rows: summary::rows(&self.set.day, &known, &sized)?,
            unknown: self.journal.unknown(&known)?.into_iter().map(|of| of.key).collect(),
            without_stop,
            unsent: unsent.into_iter().collect(),
            halted,
        })
    }
}

fn order(of: &Written) -> Result<Order, Fault> {
    let key = Key::read(&of.key).ok_or_else(|| Fault::Input(format!("{} is no key of ours", of.key)))?;
    Ok(Order {
        name: key.name,
        side: of.side,
        shares: of.shares,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{Account, pretend::Pretend},
        timing::Moments,
    };

    const DAY: &str = "2026-03-06";
    const LATE: Time = 15 * 3600;

    /// A day of so many minutes, late enough for every order to go.
    struct Minutes {
        left: u32,
        halted: bool,
    }

    impl World for Minutes {
        fn minute(&mut self) -> Option<Time> {
            self.left = self.left.checked_sub(1)?;
            Some(LATE)
        }
        fn pause(&mut self) {}
        fn halted(&mut self) -> Result<bool, Fault> {
            Ok(self.halted)
        }
    }

    fn world() -> Minutes {
        Minutes { left: 3, halted: false }
    }

    fn settings() -> Result<Settings, Fault> {
        let moments = Moments {
            near_price_from: 14 * 3600,
            all_from: LATE,
            from_high: 0.1,
            above_support: 0.1,
            from_low: 0.1,
            near_price: 0.1,
        };
        Ok(Settings {
            day: DAY.into(),
            account: "PAPER".into(),
            timing: Timing::new(moments, 9 * 3600, 16 * 3600)?,
            max_order: 1e6,
            max_session: 1e6,
            stop_below: 0.2,
            tries: 3,
            run: "run".into(),
        })
    }

    fn journal() -> Result<Journal, Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-run-{}", uuid::Uuid::new_v4()));
        Journal::open(&folder, DAY)
    }

    fn waiting(name: &str, side: Side, shares: u64) -> Waiting {
        let name = name.to_owned();
        Waiting {
            order: Order { name, side, shares },
            sized: 100.0,
            support: None,
        }
    }

    /// 10 shares of AAA are held, BBB isn't, and each costs 100.
    fn broker(cash: f64) -> Result<Pretend, Fault> {
        let mut broker = Pretend::new("PAPER", cash, [("AAA".to_owned(), 10)].into());
        broker.price("AAA", 100.0)?;
        broker.price("BBB", 100.0)?;
        Ok(broker)
    }

    fn swap() -> Vec<Waiting> {
        vec![waiting("AAA", Side::Sell, 10), waiting("BBB", Side::Buy, 10)]
    }

    fn stops(broker: &mut Pretend) -> Result<Vec<(String, u64)>, Fault> {
        let open = broker.orders()?.into_iter().filter(|of| of.open && of.stop.is_some());
        Ok(open.map(|of| (of.order.name, of.order.shares)).collect())
    }

    #[test]
    fn a_buy_goes_before_its_sell_has_paid_or_a_holding_stays_without_a_stop() -> Result<(), Fault> {
        for at_once in [0, 1] {
            let mut broker = broker(0.0)?;
            let end = run(&mut broker, &mut world(), &journal()?, &settings()?, swap(), at_once)?;
            assert_eq!(broker.held, [("BBB".to_owned(), 10)].into());
            assert_eq!(stops(&mut broker)?, [("BBB".to_owned(), 10)]);
            assert_eq!(
                end.rows
                    .iter()
                    .filter(|row| row.stop.is_none() && row.filled == 10)
                    .count(),
                2
            );
            assert!(end.unknown.is_empty() && end.without_stop.is_empty() && end.unsent.is_empty() && !end.halted);
        }
        Ok(())
    }

    #[test]
    fn a_second_start_sends_an_order_again_or_spends_its_money_twice() -> Result<(), Fault> {
        let (set, journal) = (settings()?, journal()?);
        let mut broker = broker(1000.0)?;
        broker.slow.insert("BBB".into());
        let plan = vec![waiting("BBB", Side::Buy, 8)];
        run(&mut broker, &mut world(), &journal, &set, plan, 0)?;
        broker.fill("BBB", 3)?;
        // A new plan, made from what is held by now.
        broker.price("CCC", 100.0)?;
        let plan = vec![waiting("BBB", Side::Buy, 5), waiting("CCC", Side::Buy, 9)];
        let end = run(&mut broker, &mut world(), &journal, &set, plan, 0)?;
        assert_eq!(broker.held.get("CCC"), Some(&2), "1000 less the 8 of BBB");
        assert_eq!(
            end.rows
                .iter()
                .filter(|row| row.name == "BBB" && row.stop.is_none())
                .count(),
            1
        );
        Ok(())
    }

    #[test]
    fn an_order_that_nobody_knows_went_goes_again() -> Result<(), Fault> {
        let (set, journal) = (settings()?, journal()?);
        let mut broker = broker(1500.0)?;
        let lost = waiting("BBB", Side::Buy, 10);
        let key = Key::of(DAY, &lost.order);
        let ticket = Ticket {
            key: key.clone(),
            shares: 10,
            stop: None,
        };
        journal.write(&ticket, 100.0, "earlier")?;
        broker.price("CCC", 100.0)?;
        let plan = vec![lost, waiting("CCC", Side::Buy, 10)];
        let end = run(&mut broker, &mut world(), &journal, &set, plan, 0)?;
        assert_eq!(end.unknown, [key.text()]);
        assert_eq!(broker.held.get("BBB"), None);
        assert_eq!(broker.held.get("CCC"), Some(&5), "its money isn't free");
        Ok(())
    }

    #[test]
    fn an_order_goes_although_it_is_not_written_down() -> Result<(), Fault> {
        let mut broker = broker(1000.0)?;
        broker.slow.insert("BBB".into());
        run(
            &mut broker,
            &mut world(),
            &journal()?,
            &settings()?,
            vec![waiting("BBB", Side::Buy, 5)],
            0,
        )?;
        // The second run has another folder.
        let again = run(&mut broker, &mut world(), &journal()?, &settings()?, swap(), 0);
        assert!(again.is_err());
        assert_eq!(broker.held.get("AAA"), Some(&10));
        Ok(())
    }

    #[test]
    fn orders_go_after_somebody_stopped_them() -> Result<(), Fault> {
        let mut broker = broker(1000.0)?;
        let mut world = Minutes { left: 3, halted: true };
        let end = run(&mut broker, &mut world, &journal()?, &settings()?, swap(), 1)?;
        assert!(end.halted);
        assert_eq!(end.unsent, ["AAA", "BBB"]);
        assert_eq!(
            stops(&mut broker)?,
            [("AAA".to_owned(), 10)],
            "what is held stays protected"
        );
        Ok(())
    }

    #[test]
    fn orders_go_to_another_account() -> Result<(), Fault> {
        let mut broker = broker(1000.0)?;
        broker.id = "LIVE".into();
        assert!(run(&mut broker, &mut world(), &journal()?, &settings()?, swap(), 1).is_err());
        assert!(broker.orders()?.is_empty());
        Ok(())
    }

    /// Takes stops, and is gone when a sell comes.
    struct Breaks(Pretend);

    impl Broker for Breaks {
        fn account(&mut self) -> Result<Account, Fault> {
            self.0.account()
        }
        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.0.held()
        }
        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.0.prices(names)
        }
        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            self.0.orders()
        }
        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            match ticket.key.kind {
                Kind::Sell => Err(Fault::Input("the broker doesn't answer".into())),
                _ => self.0.place(ticket),
            }
        }
        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            self.0.cancel(key)
        }
    }

    #[test]
    fn a_holding_stays_without_a_stop_after_its_sell_broke_off() -> Result<(), Fault> {
        let mut broker = Breaks(broker(0.0)?);
        assert!(run(&mut broker, &mut world(), &journal()?, &settings()?, swap(), 0).is_err());
        assert_eq!(stops(&mut broker.0)?, [("AAA".to_owned(), 10)]);
        Ok(())
    }

    /// Its stop sells 6 of the 10 shares while the run asks for its end.
    struct Falls(Pretend);

    impl Broker for Falls {
        fn account(&mut self) -> Result<Account, Fault> {
            self.0.account()
        }
        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            self.0.held()
        }
        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.0.prices(names)
        }
        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            self.0.orders()
        }
        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            self.0.place(ticket)
        }
        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            self.0.cancel(key)?;
            self.0.held.insert("AAA".into(), 4);
            Ok(())
        }
    }

    #[test]
    fn more_is_sold_than_the_stop_left() -> Result<(), Fault> {
        let mut broker = Falls(broker(0.0)?);
        let end = run(&mut broker, &mut world(), &journal()?, &settings()?, swap(), 0)?;
        assert_eq!(broker.0.held, [("BBB".to_owned(), 4)].into());
        assert!(end.unsent.is_empty());
        Ok(())
    }
}
