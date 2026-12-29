//! A whole trading day at a broker: what goes, when, and what is there at the end.
//!
//! It is a loop: look, do one thing, look again. Of money, holdings and orders it remembers nothing between two looks, so
//! a start in the middle of the day is like any other step.

use std::collections::BTreeSet;

use tracing::{info, info_span, warn};

use super::{
    Broker, Key, Known, Orders, Ticket,
    journal::Journal,
    logged::Logged,
    protect::{Protected, free, protect},
    settled,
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
    /// The time now. `None` once the market has closed.
    fn time(&mut self) -> Option<Time>;
    /// Waits for the next minute.
    fn minute(&mut self);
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
    /// Planned, and no order went for them.
    pub unsent: Vec<String>,
    /// Whether the run saw that somebody stopped all orders.
    pub halted: bool,
}

/// A run that broke off.
#[derive(Debug, thiserror::Error)]
#[error("{fault}")]
pub struct Broken {
    pub fault: Fault,
    /// What there is, once each holding that can have a stop has it again. `None` if the run never began, or if nobody
    /// knows, and then a person must look.
    pub end: Option<Box<End>>,
}

impl From<Fault> for Broken {
    fn from(fault: Fault) -> Self {
        Self { fault, end: None }
    }
}

struct Desk<'a> {
    broker: Logged<'a>,
    world: &'a mut dyn World,
    set: &'a Settings,
}

/// What there is at one moment.
struct Now {
    cash: f64,
    held: ByName<u64>,
    orders: Orders,
}

/// Trades the day of the journal by the orders of the plan, in their order. A name that has an order of this day already
/// gets no second one, also if the plan has changed.
pub fn run(
    broker: &mut dyn Broker,
    world: &mut dyn World,
    journal: &Journal,
    set: &Settings,
    orders: Vec<Waiting>,
) -> Result<End, Broken> {
    let _span = info_span!("trading day", run = set.run).entered();
    if broker.account()?.id != set.account {
        return Err(Fault::Rule("the broker has another account than the settings".into()).into());
    }
    if !set.cash_kept.is_finite() || set.cash_kept < 0.0 {
        return Err(Fault::Input("the cash that is kept isn't usable".into()).into());
    }
    let broker = Logged {
        broker,
        journal,
        run: &set.run,
    };
    let mut desk = Desk { broker, world, set };
    let planned: Vec<String> = orders.iter().map(|of| of.order.name.clone()).collect();
    match desk.trade(orders) {
        Ok(halted) => Ok(desk.end(planned, halted)?),
        Err(fault) => {
            // A stop may have made way for a sell that never went.
            let end = desk.end(planned, false);
            if let Err(second) = &end {
                warn!(step = "nobody knows whether each holding has a stop", fault = %second);
            }
            let end = end.ok().map(Box::new);
            Err(Broken { fault, end })
        }
    }
}

