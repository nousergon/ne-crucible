//! Compares each answer of the broker with the last and tells the trading day only what is new.

use super::{Key, Kind, Known};
use crate::{Fault, orders::ByName, trading_day::TradingDay};

/// The orders of one day at the broker, as the last answer had them. `TradingDay` must know each buy and sell already,
/// because it let it go or by `sent`.
#[derive(Clone, Debug)]
pub struct Follow {
    day: String,
    /// By key.
    last: ByName<Known>,
}

impl Follow {
    pub fn new(day: &str) -> Self {
        Self {
            day: day.to_owned(),
            last: ByName::new(),
        }
    }

    /// Tells `to` each new fill of our buys and sells of this day, and the end of each. Whether anything of ours is
    /// new, also of a stop, is the answer. After a fault the two no longer agree, and the run must end.
    pub fn tell(&mut self, known: &[Known], to: &mut TradingDay) -> Result<bool, Fault> {
        let ours = |of: &&Known| Key::read(&of.key).is_some_and(|key| key.day == self.day);
        let now: ByName<Known> = known
            .iter()
            .filter(ours)
            .map(|of| (of.key.clone(), of.clone()))
            .collect();
        if let Some(gone) = self.last.keys().find(|key| !now.contains_key(*key)) {
            return Err(Fault::Input(format!("the broker no longer knows {gone}")));
        }
        for (key, of) in &now {
            let before = self.last.get(key);
            let stop = Key::read(key).is_none_or(|key| matches!(key.kind, Kind::Stop(_)));
            if stop || before == Some(of) {
                continue;
            }
            let wrong = |what: &str| Fault::Input(format!("{key}: {what}"));
            let (filled, paid) = before.map_or((0, 0.0), |of| (of.filled, of.filled as f64 * of.average));
            let more = of
                .filled
                .checked_sub(filled)
                .ok_or_else(|| wrong("less is filled than before"))?;
            if more > 0 {
                // What only these shares cost, which the mean of all of them hides.
                let at = (of.filled as f64 * of.average - paid) / more as f64;
                to.fill(&of.order.name, more, at)?;
            }
            // Also of a whole order: it may have gone with fewer shares than the day let go.
            if !of.open && before.is_none_or(|of| of.open) {
                to.ended(&of.order.name)?;
            }
        }
        let new = now != self.last;
        self.last = now;
        Ok(new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{Broker, Ticket, pretend::Pretend},
        orders::{Order, Side},
        timing::{Moments, Timing},
        trading_day::Waiting,
    };

    const DAY: &str = "2026-03-06";
    const NOON: u32 = 12 * 3600;

    fn buy(name: &str, shares: u64) -> Waiting {
        let name = name.to_owned();
        let side = Side::Buy;
        Waiting {
            order: Order { name, side, shares },
            sized: 100.0,
            support: Some(100.0),
        }
    }

    /// AAA went for 10 shares at 100, and BBB waits for what is left of the cash.
    fn start(slow: bool) -> Result<(Pretend, TradingDay), Fault> {
        let set = Moments {
            near_price_from: 14 * 3600,
            all_from: 15 * 3600,
            from_high: 0.1,
            above_support: 0.1,
            from_low: 0.1,
            near_price: 0.1,
        };
        let timing = Timing::new(set, 9 * 3600, 16 * 3600)?;
        let mut day = TradingDay::new(timing, 1500.0, 1e6, 1e6, vec![buy("BBB", 100)])?;
        day.sent(buy("AAA", 10).order, 100.0)?;
        let mut broker = Pretend::new("PAPER", 1500.0, ByName::new());
        broker.price("AAA", 100.0)?;
        if slow {
            broker.slow.insert("AAA".into());
        } else {
            broker.refused.insert("AAA".into());
        }
        let key = Key::of(DAY, &buy("AAA", 10).order);
        broker.place(&Ticket {
            key,
            shares: 10,
            stop: None,
        })?;
        Ok((broker, day))
    }

    fn bbb(day: &mut TradingDay) -> Result<u64, Fault> {
        day.sells(NOON, [("BBB".to_owned(), 100.0)].into());
        Ok(day.buys()?[0].order.shares)
    }

    #[test]
    fn a_fill_is_counted_twice_or_at_the_mean_of_all_fills() -> Result<(), Fault> {
        let (mut broker, mut day) = start(true)?;
        let mut follow = Follow::new(DAY);
        broker.fill("AAA", 4)?;
        assert!(follow.tell(&broker.orders()?, &mut day)?);
        assert!(!follow.tell(&broker.orders()?, &mut day)?);
        broker.price("AAA", 50.0)?;
        broker.fill("AAA", 6)?;
        assert!(follow.tell(&broker.orders()?, &mut day)?);
        assert_eq!(bbb(&mut day)?, 8, "1500 less 4 * 100 and 6 * 50");
        Ok(())
    }

    #[test]
    fn a_refused_buy_keeps_its_money() -> Result<(), Fault> {
        let (mut broker, mut day) = start(false)?;
        Follow::new(DAY).tell(&broker.orders()?, &mut day)?;
        assert_eq!(bbb(&mut day)?, 15);
        Ok(())
    }

    #[test]
    fn an_order_that_vanished_or_lost_fills_is_passed_over() -> Result<(), Fault> {
        let (mut broker, mut day) = start(true)?;
        let mut follow = Follow::new(DAY);
        broker.fill("AAA", 4)?;
        let mut known = broker.orders()?;
        follow.tell(&known, &mut day)?;
        assert!(follow.clone().tell(&[], &mut day).is_err());
        known[0].filled = 3;
        assert!(follow.tell(&known, &mut day).is_err());
        Ok(())
    }
}
