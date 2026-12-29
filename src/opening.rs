//! From the account as the broker shows it before a session, and what the last session wrote down, to what the day's
//! book is made from.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    Fault,
    broker::Account,
    calendar::Date,
    hard_risk::{self, Carried, Decision, Limits, Lockout},
    orders::{ByName, is_price},
};

/// One holding.
#[derive(Clone, Copy, Debug)]
pub struct Position {
    pub shares: u64,
    /// The mean price that was paid for a share.
    pub cost: f64,
    pub price: f64,
}

/// What a session writes down for the next one.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Notes {
    pub day: Date,
    /// The most that the account was ever worth.
    pub peak: f64,
    pub lockouts: BTreeMap<String, Lockout>,
    /// The session that bought each holding. `None` if it is older than the first notes.
    pub since: BTreeMap<String, Option<Date>>,
}

impl Notes {
    /// Whether they can be those of an earlier session than `day`.
    fn check(&self, day: Date) -> Result<(), Fault> {
        let bad = || Fault::Input("the last notes aren't usable".into());
        let mut sessions = vec![self.day];
        let mut right = self.day < day && is_price(self.peak);
        for bought in self.since.values().flatten() {
            // They are of before the orders of their session.
            right &= *bought < self.day;
            sessions.push(*bought);
        }
        for lockout in self.lockouts.values() {
            let (exit, through) = (Date::parse(&lockout.exit_day)?, Date::parse(&lockout.through)?);
            right &= exit <= self.day && exit < through;
            sessions.extend([exit, through]);
        }
        for session in sessions {
            right &= session.is_trading_day()?;
        }
        right.then_some(()).ok_or_else(bad)
    }
}

/// What the day's book is made from.
#[derive(Clone, Debug)]
pub struct Opening {
    /// What the weights are shares of.
    pub money: f64,
    /// The weights held. Together with the cash they are 1.
    pub held: ByName<f64>,
    pub cash: f64,
    /// For how many sessions each has been held, if it is known.
    pub ages: ByName<u32>,
    pub risk: Decision,
    /// To be written down before any order goes.
    pub notes: Notes,
}

/// `most` is the most money that the book may use. `alphas` say which names go first if some must.
pub fn opening(
    day: Date,
    account: &Account,
    positions: &ByName<Position>,
    before: Option<&Notes>,
    limits: &Limits,
    alphas: &ByName<f64>,
    most: f64,
) -> Result<Opening, Fault> {
    let unusable = |what: &str| Fault::Input(format!("{what} isn't usable"));
    if !day.is_trading_day()? {
        return Err(Fault::Input("there is no session on this day".into()));
    }
    if let Some(before) = before {
        before.check(day)?;
    }
    let money = most.min(account.worth);
    if !(is_price(most) && is_price(account.worth)) {
        return Err(unusable("the money"));
    }
    let priced = |of: &Position| of.shares > 0 && is_price(of.cost) && is_price(of.price);
    let losses: ByName<Option<f64>> = positions
        .iter()
        .map(|(name, of)| (name.clone(), Some(of.price / of.cost - 1.0)))
        .collect();
    let mut held: ByName<f64> = positions
        .iter()
        .map(|(name, of)| (name.clone(), of.shares as f64 * of.price / money))
        .collect();
    let all: f64 = held.values().sum();
    let known = losses.values().flatten().chain([&all]).all(|of| of.is_finite());
    if !known || !positions.values().all(priced) {
        return Err(unusable("a holding"));
    }
    // The book has no debt.
    held.values_mut().for_each(|weight| *weight /= all.max(1.0));

    let mut since = BTreeMap::new();
    let mut ages = ByName::new();
    for name in positions.keys() {
        // A holding that the last session didn't have is one that it bought.
        let bought = before.and_then(|before| before.since.get(name).copied().unwrap_or(Some(before.day)));
        since.insert(name.clone(), bought);
        if let Some(bought) = bought {
            ages.insert(name.clone(), sessions(bought, day)?);
        }
    }
    let carried = before.map(|before| Carried {
        peak_nav_usd: Some(before.peak),
        lockouts: before.lockouts.clone(),
        from: Some(before.day.to_string()),
    });
    let risk = hard_risk::decide(
        limits,
        &losses,
        account.worth,
        &carried.unwrap_or_default(),
        &day.to_string(),
        alphas,
    )?;
    Ok(Opening {
        money,
        cash: (1.0 - all).max(0.0),
        held,
        ages,
        notes: Notes {
            day,
            peak: risk.peak_nav_usd,
            lockouts: risk.lockouts.clone(),
            since,
        },
        risk,
    })
}

