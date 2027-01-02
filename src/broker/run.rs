//! A whole trading day at a broker: what goes, when, and what is there at the end.
//!
//! It is a loop: look, do one thing, look again. Of money, holdings and orders it remembers nothing between two looks, so
//! a start in the middle of the day is like any other step.

use serde::{Deserialize, Serialize};
use tracing::{info, info_span, warn};

use super::{
    Broker, Key, Known, Ticket,
    journal::Journal,
    logged::Logged,
    look::{Look, traded},
    protect::{Protected, free, protect},
    summary::{self, Row},
};
use crate::{
    Fault,
    orders::{ByName, Side},
    timing::{Time, Timing},
    trading_day::{Go, TradingDay, Waiting},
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

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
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
    /// A holding that comes down to this price during the day is sold whole.
    pub floors: ByName<f64>,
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

/// A run that broke off. The next one goes on from what there is.
#[derive(Debug, thiserror::Error)]
#[error("the trading day broke off")]
pub struct Broken {
    #[source]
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
    day: &'a str,
    /// Once it was seen it stays, also if somebody takes it back a moment later.
    halted: bool,
}

/// Trades the day of the journal by the orders of the plan, in their order. A name that has an order of this day already
/// gets no second one, also if the plan has changed.
///
/// The journal is this run's alone. A second run at the same time would decide without the orders of this one.
pub fn run(
    broker: &mut dyn Broker,
    world: &mut dyn World,
    journal: &mut Journal,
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
    let journal = &*journal;
    let broker = Logged {
        broker,
        journal,
        run: &set.run,
    };
    let mut desk = Desk {
        broker,
        world,
        set,
        day: journal.day(),
        halted: false,
    };
    let planned: Vec<String> = orders.iter().map(|of| of.order.name.clone()).collect();
    let traded = desk.trade(orders);
    // Always, because a stop may have made way for a sell that never went.
    let end = desk.end(planned);
    if end.is_err() {
        warn!(step = "nobody knows whether each holding has a stop");
    }
    match traded {
        Ok(()) => Ok(end?),
        Err(fault) => Err(Broken {
            fault,
            end: end.ok().map(Box::new),
        }),
    }
}

impl Desk<'_> {
    fn trade(&mut self, mut orders: Vec<Waiting>) -> Result<(), Fault> {
        let set = self.set;
        let before = self.look()?.orders;
        orders.retain(|of| !traded(&before, self.day, &of.order.name));
        let mut day = TradingDay::new(set.timing.clone(), set.max_order, set.max_session, orders)?;
        let mut floors = set.floors.clone();
        // At most one order goes in each round. All that a round knows is of this round, the time too.
        while self.world.time().is_some() {
            self.protect()?;
            let mut names = self.look()?.names();
            names.extend(day.waiting().cloned());
            let prices = self.broker.prices(&names)?;
            // The last look before the money is spent.
            let look = self.look()?;
            let Some(at) = self.world.time() else {
                break;
            };
            day.minute(at, prices);
            // One order a day for each name. After that the stop has to do.
            floors.retain(|name, _| look.held.contains_key(name) && !traded(&look.orders, self.day, name));
            day.fallen(&look.held, &mut floors);
            let gone = look.gone(self.day, &self.broker.journal.sized()?);
            // Whoever is stopped sends nothing more, but keeps the stops until its open orders are done.
            let go = match self.halted()? {
                true => None,
                false => day.next(look.cash - set.cash_kept, &gone)?,
            };
            if let Some(go) = go {
                self.send(go, &look)?;
                continue;
            }
            let ours = |(key, of): &(Option<Key>, Known)| of.open && of.stop.is_none() && key.is_some();
            let watches = !floors.is_empty() && !day.late();
            let done = self.halted || (day.waiting().next().is_none() && !watches);
            // A holding may have no stop only because nobody knew its price for a while. Asked anew, because the last buy may
            // have been filled since the stops were set.
            if done && !look.orders.iter().any(ours) && self.protect()?.lacking.is_empty() {
                break;
            }
            self.world.minute();
        }
        Ok(())
    }

    /// Each holding gets its stop back, also if the broker fails now and then. It needs no cash for that. Everything that
    /// is reported is of one look, the last one of `protect`.
    fn end(&mut self, planned: Vec<String>) -> Result<End, Fault> {
        let mut left = self.set.tries;
        let Protected { orders, lacking } = loop {
            match self.protect() {
                Err(_) if left > 0 => {
                    left -= 1;
                    self.world.pause();
                }
                done => break done?,
            }
        };
        let unsent = planned.into_iter().filter(|name| !traded(&orders, self.day, name));
        let unknown = orders.iter().filter(|(_, of)| !of.confirmed);
        Ok(End {
            unsent: unsent.collect(),
            unknown: unknown.map(|(_, of)| of.key.clone()).collect(),
            rows: summary::rows(self.day, &orders, &self.broker.journal.sized()?),
            without_stop: lacking,
            halted: self.halted,
        })
    }

    fn look(&mut self) -> Result<Look, Fault> {
        Look::take(&mut self.broker, &mut || self.world.pause(), self.set.tries)
    }

    fn halted(&mut self) -> Result<bool, Fault> {
        self.halted = self.halted || self.world.halted()?;
        Ok(self.halted)
    }

    /// Sends the order that was decided from this look.
    fn send(&mut self, go: Go, look: &Look) -> Result<(), Fault> {
        let Go { order, sized, reason } = go;
        let key = Key::of(self.day, &order);
        let mut shares = order.shares;
        // With an order that may have gone nobody knows what is held.
        if look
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
            if self.world.time().is_none() || self.halted()? {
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

    /// Stops go also while all other orders are stopped, and for a name with a buy or sell that nobody knows about: they
    /// only protect, and never sell shares that such an order may sell.
    fn protect(&mut self) -> Result<Protected, Fault> {
        let pause = &mut || self.world.pause();
        protect(&mut self.broker, self.day, self.set.stop_below, pause, self.set.tries)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::{
        broker::{Account, Kind, pretend::Pretend},
        orders::{ByName, Order},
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

    pub(crate) fn settings() -> Result<Settings, Fault> {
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
            floors: ByName::new(),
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
        let mut journal = journal()?;
        let end = run(&mut broker, &mut world(), &mut journal, &settings()?, swap())?;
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
            run(&mut broker, &mut world(), &mut journal()?, &set, plan)?;
            assert_eq!(broker.held.get("BBB"), Some(&bought));
        }
        Ok(())
    }

    #[test]
    fn a_second_start_sends_an_order_again_or_spends_its_money_twice() -> Result<(), Broken> {
        let (set, mut journal) = (settings()?, journal()?);
        let mut broker = broker(1000.0)?;
        broker.slow.insert("BBB".into());
        run(
            &mut broker,
            &mut world(),
            &mut journal,
            &set,
            vec![waiting("BBB", Side::Buy, 8)],
        )?;
        broker.fill("BBB", 3)?;
        // A new plan, made from what is held by now. The five that are open got dearer.
        broker.price("BBB", 120.0)?;
        let plan = vec![waiting("BBB", Side::Buy, 5), waiting("CCC", Side::Buy, 9)];
        let end = run(&mut broker, &mut world(), &mut journal, &set, plan)?;
        assert_eq!(broker.held.get("CCC"), Some(&1), "1000 less 3 * 100 and 5 * 120");
        let bbb = end.rows.iter().filter(|row| row.name == "BBB" && row.stop.is_none());
        assert_eq!(bbb.count(), 1);
        Ok(())
    }

    #[test]
    fn an_order_that_nobody_knows_went_goes_again() -> Result<(), Broken> {
        let (set, mut journal) = (settings()?, journal()?);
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
        let end = run(&mut broker, &mut world(), &mut journal, &set, plan)?;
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
            &mut journal()?,
            &settings()?,
            vec![waiting("BBB", Side::Buy, 5)],
        )?;
        // The second run has another folder.
        assert!(run(&mut broker, &mut world(), &mut journal()?, &settings()?, swap()).is_err());
        assert_eq!(broker.held.get("AAA"), Some(&10));
        Ok(())
    }

    #[test]
    fn an_order_goes_after_somebody_stopped_them_or_takes_the_stop_with_it() -> Result<(), Broken> {
        // At the start, and while the stop of the sell ends.
        for free in [0, 1] {
            let mut broker = broker(1000.0)?;
            // It was seen once, and then the market closes.
            let mut world = Minutes { left: 3, free };
            let end = run(&mut broker, &mut world, &mut journal()?, &settings()?, swap())?;
            assert!(end.halted);
            assert_eq!(end.unsent, ["BBB", "AAA"]);
            assert_eq!(stops(&mut broker)?, [("AAA".to_owned(), 10)]);
        }
        Ok(())
    }

    #[test]
    fn a_buy_filled_after_somebody_stopped_all_orders_has_no_stop() -> Result<(), Broken> {
        let mut broker = unlucky(1000.0)?;
        broker.inner.slow.insert("BBB".into());
        broker.fills = Some(10);
        let mut world = Minutes { left: 40, free: 1 };
        let mut plan = vec![waiting("BBB", Side::Buy, 10), waiting("CCC", Side::Buy, 1)];
        plan[0].at_once = true;
        let end = run(&mut broker, &mut world, &mut journal()?, &settings()?, plan)?;
        assert!(end.halted && end.without_stop.is_empty());
        assert_eq!(end.unsent, ["CCC"]);
        assert_eq!(
            stops(&mut broker.inner)?,
            [("AAA".to_owned(), 10), ("BBB".to_owned(), 10)]
        );
        Ok(())
    }

    #[test]
    fn a_day_starts_with_cash_to_keep_that_makes_no_sense() -> Result<(), Broken> {
        for kept in [-1.0, f64::NAN, f64::INFINITY] {
            let mut set = settings()?;
            set.cash_kept = kept;
            assert!(run(&mut broker(1000.0)?, &mut world(), &mut journal()?, &set, swap()).is_err());
        }
        Ok(())
    }

    #[test]
    fn orders_go_to_another_account() -> Result<(), Broken> {
        let mut broker = broker(1000.0)?;
        broker.id = "LIVE".into();
        assert!(run(&mut broker, &mut world(), &mut journal()?, &settings()?, swap()).is_err());
        assert!(broker.orders()?.is_empty());
        Ok(())
    }

    /// Something goes wrong when a sell comes near.
    struct Unlucky {
        inner: Pretend,
        /// The price falls to this when the stop is asked to end.
        falls: Option<f64>,
        /// The open order of BBB is filled once the prices are asked so many times more.
        fills: Option<u32>,
        /// Nothing answers a sell.
        deaf: bool,
        /// So much cash is left once the prices are asked so many times more.
        left: Option<(u32, f64)>,
        /// Once a stop was asked to end, it takes no other.
        refuses: bool,
        /// Then it doesn't say how much cash there is.
        silent: bool,
        /// Then it doesn't say so many times what is held.
        fails: u32,
        ended: bool,
        /// Somebody else sells so many shares of AAA, and that is open.
        others: u64,
        /// Nobody knows the price of AAA for so many times.
        unpriced: u32,
    }

    impl Unlucky {
        fn answers(&self, it: bool) -> Result<(), Fault> {
            it.then_some(())
                .ok_or_else(|| Fault::Input("the broker doesn't answer".into()))
        }
    }

    impl Broker for Unlucky {
        fn account(&mut self) -> Result<Account, Fault> {
            self.answers(!(self.ended && self.silent))?;
            self.inner.account()
        }
        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            let fails = self.ended && self.fails > 0;
            self.fails -= u32::from(fails);
            self.answers(!fails)?;
            self.inner.held()
        }
        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            match self.left.take() {
                Some((0, cash)) => self.inner.cash = cash,
                left => self.left = left.map(|(times, cash)| (times - 1, cash)),
            }
            if self.fills == Some(0) {
                self.inner.fill("BBB", 10)?;
            }
            self.fills = self.fills.and_then(|times| times.checked_sub(1));
            let mut prices = self.inner.prices(names)?;
            if self.unpriced > 0 {
                self.unpriced -= 1;
                prices.remove("AAA");
            }
            Ok(prices)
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
                return self.answers(false);
            }
            self.inner.place(ticket)
        }
        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            if let Some(at) = self.falls {
                self.inner.price(&key.name, at)?;
            }
            self.ended = true;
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
            fills: None,
            deaf: false,
            left: None,
            refuses: false,
            silent: false,
            fails: 0,
            ended: false,
            others: 0,
            unpriced: 0,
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

    /// AAA has fallen to its floor, and the usual orders go from `all_from` on.
    fn fallen(all_from: Time) -> Result<Settings, Fault> {
        let moments = Moments {
            near_price_from: LATE - 1,
            all_from,
            from_high: 1.0,
            above_support: 0.0,
            from_low: 1.0,
            near_price: 0.0,
        };
        Ok(Settings {
            timing: Timing::new(moments, 9 * 3600, 16 * 3600)?,
            floors: [("AAA".into(), 100.0), ("CCC".into(), 100.0)].into(),
            ..settings()?
        })
    }

    #[test]
    fn a_holding_that_falls_far_during_the_day_waits_for_its_stop_or_is_bought() -> Result<(), Broken> {
        for (all_from, left) in [(LATE + 1800, None), (LATE, Some(&20))] {
            let set = fallen(all_from)?;
            let mut broker = broker(1000.0)?;
            let end = run(
                &mut broker,
                &mut world(),
                &mut journal()?,
                &set,
                vec![waiting("AAA", Side::Buy, 10)],
            )?;
            assert_eq!(broker.held.get("AAA"), left);
            assert_eq!((end.without_stop.len(), end.unsent.len()), (0, 0));
        }
        Ok(())
    }

    #[test]
    fn a_holding_whose_price_comes_back_stays_without_a_stop() -> Result<(), Broken> {
        let mut broker = unlucky(0.0)?;
        broker.unpriced = 6;
        // The end asks once more, so the stop must be there before.
        let end = run(&mut broker, &mut world(), &mut journal()?, &settings()?, vec![])?;
        assert!(broker.unpriced == 0 && end.without_stop.is_empty());
        assert_eq!(stops(&mut broker)?, [("AAA".to_owned(), 10)]);
        Ok(())
    }

    #[test]
    fn a_holding_stays_without_a_stop_after_a_fault_or_nobody_hears_of_it() -> Result<(), Broken> {
        for refuses in [false, true] {
            let mut broker = unlucky(0.0)?;
            broker.refuses = refuses;
            // It comes after the stop of the sell has ended.
            let mut world = Blind(Minutes { left: 20, free: 1 });
            let broken = run(&mut broker, &mut world, &mut journal()?, &settings()?, swap()).err();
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
    fn a_stop_does_not_come_back_because_the_broker_fails_for_a_moment_or_hides_the_cash() -> Result<(), Broken> {
        // Somebody stops all orders when the stop has ended for a sell, and then the cash is hidden.
        let mut broker = unlucky(0.0)?;
        broker.silent = true;
        let mut stopped = Minutes { left: 20, free: 1 };
        let broken = run(&mut broker, &mut stopped, &mut journal()?, &settings()?, swap()).err();
        assert!(broken.is_some_and(|of| of.end.is_some_and(|end| end.without_stop.is_empty())));
        // The holding can't be read at the end, after the old stop has made way for the new one.
        let mut later = unlucky(0.0)?;
        later.fails = 2;
        later.inner.place(&Ticket {
            key: Key {
                day: "2026-03-05".into(),
                name: "AAA".into(),
                kind: Kind::Stop(1),
            },
            shares: 10,
            stop: Some(80.0),
            sized: 100.0,
        })?;
        let mut closed = Minutes { left: 0, free: 100 };
        let end = run(&mut later, &mut closed, &mut journal()?, &settings()?, swap())?;
        assert!(end.without_stop.is_empty() && later.ended && later.fails == 0);
        for broker in [&mut broker, &mut later] {
            assert_eq!(stops(&mut broker.inner)?, [("AAA".to_owned(), 10)]);
        }
        Ok(())
    }

    #[test]
    fn a_stop_sells_the_shares_of_a_sell_that_may_have_gone() -> Result<(), Broken> {
        let mut broker = unlucky(0.0)?;
        broker.deaf = true;
        let end = run(&mut broker, &mut world(), &mut journal()?, &settings()?, swap())?;
        assert_eq!(end.unknown, ["ne-crucible/2026-03-06/AAA/sell"]);
        assert_eq!(stops(&mut broker)?, []);
        Ok(())
    }

    /// A stop that is written down, and nobody knows whether it went.
    fn lost_stop(journal: &mut Journal) -> Result<Ticket, Fault> {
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
        Ok(stop)
    }

    #[test]
    fn a_fallen_holding_that_cannot_be_sold_holds_up_the_other_orders() -> Result<(), Broken> {
        let mut broker = broker(1000.0)?;
        let mut journal = journal()?;
        lost_stop(&mut journal)?;
        let mut other = waiting("BBB", Side::Buy, 5);
        other.at_once = true;
        run(
            &mut broker,
            &mut world(),
            &mut journal,
            &fallen(LATE + 1800)?,
            vec![other],
        )?;
        assert_eq!(broker.held, [("AAA".to_owned(), 10), ("BBB".to_owned(), 5)].into());
        Ok(())
    }

    #[test]
    fn a_holding_is_sold_although_its_stop_may_have_gone() -> Result<(), Broken> {
        let mut broker = broker(0.0)?;
        let mut journal = journal()?;
        let stop = lost_stop(&mut journal)?;
        let end = run(&mut broker, &mut world(), &mut journal, &settings()?, swap())?;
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
            run(&mut broker, &mut world(), &mut journal()?, &settings()?, plan)?;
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
            let end = run(&mut broker, &mut world, &mut journal()?, &settings()?, swap())?;
            assert_eq!(end.unsent, ["BBB", "AAA"], "{left}");
            assert_eq!(stops(&mut broker)?, [("AAA".to_owned(), 10)], "{left}");
        }
        Ok(())
    }

    #[test]
    fn shares_are_sold_that_the_stop_sold_or_that_another_order_sells() -> Result<(), Broken> {
        let mut broker = unlucky(0.0)?;
        broker.falls = Some(70.0);
        let end = run(&mut broker, &mut world(), &mut journal()?, &settings()?, swap())?;
        assert_eq!(
            broker.inner.held,
            [("BBB".to_owned(), 7)].into(),
            "the stop brought 700"
        );
        assert!(end.rows.iter().any(|row| row.stop.is_some() && row.filled == 10));
        assert_eq!(end.unsent, ["AAA"]);

        let mut broker = unlucky(0.0)?;
        broker.others = 4;
        run(&mut broker, &mut world(), &mut journal()?, &settings()?, swap())?;
        assert_eq!(broker.inner.held, [("AAA".to_owned(), 4), ("BBB".to_owned(), 6)].into());
        Ok(())
    }
}
