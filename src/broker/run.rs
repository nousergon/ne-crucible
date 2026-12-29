//! A whole trading day at a broker: what goes, when, and what is there at the end. Between two steps it remembers nothing
//! that the broker or the journal knows, so a start in the middle of the day is like any other step.

use std::collections::BTreeSet;

use tracing::{info, info_span, warn};

use super::{
    Broker, Key, Known, Moment, Ticket,
    journal::{Journal, Logged, Written},
    moment,
    protect::{free, protect},
    summary::{self, Row},
};
use crate::{
    Fault,
    orders::{ByName, Side},
    timing::{Time, Timing},
    trading_day::{Go, Gone, TradingDay, Waiting},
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
    /// The only account that this may trade in.
    pub account: String,
    pub timing: Timing,
    /// Cash that no buy may touch.
    pub cash_kept: f64,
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
    /// Also of each stop, with what it sold.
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
    broker: Logged<'a>,
    world: &'a mut dyn World,
    set: &'a Settings,
    /// The holdings and orders for which the stops are right.
    protected: (ByName<u64>, Vec<(Option<Key>, Known)>),
}

/// Trades the day of the journal by the orders of the plan, in their order. A name that has an order of this day already
/// gets no second one, also if the plan has changed.
pub fn run(
    broker: &mut dyn Broker,
    world: &mut dyn World,
    journal: &Journal,
    set: &Settings,
    orders: Vec<Waiting>,
) -> Result<End, Fault> {
    let _span = info_span!("trading day", day = journal.day, run = set.run).entered();
    if broker.account()?.id != set.account {
        return Err(Fault::Rule("the broker has another account than the settings".into()));
    }
    if !set.cash_kept.is_finite() {
        return Err(Fault::Input("the cash that is kept isn't usable".into()));
    }
    let mut desk = Desk {
        broker: Logged {
            broker,
            journal,
            run: &set.run,
        },
        world,
        set,
        protected: Default::default(),
    };
    let end = desk.trade(orders);
    // A stop may have made way for a sell that never went. The caller tells the first fault.
    if end.is_err() && desk.protect().is_err() {
        warn!(step = "nobody knows whether each holding has a stop");
    }
    end
}

