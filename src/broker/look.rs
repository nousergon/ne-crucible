//! What a broker says at one moment, in the words of the plan: which orders of the day went, and what they take.

use std::collections::BTreeSet;

use super::{Broker, Orders, settled};
use crate::{
    Fault,
    orders::{ByName, Side},
    trading_day::Gone,
};

/// Cash, holdings and orders of one moment.
#[derive(Debug)]
pub struct Look {
    pub cash: f64,
    pub held: ByName<u64>,
    pub orders: Orders,
}

impl Look {
    pub fn take(broker: &mut dyn Broker, pause: &mut dyn FnMut(), tries: usize) -> Result<Self, Fault> {
        let ask = |broker: &mut dyn Broker| Ok((broker.account()?.cash, broker.held()?));
        let (orders, (cash, held)) = settled(broker, ask, pause, tries)?;
        if !cash.is_finite() {
            return Err(Fault::Input("the broker doesn't know the cash".into()));
        }
        Ok(Self { cash, held, orders })
    }

    /// Every name that is held or that an open order may bring. Their prices say what there is and what is still to pay.
    pub fn names(&self) -> BTreeSet<String> {
        let open = self.orders.iter().filter(|(_, of)| of.open);
        let ordered = open.map(|(_, of)| of.order.name.clone());
        self.held.keys().cloned().chain(ordered).collect()
    }

    /// What orders take of the money and of the day's limit: our own, and each open buy, whoever sent it. `sized` has the
    /// price at which each buy or sell of `day` was sized.
    ///
    /// Our own count whenever they went, because an old stop can sell today too. The broker doesn't say which day an old
    /// order was filled, so all that was filled counts. That can only leave less to buy for, never more.
    pub fn gone(&self, day: &str, sized: &ByName<f64>) -> Vec<Gone> {
        let mut all = Vec::new();
        for (ours, of) in &self.orders {
            if ours.is_none() && !(of.open && of.order.side == Side::Buy) {
                continue;
            }
            // A stop of ours protects, and most never go. What one sold counts.
            let may_go = of.open && !ours.as_ref().is_some_and(|key| key.kind.is_stop());
            all.push(Gone {
                side: of.order.side,
                name: of.order.name.clone(),
                open: if may_go { of.order.shares - of.filled } else { 0 },
                // What others bought is out of the cash already, and the limit is for our own.
                paid: if ours.is_some() && of.filled > 0 {
                    of.filled as f64 * of.average
                } else {
                    0.0
                },
                sized: ours
                    .as_ref()
                    .filter(|key| key.day == day)
                    .and_then(|key| sized.get(&key.name))
                    .copied(),
            });
        }
        all
    }
}

/// Whether one of these is our buy or sell of the name on this day. A stop isn't.
pub fn traded(orders: &Orders, day: &str, name: &str) -> bool {
    let mut ours = orders.iter().filter_map(|(key, _)| key.as_ref());
    ours.any(|key| key.day == day && key.name == name && !key.kind.is_stop())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{Key, Kind, Known, Ticket, pretend::Pretend},
        orders::Order,
    };

    const DAY: &str = "2026-03-06";

    /// An open order for ten shares, of which so many were filled at 50.
    fn order(day: &str, name: &str, kind: Kind, filled: u64) -> (Option<Key>, Known) {
        let key = Key {
            day: day.into(),
            name: name.into(),
            kind,
        };
        let known = Known {
            key: key.text(),
            order: Order {
                name: name.into(),
                side: kind.side(),
                shares: 10,
            },
            stop: kind.is_stop().then_some(40.0),
            filled,
            average: 50.0,
            open: true,
            confirmed: true,
            ending: false,
        };
        (Some(key), known)
    }

    /// The same order of somebody else.
    fn theirs(of: (Option<Key>, Known)) -> (Option<Key>, Known) {
        (None, of.1)
    }

    fn ended(mut of: (Option<Key>, Known)) -> (Option<Key>, Known) {
        of.1.open = false;
        of
    }

    /// Open shares, what was paid, and the price at which it was sized.
    fn takes(of: (Option<Key>, Known)) -> Option<(u64, f64, Option<f64>)> {
        let look = Look {
            cash: 0.0,
            held: ByName::new(),
            orders: vec![of],
        };
        let sized = [("AAA".to_owned(), 60.0)].into();
        let gone = look.gone(DAY, &sized);
        gone.first().map(|of| (of.open, of.paid, of.sized))
    }

    #[test]
    fn an_order_takes_money_or_room_that_nobody_counts() {
        let yesterday = "2026-03-05";
        for (of, expected) in [
            (order(DAY, "AAA", Kind::Buy, 4), Some((6, 200.0, Some(60.0)))),
            (order(DAY, "AAA", Kind::Sell, 4), Some((6, 200.0, Some(60.0)))),
            (ended(order(DAY, "AAA", Kind::Buy, 4)), Some((0, 200.0, Some(60.0)))),
            // A stop only by what it sold.
            (order(DAY, "BBB", Kind::Stop(1), 4), Some((0, 200.0, None))),
            // An old one of ours like one of today, but nobody knows at what price it was sized.
            (order(yesterday, "AAA", Kind::Buy, 4), Some((6, 200.0, None))),
            (order(yesterday, "AAA", Kind::Sell, 4), Some((6, 200.0, None))),
            (
                ended(order(yesterday, "AAA", Kind::Stop(1), 10)),
                Some((0, 500.0, None)),
            ),
            // One of somebody else only by what it may still buy.
            (theirs(order(DAY, "AAA", Kind::Buy, 4)), Some((6, 0.0, None))),
            (theirs(order(DAY, "AAA", Kind::Sell, 4)), None),
            (theirs(ended(order(DAY, "AAA", Kind::Buy, 4))), None),
        ] {
            assert_eq!(takes(of.clone()), expected, "{of:?}");
        }
        // Without a fill nobody has to know a mean price.
        let mut of = order(DAY, "AAA", Kind::Buy, 0);
        of.1.average = f64::NAN;
        assert_eq!(takes(of), Some((10, 0.0, Some(60.0))));
    }

    #[test]
    fn a_name_is_traded_twice_a_day_or_not_at_all_because_of_another_order() {
        let day = |of| traded(&vec![of], DAY, "AAA");
        assert!(day(order(DAY, "AAA", Kind::Buy, 0)) && day(ended(order(DAY, "AAA", Kind::Sell, 0))));
        assert!(!day(order(DAY, "BBB", Kind::Buy, 0)) && !day(order("2026-03-05", "AAA", Kind::Buy, 0)));
        assert!(!day(order(DAY, "AAA", Kind::Stop(1), 0)) && !day(theirs(order(DAY, "AAA", Kind::Buy, 0))));
    }

    #[test]
    fn cash_that_nobody_knows_is_spent_or_an_open_order_has_no_price() -> Result<(), Fault> {
        let mut broker = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 10)].into());
        for name in ["AAA", "BBB"] {
            broker.price(name, 50.0)?;
        }
        broker.slow.insert("BBB".into());
        broker.place(&Ticket {
            key: Key {
                day: DAY.into(),
                name: "BBB".into(),
                kind: Kind::Buy,
            },
            shares: 5,
            stop: None,
            sized: 50.0,
        })?;
        let look = Look::take(&mut broker, &mut || {}, 3)?;
        assert_eq!(look.names(), ["AAA".to_owned(), "BBB".to_owned()].into());
        broker.cash = f64::NAN;
        assert!(Look::take(&mut broker, &mut || {}, 3).is_err());
        Ok(())
    }
}