/// How many sessions there were after `from`, until `to`.
fn sessions(from: Date, to: Date) -> Result<u32, Fault> {
    let (mut on, mut count) = (from, 0);
    while on < to {
        on = on.next();
        count += u32::from(on.is_trading_day()?);
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: &str = "portfolio: {position_loss_floor_pct: -0.5, hard_risk_reentry_lockout_sessions: 1, \
        drawdown_half_size_at: -0.1, drawdown_quarter_size_at: -0.2, drawdown_circuit_breaker_at: -0.9, \
        drawdown_forced_exits_at_half: 0, drawdown_forced_exits_at_quarter: 0}";

    fn date(text: &str) -> Date {
        Date::parse(text).unwrap()
    }

    fn position(shares: u64, cost: f64) -> Position {
        Position {
            shares,
            cost,
            price: 10.0,
        }
    }

    /// With invented money: `cash` and what the holdings are worth.
    fn open(day: &str, cash: f64, held: &[(&str, Position)], before: Option<&Notes>) -> Result<Opening, Fault> {
        let held: ByName<Position> = held.iter().map(|(name, of)| ((*name).to_owned(), *of)).collect();
        let worth = cash + held.values().map(|of| of.shares as f64 * of.price).sum::<f64>();
        let account = Account {
            id: "PAPER".into(),
            cash,
            worth,
        };
        let limits = hard_risk::limits(LIMITS)?;
        opening(date(day), &account, &held, before, &limits, &ByName::new(), 1000.0)
    }

    /// `worth` is what the broker says.
    fn open_worth(worth: f64, held: Position) -> Result<Opening, Fault> {
        let account = Account {
            id: "PAPER".into(),
            cash: 0.0,
            worth,
        };
        let held = [("A".to_owned(), held)].into();
        let limits = hard_risk::limits(LIMITS)?;
        opening(
            date("2026-03-06"),
            &account,
            &held,
            None,
            &limits,
            &ByName::new(),
            1000.0,
        )
    }

    #[test]
    fn a_book_that_weighs_more_than_its_money_or_hides_cash() {
        let (a, b) = (("A", position(20, 10.0)), ("B", position(30, 10.0)));
        for (cash, of, left) in [
            // Half of the account, then more money than the book may use, then a debt.
            (500.0, [0.2, 0.3], 0.5),
            (4500.0, [0.2, 0.3], 0.5),
            (-100.0, [0.4, 0.6], 0.0),
        ] {
            let day = open("2026-03-06", cash, &[a, b], None).unwrap();
            let held: Vec<f64> = day.held.values().copied().collect();
            assert!((held[0] - of[0]).abs() + (held[1] - of[1]).abs() < 1e-12, "{held:?}");
            assert!((day.cash - left).abs() < 1e-12);
            assert_eq!(day.money, (cash + 500.0).min(1000.0));
        }
    }

    #[test]
    fn a_holding_older_or_younger_than_it_is() {
        let old = ("OLD", position(1, 10.0));
        let first = open("2026-12-23", 500.0, &[old], None).unwrap();
        assert!(first.ages.is_empty());
        // The first session bought it. Thursday is a session and Friday a holiday.
        let new = ("NEW", position(1, 10.0));
        let second = open("2026-12-24", 500.0, &[old, new], Some(&first.notes)).unwrap();
        assert_eq!(second.ages, ByName::from([("NEW".to_owned(), 1)]));
        let third = open("2026-12-29", 500.0, &[old, new], Some(&second.notes)).unwrap();
        assert_eq!(third.ages, ByName::from([("NEW".to_owned(), 3)]));
        // Whoever was sold in between starts anew.
        let without = open("2026-12-29", 500.0, &[old], Some(&second.notes)).unwrap();
        let again = open("2026-12-30", 500.0, &[old, new], Some(&without.notes)).unwrap();
        assert_eq!(again.ages, ByName::from([("NEW".to_owned(), 1)]));
        // Nor do the notes of the same day count, which would make a holding of the last session one of this one.
        assert!(open("2026-12-30", 500.0, &[old], Some(&again.notes)).is_err());
    }

    #[test]
    fn a_fall_or_a_lockout_is_forgotten_over_night() {
        let first = open("2026-03-02", 500.0, &[("A", position(50, 20.0))], None).unwrap();
        assert!(first.risk.forced.contains_key("A") && first.risk.buy_multiplier == 1.0);
        let second = open("2026-03-03", 850.0, &[], Some(&first.notes)).unwrap();
        assert!(second.risk.forced.contains_key("A") && second.risk.buy_multiplier == 0.5);
        let third = open("2026-03-04", 900.0, &[], Some(&second.notes)).unwrap();
        assert!(third.risk.forced.is_empty() && third.notes.peak == 1000.0);
        // Notes that can't be are no reason to start anew. The third day is a Wednesday, and Saturday is the 28th.
        let lockout = |exit: &str, through: &str| Lockout {
            exit_day: exit.into(),
            reason: String::new(),
            through: through.into(),
        };
        let right = lockout("2026-03-04", "2026-03-06");
        let notes = |day: &str, peak: f64, since: &str, lockout: Lockout| Notes {
            day: date(day),
            peak,
            lockouts: [("B".to_owned(), lockout)].into(),
            since: [("A".to_owned(), Some(date(since)))].into(),
        };
        for (of, usable) in [
            (notes("2026-03-04", 1000.0, "2026-03-03", right.clone()), true),
            (notes("2026-03-04", f64::NAN, "2026-03-03", right.clone()), false),
            (notes("2026-03-04", 1000.0, "2026-03-04", right.clone()), false),
            (notes("2026-03-04", 1000.0, "2026-02-28", right.clone()), false),
            (notes("2026-02-28", 1000.0, "2026-02-27", right), false),
            (
                notes("2026-03-04", 1000.0, "2026-03-03", lockout("", "2026-03-06")),
                false,
            ),
            (
                notes("2026-03-04", 1000.0, "2026-03-03", lockout("2026-03-05", "2026-03-06")),
                false,
            ),
            (
                notes("2026-03-04", 1000.0, "2026-03-03", lockout("2026-03-04", "2026-03-04")),
                false,
            ),
            (
                notes("2026-03-04", 1000.0, "2026-03-03", lockout("2026-03-04", "2026-03-07")),
                false,
            ),
        ] {
            assert_eq!(open("2026-03-05", 900.0, &[], Some(&of)).is_ok(), usable, "{of:?}");
        }
        assert!(open("2026-03-07", 900.0, &[], None).is_err(), "a Saturday");
    }

    #[test]
    fn an_account_that_nobody_can_count_opens_the_day() {
        for bad in [f64::NAN, f64::INFINITY] {
            assert!(open("2026-03-06", bad, &[], None).is_err());
            assert!(open("2026-03-06", 500.0, &[("A", position(1, bad))], None).is_err());
        }
        // Numbers that are usable, and what comes of them isn't.
        let huge = |shares, cost, price| Position { shares, cost, price };
        for of in [huge(2, 1.0, f64::MAX), huge(1, 1e-300, 1e10)] {
            assert!(open_worth(1000.0, of).is_err());
        }
        assert!(open("2026-03-06", 0.0, &[], None).is_err());
        assert!(open("2026-03-06", 500.0, &[("A", position(0, 10.0))], None).is_err());
    }
}