impl Desk<'_> {
    fn trade(&mut self, mut orders: Vec<Waiting>) -> Result<End, Fault> {
        let set = self.set;
        let mut unsent: BTreeSet<String> = orders.iter().map(|of| of.order.name.clone()).collect();
        let (_, now) = self.protect()?;
        let went = traded(&self.broker.journal.compare(&now)?.0);
        orders.retain(|of| !went.contains(&of.order.name));
        let mut day = TradingDay::new(set.timing.clone(), set.max_order, set.max_session, orders)?;
        let mut halted = false;
        while !halted {
            let mut now = self.look()?;
            let ours = |(key, of): &(Option<Key>, Known)| of.open && of.stop.is_none() && key.is_some();
            if day.waiting().next().is_none() && !now.orders.iter().any(ours) {
                break;
            }
            let Some(at) = self.world.minute() else { break };
            let mut names = names(&now);
            names.extend(day.waiting().cloned());
            day.minute(at, self.broker.prices(&names)?);
            halted = self.world.halted()?;
            while !halted && let Some(go) = day.next(now.cash - set.cash_kept, &self.taken(&now)?) {
                let key = Key::of(&self.broker.journal.day, &go.order);
                halted = !self.send(go)?;
                now = self.look()?;
                // The buys come next in the same minute, and need the money of a sell.
                for _ in 0..set.tries {
                    let sells = |(of, known): &(Option<Key>, Known)| known.open && of.as_ref() == Some(&key);
                    if key.kind.side() == Side::Buy || !now.orders.iter().any(sells) {
                        break;
                    }
                    self.world.pause();
                    now = self.look()?;
                }
            }
            now = self.look()?;
            if (&now.held, &now.orders) != (&self.protected.0, &self.protected.1) {
                self.protect()?;
            }
        }
        let (without_stop, now) = self.protect()?;
        let (written, unknown) = self.broker.journal.compare(&now)?;
        for name in &traded(&written) {
            unsent.remove(name);
        }
        let sized = written.iter().filter(|of| !of.ticket.key.kind.is_stop());
        let sized = sized.map(|of| (of.ticket.key.name.clone(), of.ticket.sized)).collect();
        let known: Vec<Known> = now.orders.into_iter().map(|(_, of)| of).collect();
        Ok(End {
            rows: summary::rows(&self.broker.journal.day, &known, &sized)?,
            unknown,
            without_stop,
            unsent: unsent.into_iter().collect(),
            halted,
        })
    }

    fn look(&mut self) -> Result<Moment, Fault> {
        moment(&mut self.broker, &mut || self.world.pause(), self.set.tries)
    }

    /// What orders take of the money and of the limit for the day.
    fn taken(&self, now: &Moment) -> Result<Vec<Gone>, Fault> {
        let (written, unknown) = self.broker.journal.compare(now)?;
        let mut all = Vec::new();
        for (key, of) in now.orders.iter().filter(|(_, of)| of.stop.is_none()) {
            if of.filled > 0 && !(of.average.is_finite() && of.average > 0.0) {
                return Err(Fault::Input(format!("nobody knows what {} cost", of.key)));
            }
            let written = written.iter().find(|written| Some(&written.ticket.key) == key.as_ref());
            all.push(Gone {
                side: of.order.side,
                name: of.order.name.clone(),
                open: if of.open { of.order.shares - of.filled } else { 0 },
                paid: of.filled as f64 * of.average,
                sized: written.map(|of| of.ticket.sized),
            });
        }
        // They may have gone, so what they take isn't free.
        for of in written.into_iter().map(|of| of.ticket) {
            if !of.key.kind.is_stop() && unknown.contains(&of.key.text()) {
                all.push(Gone {
                    side: of.key.kind.side(),
                    name: of.key.name,
                    open: of.shares,
                    paid: 0.0,
                    sized: Some(of.sized),
                });
            }
        }
        Ok(all)
    }

    /// Writes the order down and sends it. `false` if somebody stopped all orders.
    fn send(&mut self, go: Go) -> Result<bool, Fault> {
        let Go { order, sized, reason } = go;
        let key = Key::of(&self.broker.journal.day, &order);
        let mut shares = order.shares;
        if order.side == Side::Sell {
            // At the broker a stop holds the shares that it would sell. One may have sold them a moment ago.
            let pause = &mut || self.world.pause();
            shares = shares.min(free(&mut self.broker, &order.name, pause, self.set.tries)?);
        }
        if shares == 0 {
            warn!(step = "nothing to send", key = key.text(), planned = order.shares, reason = ?reason);
            return Ok(true);
        }
        // As late as it can be, because the end of a stop takes a while.
        if self.world.halted()? {
            return Ok(false);
        }
        info!(step = "send", key = key.text(), shares, sized, reason = ?reason);
        self.broker.place(&Ticket {
            key,
            shares,
            stop: None,
            sized,
        })?;
        Ok(true)
    }

    /// Stops go also while all other orders are stopped, because they only protect. Returns the names without one, and
    /// the moment for which that is true.
    fn protect(&mut self) -> Result<(Vec<String>, Moment), Fault> {
        let names = names(&self.look()?);
        let prices = self.broker.prices(&names)?;
        let (day, below, tries) = (&self.broker.journal.day, self.set.stop_below, self.set.tries);
        let pause = &mut || self.world.pause();
        let (without, now) = protect(&mut self.broker, day, below, &prices, pause, tries)?;
        if !without.is_empty() {
            warn!(step = "held without a stop", names = ?without);
        }
        self.protected = (now.held.clone(), now.orders.clone());
        Ok((without, now))
    }
}

/// Every name that is held or that an open order may bring.
fn names(now: &Moment) -> BTreeSet<String> {
    let open = now.orders.iter().filter(|(_, of)| of.open);
    let ordered = open.map(|(_, of)| of.order.name.clone());
    now.held.keys().cloned().chain(ordered).collect()
}