impl Desk<'_> {
    /// Returns whether somebody stopped all orders.
    fn trade(&mut self, mut orders: Vec<Waiting>) -> Result<bool, Fault> {
        let set = self.set;
        let now = self.look()?;
        orders.retain(|of| !self.traded(&now.orders, &of.order.name));
        let mut day = TradingDay::new(set.timing.clone(), set.max_order, set.max_session, orders)?;
        // At most one order goes in each round. All that a round knows is of this round, the time too.
        while self.world.time().is_some() {
            self.protect()?;
            let mut names = names(&self.look()?);
            names.extend(day.waiting().cloned());
            let prices = self.broker.prices(&names)?;
            // The last look before the money is spent.
            let now = self.look()?;
            let Some(at) = self.world.time() else {
                break;
            };
            day.minute(at, prices);
            let go = day.next(now.cash - set.cash_kept, &self.gone(&now)?)?;
            if self.world.halted()? {
                return Ok(true);
            }
            if let Some(go) = go {
                self.send(go, &now)?;
                continue;
            }
            let ours = |(key, of): &(Option<Key>, Known)| of.open && of.stop.is_none() && key.is_some();
            if day.waiting().next().is_none() && !now.orders.iter().any(ours) {
                break;
            }
            self.world.minute();
        }
        Ok(false)
    }

    /// Everything that is reported is of one look, the last one of `protect`.
    fn end(&mut self, planned: Vec<String>, halted: bool) -> Result<End, Fault> {
        let Protected { orders, lacking } = self.protect()?;
        let unsent = planned.into_iter().filter(|name| !self.traded(&orders, name));
        let unknown = orders.iter().filter(|(_, of)| !of.confirmed);
        Ok(End {
            unsent: unsent.collect(),
            unknown: unknown.map(|(_, of)| of.key.clone()).collect(),
            rows: summary::rows(self.broker.journal.day(), &orders, &self.sized()?),
            without_stop: lacking,
            halted,
        })
    }

    fn look(&mut self) -> Result<Now, Fault> {
        let ask = |broker: &mut dyn Broker| Ok((broker.account()?.cash, broker.held()?));
        let (orders, (cash, held)) = settled(&mut self.broker, ask, &mut || self.world.pause(), self.set.tries)?;
        if !cash.is_finite() {
            return Err(Fault::Input("the broker doesn't know the cash".into()));
        }
        Ok(Now { cash, held, orders })
    }

    /// Whether one of these is our buy or sell of the name on this day. A stop isn't.
    fn traded(&self, orders: &Orders, name: &str) -> bool {
        let day = self.broker.journal.day();
        let mut ours = orders.iter().filter_map(|(key, _)| key.as_ref());
        ours.any(|key| key.day == day && key.name == name && !key.kind.is_stop())
    }

    /// The price at which each buy or sell of the day was sized.
    fn sized(&self) -> Result<ByName<f64>, Fault> {
        let written = self.broker.journal.read()?.into_iter().map(|of| of.ticket);
        let traded = written.filter(|of| !of.key.kind.is_stop());
        Ok(traded.map(|of| (of.key.name, of.sized)).collect())
    }

    /// What orders take of the money and of the limit for the day: our own of today, and each open buy, whoever sent it.
    fn gone(&self, now: &Now) -> Result<Vec<Gone>, Fault> {
        let sized = self.sized()?;
        let mut all = Vec::new();
        for (key, of) in &now.orders {
            let ours = key.as_ref().filter(|key| key.day == self.broker.journal.day());
            if ours.is_none() && !(of.open && of.order.side == Side::Buy) {
                continue;
            }
            // A stop of ours protects, and most never go. What one sold counts.
            let stop = ours.is_some_and(|key| key.kind.is_stop());
            all.push(Gone {
                side: of.order.side,
                name: of.order.name.clone(),
                open: if of.open && !stop {
                    of.order.shares - of.filled
                } else {
                    0
                },
                paid: ours.map_or(0.0, |_| of.filled as f64 * of.average),
                sized: ours.and_then(|key| sized.get(&key.name)).copied(),
            });
        }
        Ok(all)
    }

    /// Sends the order that was decided from this look.
    fn send(&mut self, go: Go, now: &Now) -> Result<(), Fault> {
        let Go { order, sized, reason } = go;
        let key = Key::of(self.broker.journal.day(), &order);
        let mut shares = order.shares;
        // With an order that may have gone nobody knows what is held.
        if now
            .orders
            .iter()
            .any(|(_, of)| !of.confirmed && of.order.name == order.name)
        {
            shares = 0;
        } else if order.side == Side::Sell {
            // At the broker a stop holds the shares that it would sell. One may have sold them a moment ago.
            let pause = &mut || self.world.pause();
            shares = shares.min(free(&mut self.broker, &order.name, pause, self.set.tries)?);
            // The end of a stop takes a while.
            if self.world.time().is_none() || self.world.halted()? {
                shares = 0;
            }
        }
        if shares == 0 {
            warn!(step = "nothing to send", key = key.text(), planned = order.shares, reason = ?reason);
            return Ok(());
        }
        info!(step = "send", key = key.text(), shares, sized, reason = ?reason);
        self.broker.place(&Ticket {
            key: key.clone(),
            shares,
            stop: None,
            sized,
        })?;
        // The buys come next in the same minute, and need the money of a sell.
        for _ in 0..self.set.tries {
            let sells = |(of, known): &(Option<Key>, Known)| known.open && of.as_ref() == Some(&key);
            if order.side == Side::Buy || !self.look()?.orders.iter().any(sells) {
                break;
            }
            self.world.pause();
        }
        Ok(())
    }

    /// Stops go also while all other orders are stopped, and for a name with an order that nobody knows about: they only
    /// protect, and never sell shares that such an order may sell.
    fn protect(&mut self) -> Result<Protected, Fault> {
        let names = names(&self.look()?);
        let prices = self.broker.prices(&names)?;
        let (day, below, tries) = (self.broker.journal.day(), self.set.stop_below, self.set.tries);
        let pause = &mut || self.world.pause();
        protect(&mut self.broker, day, below, &prices, pause, tries)
    }
}

