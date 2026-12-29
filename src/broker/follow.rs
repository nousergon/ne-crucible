//! Compares each answer of the broker with the last and tells the trading day only what is new.

use std::collections::{BTreeMap, BTreeSet};

use super::{Key, Kind, Known};
use crate::{Fault, trading_day::TradingDay};

/// What the last answer said of one of our orders.
#[derive(Clone, Debug, Default)]
struct Seen {
    filled: u64,
    average: f64,
    sent: bool,
    ended: bool,
}

/// Follows the orders of one day at the broker.
#[derive(Clone, Debug)]
pub struct Follow {
    day: String,
    seen: BTreeMap<String, Seen>,
}

impl Follow {
    pub fn new(day: &str) -> Self {
        Self {
            day: day.to_owned(),
            seen: BTreeMap::new(),
        }
    }

    /// Tells `to` the fills and ends of our buy and sell orders of this day that it hasn't been told, and returns the
    /// stops that got new fills since the last answer.
    pub fn tell(&mut self, known: &[Known], to: &mut TradingDay) -> Result<Vec<Known>, Fault> {
        let mut here = Vec::new();
        let mut present = BTreeSet::new();
        for of in known {
            let Some(key) = Key::read(&of.key) else { continue };
            if key.day != self.day {
                continue;
            }
            if of.filled > of.order.shares {
                return Err(Fault::Input(format!("{} has more filled than ordered", of.key)));
            }
            if of.filled > 0 && !(of.average.is_finite() && of.average > 0.0) {
                return Err(Fault::Input(format!("{} has no usable average price", of.key)));
            }
            let prev = self.seen.get(&of.key);
            let (was_filled, was_average) = prev.map_or((0, 0.0), |seen| (seen.filled, seen.average));
            if of.filled < was_filled {
                return Err(Fault::Input(format!("{} has fewer filled than before", of.key)));
            }
            let fill = if of.filled > was_filled {
                let shares = of.filled - was_filled;
                let before = if was_filled == 0 {
                    0.0
                } else {
                    was_filled as f64 * was_average
                };
                let price = (of.filled as f64 * of.average - before) / shares as f64;
                if !(price.is_finite() && price > 0.0) {
                    return Err(Fault::Input(format!("{} has no usable price for its new fill", of.key)));
                }
                Some((shares, price))
            } else {
                None
            };
            present.insert(of.key.clone());
            here.push((key, of, fill));
        }
        if let Some(missing) = self.seen.keys().find(|key| !present.contains(*key)) {
            return Err(Fault::Input(format!(
                "{missing} is no longer among the broker's orders"
            )));
        }

        let mut stops = Vec::new();
        for (key, of, fill) in here {
            let prev = self.seen.get(&of.key).cloned().unwrap_or_default();
            let mut next = Seen {
                filled: of.filled,
                average: of.average,
                sent: prev.sent,
                ended: prev.ended,
            };
            match key.kind {
                Kind::Stop(_) => {
                    if fill.is_some() {
                        stops.push(of.clone());
                    }
                }
                Kind::Buy | Kind::Sell => {
                    let end = !of.open && of.filled < of.order.shares && !prev.ended;
                    let send = if prev.sent {
                        None
                    } else if let Some((_, price)) = fill {
                        Some(price)
                    } else if end {
                        // Nothing was filled, so there is no price; the order ends at once and takes nothing.
                        Some(1.0)
                    } else {
                        // An order that is still open without a fill has no price to count it at yet.
                        None
                    };
                    if let Some(price) = send {
                        to.sent(of.order.clone(), price)?;
                        next.sent = true;
                    }
                    if let Some((shares, price)) = fill {
                        to.fill(&of.order.name, shares, price)?;
                    }
                    if end {
                        to.ended(&of.order.name)?;
                        next.ended = true;
                    }
                }
            }
            self.seen.insert(of.key.clone(), next);
        }
        Ok(stops)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{
        broker::{Broker, Key, Kind, Ticket, pretend::Pretend},
        orders::{ByName, Order, Side},
        timing::{Moments, Timing},
        trading_day::Waiting,
    };

    const DAY: &str = "2026-03-06";

    fn time(hour: u32, minute: u32) -> u32 {
        hour * 3600 + minute * 60
    }

    fn timing() -> Timing {
        let set = Moments {
            near_price_from: time(14, 0),
            all_from: time(15, 0),
            from_high: 0.1,
            above_support: 0.1,
            from_low: 0.1,
            near_price: 0.1,
        };
        Timing::new(set, time(9, 30), time(16, 0)).unwrap()
    }

    fn ticket(name: &str, kind: Kind, shares: u64, stop: Option<f64>) -> Ticket {
        Ticket {
            key: Key {
                day: DAY.into(),
                name: name.into(),
                kind,
            },
            shares,
            stop,
        }
    }

    fn day(cash: f64, orders: Vec<Waiting>) -> TradingDay {
        TradingDay::new(timing(), cash, 10_000.0, 10_000.0, orders).unwrap()
    }

    fn next_buy(name: &str, sized: f64) -> Waiting {
        Waiting {
            order: Order {
                name: name.into(),
                side: Side::Buy,
                shares: 10,
            },
            sized,
            support: None,
        }
    }

    fn bought(day: &mut TradingDay, price: f64) -> u64 {
        day.sells(time(15, 0), BTreeMap::from([("BBB".into(), price)]));
        day.buys().unwrap()[0].order.shares
    }

    #[test]
    fn a_fill_in_two_parts_at_two_prices_is_counted_at_what_it_cost() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 0.0, ByName::new());
        broker.slow.insert("AAA".into());
        broker.price("AAA", 100.0)?;
        broker.place(&ticket("AAA", Kind::Buy, 10, None))?;
        let mut follow = Follow::new(DAY);
        let mut day = day(1060.0, vec![next_buy("BBB", 10.0)]);
        follow.tell(&broker.orders()?, &mut day)?;
        broker.fill("AAA", 4)?;
        follow.tell(&broker.orders()?, &mut day)?;
        broker.price("AAA", 110.0)?;
        broker.fill("AAA", 6)?;
        follow.tell(&broker.orders()?, &mut day)?;
        assert_eq!(bought(&mut day, 10.0), 0, "ten shares cost 4 * 100 + 6 * 110");
        Ok(())
    }

    #[test]
    fn the_same_answer_twice_counts_once() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 0.0, ByName::new());
        broker.slow.insert("AAA".into());
        broker.price("AAA", 100.0)?;
        broker.place(&ticket("AAA", Kind::Buy, 10, None))?;
        broker.fill("AAA", 4)?;
        let answer = broker.orders()?;
        let mut follow = Follow::new(DAY);
        let mut day = day(1060.0, vec![next_buy("BBB", 10.0)]);
        day.sells(time(13, 0), BTreeMap::from([("AAA".into(), 110.0)]));
        day.buys().unwrap();
        follow.tell(&answer, &mut day)?;
        follow.tell(&answer, &mut day)?;
        assert_eq!(bought(&mut day, 10.0), 0, "the fill is counted once");
        Ok(())
    }

    #[test]
    fn a_refused_buy_gives_its_money_back_to_the_next_buy() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 0.0, ByName::new());
        broker.refused.insert("AAA".into());
        broker.price("AAA", 100.0)?;
        broker.place(&ticket("AAA", Kind::Buy, 10, None))?;
        let mut follow = Follow::new(DAY);
        let mut day = day(1000.0, vec![next_buy("BBB", 100.0)]);
        follow.tell(&broker.orders()?, &mut day)?;
        assert_eq!(bought(&mut day, 100.0), 10, "the refused buy takes no money");
        Ok(())
    }

    #[test]
    fn an_order_that_vanished_is_a_fault() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 0.0, ByName::new());
        broker.price("AAA", 100.0)?;
        broker.place(&ticket("AAA", Kind::Buy, 10, None))?;
        let mut follow = Follow::new(DAY);
        let mut day = day(0.0, vec![]);
        follow.tell(&broker.orders()?, &mut day)?;
        broker.next_day();
        assert!(
            follow.tell(&broker.orders()?, &mut day).is_err(),
            "the order is missing"
        );
        Ok(())
    }
}