/// The names of the buys and sells. Stops aren't among them.
fn traded(written: &[Written]) -> BTreeSet<String> {
    let keys = written.iter().map(|of| &of.ticket.key);
    keys.filter(|key| !key.kind.is_stop())
        .map(|key| key.name.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{Account, Kind, pretend::Pretend},
        orders::Order,
        timing::Moments,
    };

    const DAY: &str = "2026-03-06";
    const LATE: Time = 15 * 3600;

    /// A day of so many minutes, late enough for every order to go.
    struct Minutes {
        left: u32,
        /// How many more times nobody has stopped the orders.
        free: u32,
    }

    impl World for Minutes {
        fn minute(&mut self) -> Option<Time> {
            self.left = self.left.checked_sub(1)?;
            Some(LATE)
        }
        fn pause(&mut self) {}
        fn halted(&mut self) -> Result<bool, Fault> {
            let halted = self.free == 0;
            self.free = self.free.saturating_sub(1);
            Ok(halted)
        }
    }

    fn world() -> Minutes {
        Minutes { left: 3, free: 100 }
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
            account: "PAPER".into(),
            timing: Timing::new(moments, 9 * 3600, 16 * 3600)?,
            cash_kept: 0.0,
            max_order: 1e6,
            max_session: 1e6,
            stop_below: 0.2,
            tries: 3,
            run: "run".into(),
        })
    }

    fn journal() -> Result<Journal, Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-run-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder)?;
        Journal::open(&folder, DAY)
    }

    fn waiting(name: &str, side: Side, shares: u64) -> Waiting {
        let name = name.to_owned();
        Waiting {
            order: Order { name, side, shares },
            sized: 100.0,
            support: None,
            at_once: false,
        }
    }

    /// 10 shares of AAA are held, BBB and CCC aren't, and each costs 100.
    fn broker(cash: f64) -> Result<Pretend, Fault> {
        let mut broker = Pretend::new("PAPER", cash, [("AAA".to_owned(), 10)].into());
        for name in ["AAA", "BBB", "CCC"] {
            broker.price(name, 100.0)?;
        }
        Ok(broker)
    }

    fn swap() -> Vec<Waiting> {
        vec![waiting("BBB", Side::Buy, 10), waiting("AAA", Side::Sell, 10)]
    }

    fn stops(broker: &mut dyn Broker) -> Result<Vec<(String, u64)>, Fault> {
        let open = broker.orders()?.into_iter().filter(|of| of.open && of.stop.is_some());
        Ok(open.map(|of| (of.order.name, of.order.shares)).collect())
    }

    #[test]
    fn a_buy_goes_before_its_sell_has_paid_or_a_holding_stays_without_a_stop() -> Result<(), Fault> {
        let mut broker = broker(0.0)?;
        let journal = journal()?;
        let end = run(&mut broker, &mut world(), &journal, &settings()?, swap())?;
        assert_eq!(broker.held, [("BBB".to_owned(), 10)].into());
        assert_eq!(stops(&mut broker)?, [("BBB".to_owned(), 10)]);
        assert_eq!(end.rows.iter().filter(|row| row.filled == 10).count(), 2);
        assert!(end.unknown.is_empty() && end.without_stop.is_empty() && end.unsent.is_empty() && !end.halted);
        assert_eq!(
            journal.read()?.len(),
            broker.orders()?.len(),
            "stops are written down too"
        );
        Ok(())
    }

    #[test]
    fn cash_that_is_kept_or_that_other_open_buys_need_is_spent() -> Result<(), Fault> {
        for (kept, of_yesterday, bought) in [(300.0, 0, 7), (0.0, 4, 6)] {
            let mut broker = broker(1000.0)?;
            if of_yesterday > 0 {
                broker.slow.insert("CCC".into());
                broker.place(&Ticket {
                    key: Key {
                        day: "2026-03-05".into(),
                        name: "CCC".into(),
                        kind: Kind::Buy,
                    },
                    shares: of_yesterday,
                    stop: None,
                    sized: 50.0,
                })?;
            }
            let mut set = settings()?;
            set.cash_kept = kept;
            let mut plan = vec![waiting("BBB", Side::Buy, 10)];
            plan[0].at_once = true;
            run(&mut broker, &mut world(), &journal()?, &set, plan)?;
            assert_eq!(broker.held.get("BBB"), Some(&bought));
        }
        Ok(())
    }

    #[test]
    fn a_second_start_sends_an_order_again_or_spends_its_money_twice() -> Result<(), Fault> {
        let (set, journal) = (settings()?, journal()?);
        let mut broker = broker(1000.0)?;
        broker.slow.insert("BBB".into());
        run(
            &mut broker,
            &mut world(),
            &journal,
            &set,
            vec![waiting("BBB", Side::Buy, 8)],
        )?;
        broker.fill("BBB", 3)?;
        // A new plan, made from what is held by now. The five that are open got dearer.
        broker.price("BBB", 120.0)?;
        let plan = vec![waiting("BBB", Side::Buy, 5), waiting("CCC", Side::Buy, 9)];
        let end = run(&mut broker, &mut world(), &journal, &set, plan)?;
        assert_eq!(broker.held.get("CCC"), Some(&1), "1000 less 3 * 100 and 5 * 120");
        let bbb = end.rows.iter().filter(|row| row.name == "BBB" && row.stop.is_none());
        assert_eq!(bbb.count(), 1);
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
            sized: 100.0,
        };
        journal.write(&ticket, "earlier")?;
        let plan = vec![lost, waiting("CCC", Side::Buy, 10)];
        let end = run(&mut broker, &mut world(), &journal, &set, plan)?;
        assert_eq!(end.unknown, [key.text()]);
        assert_eq!(broker.held.get("BBB"), None);
        assert_eq!(broker.held.get("CCC"), Some(&5), "its money isn't free");
        Ok(())
    }

    #[test]
    fn an_order_goes_although_another_is_not_written_down() -> Result<(), Fault> {
        let mut broker = broker(1000.0)?;
        run(
            &mut broker,
            &mut world(),
            &journal()?,
            &settings()?,
            vec![waiting("BBB", Side::Buy, 5)],
        )?;
        // The second run has another folder.
        assert!(run(&mut broker, &mut world(), &journal()?, &settings()?, swap()).is_err());
        assert_eq!(broker.held.get("AAA"), Some(&10));
        Ok(())
    }

    #[test]
    fn an_order_goes_after_somebody_stopped_them_or_takes_the_stop_with_it() -> Result<(), Fault> {
        // At the start, and while the stop of the sell ends.
        for free in [0, 1] {
            let mut broker = broker(1000.0)?;
            let mut world = Minutes { left: 3, free };
            let end = run(&mut broker, &mut world, &journal()?, &settings()?, swap())?;
            assert!(end.halted);
            assert_eq!(end.unsent, ["AAA", "BBB"]);
            assert_eq!(stops(&mut broker)?, [("AAA".to_owned(), 10)]);
        }
        Ok(())
    }

    #[test]
    fn orders_go_to_another_account() -> Result<(), Fault> {
        let mut broker = broker(1000.0)?;
        broker.id = "LIVE".into();
        assert!(run(&mut broker, &mut world(), &journal()?, &settings()?, swap()).is_err());
        assert!(broker.orders()?.is_empty());
        Ok(())
    }

    /// Something goes wrong when a sell comes near.
    struct Unlucky {
        inner: Pretend,
        /// The price falls to this when the stop is asked to end.
        falls: Option<f64>,
        /// Nothing answers a sell.
        deaf: bool,
        /// Somebody else sells so many shares of AAA, and that is open.
        others: u64,
    }

    impl Broker for Unlucky {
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
            if self.others > 0 {
                orders.push(Known {
                    key: "somebody".into(),
                    order: Order {
                        name: "AAA".into(),
                        side: Side::Sell,
                        shares: self.others,
                    },
                    stop: None,
                    filled: 0,
                    average: 0.0,
                    open: true,
                });
            }
            Ok(orders)
        }
        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            if self.deaf && ticket.key.kind == Kind::Sell {
                return Err(Fault::Input("the broker doesn't answer".into()));
            }
            self.inner.place(ticket)
        }
        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            if let Some(at) = self.falls {
                self.inner.price(&key.name, at)?;
            }
            self.inner.cancel(key)
        }
    }

    fn unlucky(cash: f64) -> Result<Unlucky, Fault> {
        Ok(Unlucky {
            inner: broker(cash)?,
            falls: None,
            deaf: false,
            others: 0,
        })
    }

    #[test]
    fn a_holding_stays_without_a_stop_after_its_sell_broke_off() -> Result<(), Fault> {
        let mut broker = unlucky(0.0)?;
        broker.deaf = true;
        assert!(run(&mut broker, &mut world(), &journal()?, &settings()?, swap()).is_err());
        assert_eq!(stops(&mut broker)?, [("AAA".to_owned(), 10)]);
        Ok(())
    }

    #[test]
    fn shares_are_sold_that_the_stop_sold_or_that_another_order_sells() -> Result<(), Fault> {
        let mut broker = unlucky(0.0)?;
        broker.falls = Some(70.0);
        let end = run(&mut broker, &mut world(), &journal()?, &settings()?, swap())?;
        assert_eq!(
            broker.inner.held,
            [("BBB".to_owned(), 7)].into(),
            "the stop brought 700"
        );
        assert!(end.rows.iter().any(|row| row.stop.is_some() && row.filled == 10));
        assert_eq!(end.unsent, ["AAA"]);

        let mut broker = unlucky(0.0)?;
        broker.others = 4;
        run(&mut broker, &mut world(), &journal()?, &settings()?, swap())?;
        assert_eq!(broker.inner.held, [("AAA".to_owned(), 4), ("BBB".to_owned(), 6)].into());
        Ok(())
    }
}