/// Every name that is held or that an open order may bring.
fn names(now: &Now) -> BTreeSet<String> {
    let open = now.orders.iter().filter(|(_, of)| of.open);
    let ordered = open.map(|(_, of)| of.order.name.clone());
    now.held.keys().cloned().chain(ordered).collect()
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

    /// The market closes once it was asked for the time so many times.
    struct Minutes {
        left: u32,
        /// How many more times nobody has stopped the orders.
        free: u32,
    }

    impl World for Minutes {
        /// Late enough for every order to go.
        fn time(&mut self) -> Option<Time> {
            self.left = self.left.checked_sub(1)?;
            Some(LATE)
        }
        fn minute(&mut self) {}
        fn pause(&mut self) {}
        fn halted(&mut self) -> Result<bool, Fault> {
            let halted = self.free == 0;
            self.free = self.free.saturating_sub(1);
            Ok(halted)
        }
    }

    fn world() -> Minutes {
        Minutes { left: 20, free: 100 }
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
    fn a_buy_goes_before_its_sell_has_paid_or_a_holding_stays_without_a_stop() -> Result<(), Broken> {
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
    fn cash_that_is_kept_or_that_other_open_buys_need_is_spent() -> Result<(), Broken> {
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
    fn a_second_start_sends_an_order_again_or_spends_its_money_twice() -> Result<(), Broken> {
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
    fn an_order_that_nobody_knows_went_goes_again() -> Result<(), Broken> {
        let (set, journal) = (settings()?, journal()?);
        let mut broker = broker(1500.0)?;
        let lost = waiting("AAA", Side::Buy, 10);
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
        assert_eq!(broker.held.get("CCC"), Some(&5), "its money isn't free");
        // What is held has a stop all the same.
        assert_eq!(broker.held.get("AAA"), Some(&10));
        assert_eq!(stops(&mut broker)?, [("AAA".to_owned(), 10), ("CCC".to_owned(), 5)]);
        Ok(())
    }

    #[test]
    fn an_order_goes_although_another_is_not_written_down() -> Result<(), Broken> {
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
    fn an_order_goes_after_somebody_stopped_them_or_takes_the_stop_with_it() -> Result<(), Broken> {
        // At the start, and while the stop of the sell ends.
        for free in [0, 1] {
            let mut broker = broker(1000.0)?;
            let mut world = Minutes { left: 20, free };
            let end = run(&mut broker, &mut world, &journal()?, &settings()?, swap())?;
            assert!(end.halted);
            assert_eq!(end.unsent, ["BBB", "AAA"]);
            assert_eq!(stops(&mut broker)?, [("AAA".to_owned(), 10)]);
        }
        Ok(())
    }

    #[test]
    fn a_day_starts_with_cash_to_keep_that_makes_no_sense() -> Result<(), Broken> {
        for kept in [-1.0, f64::NAN, f64::INFINITY] {
            let mut set = settings()?;
            set.cash_kept = kept;
            assert!(run(&mut broker(1000.0)?, &mut world(), &journal()?, &set, swap()).is_err());
        }
        Ok(())
    }

    #[test]
    fn orders_go_to_another_account() -> Result<(), Broken> {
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
        /// So much cash is left once the prices are asked so many times more.
        left: Option<(u32, f64)>,
        /// Once a stop was asked to end, it takes no other.
        refuses: bool,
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
            match self.left.take() {
                Some((0, cash)) => self.inner.cash = cash,
                left => self.left = left.map(|(times, cash)| (times - 1, cash)),
            }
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
                    confirmed: true,
                    ending: false,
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
            if self.refuses {
                self.inner.refused.insert(key.name.clone());
            }
            self.inner.cancel(key)
        }
    }

    fn unlucky(cash: f64) -> Result<Unlucky, Fault> {
        Ok(Unlucky {
            inner: broker(cash)?,
            falls: None,
            deaf: false,
            left: None,
            refuses: false,
            others: 0,
        })
    }

    /// Nobody can tell any more whether somebody stopped all orders.
    struct Blind(Minutes);

    impl World for Blind {
        fn time(&mut self) -> Option<Time> {
            self.0.time()
        }
        fn minute(&mut self) {}
        fn pause(&mut self) {}
        fn halted(&mut self) -> Result<bool, Fault> {
            match self.0.halted()? {
                true => Err(Fault::Input("nothing answers".into())),
                false => Ok(false),
            }
        }
    }

    #[test]
    fn a_holding_stays_without_a_stop_after_a_fault_or_nobody_hears_of_it() -> Result<(), Broken> {
        for refuses in [false, true] {
            let mut broker = unlucky(0.0)?;
            broker.refuses = refuses;
            // It comes after the stop of the sell has ended.
            let mut world = Blind(Minutes { left: 20, free: 1 });
            let broken = run(&mut broker, &mut world, &journal()?, &settings()?, swap()).err();
            let end = broken
                .and_then(|of| of.end)
                .ok_or_else(|| Fault::Input("nothing is told".into()))?;
            assert_eq!(end.unsent, ["BBB", "AAA"]);
            assert_eq!(!end.without_stop.is_empty(), refuses);
            assert_eq!(stops(&mut broker)?.is_empty(), refuses);
        }
        Ok(())
    }

    #[test]
    fn a_stop_sells_the_shares_of_a_sell_that_may_have_gone() -> Result<(), Broken> {
        let mut broker = unlucky(0.0)?;
        broker.deaf = true;
        let end = run(&mut broker, &mut world(), &journal()?, &settings()?, swap())?;
        assert_eq!(end.unknown, ["ne-crucible/2026-03-06/AAA/sell"]);
        assert_eq!(stops(&mut broker)?, []);
        Ok(())
    }

    #[test]
    fn a_holding_is_sold_although_its_stop_may_have_gone() -> Result<(), Broken> {
        let mut broker = broker(0.0)?;
        let journal = journal()?;
        let stop = Ticket {
            key: Key {
                day: DAY.into(),
                name: "AAA".into(),
                kind: Kind::Stop(1),
            },
            shares: 10,
            stop: Some(80.0),
            sized: 100.0,
        };
        journal.write(&stop, "earlier")?;
        let end = run(&mut broker, &mut world(), &journal, &settings()?, swap())?;
        assert_eq!((end.unknown, end.unsent.len()), (vec![stop.key.text()], 2));
        assert!(broker.orders()?.is_empty());
        Ok(())
    }

    #[test]
    fn a_buy_spends_money_that_went_while_the_day_waited() -> Result<(), Broken> {
        // With the prices for the stops, and with the last ones before the order goes.
        for times in [0, 1] {
            let mut broker = unlucky(1000.0)?;
            broker.left = Some((times, 300.0));
            let plan = vec![waiting("BBB", Side::Buy, 10)];
            run(&mut broker, &mut world(), &journal()?, &settings()?, plan)?;
            assert_eq!(broker.inner.held.get("BBB"), Some(&3), "{times}");
        }
        Ok(())
    }

    #[test]
    fn an_order_goes_after_the_market_has_closed() -> Result<(), Broken> {
        // Before anything, after the prices came, and while the stop of the sell ends.
        for left in 0..3 {
            let mut broker = broker(1000.0)?;
            let mut world = Minutes { left, free: 100 };
            let end = run(&mut broker, &mut world, &journal()?, &settings()?, swap())?;
            assert_eq!(end.unsent, ["BBB", "AAA"], "{left}");
            assert_eq!(stops(&mut broker)?, [("AAA".to_owned(), 10)], "{left}");
        }
        Ok(())
    }

    #[test]
    fn shares_are_sold_that_the_stop_sold_or_that_another_order_sells() -> Result<(), Broken> {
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
