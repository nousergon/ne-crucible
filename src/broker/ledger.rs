//! Whether the day's fills, fees and payments explain the account at the end of it.

pub use crate::orders::Side;
use crate::{
    Fault,
    orders::{ByName, is_price, known, limits},
};

#[derive(Clone, Debug, PartialEq)]
pub struct Fill {
    pub name: String,
    pub side: Side,
    pub shares: u64,
    pub price: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub cash: f64,
    pub held: ByName<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Fine,
    Small,
    Look,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Explained {
    /// What the account has less what it should have.
    pub cash: f64,
    /// Only names that differ, with what there should be and what there is.
    pub shares: ByName<(u64, u64)>,
    pub verdict: Verdict,
}

/// The holdings in `before` already allow for splits.
pub fn explained(before: &State, fills: &[Fill], fees: f64, paid: f64, after: &State) -> Result<Explained, Fault> {
    limits(&[("fees", fees)])?;
    known("payments", paid)?;
    known("cash before", before.cash)?;
    known("cash after", after.cash)?;

    // A sale may come before the purchase that covers it. Check only the day's balance.
    let mut held: ByName<i128> = before
        .held
        .iter()
        .map(|(name, n)| (name.clone(), i128::from(*n)))
        .collect();
    let mut costs = Vec::with_capacity(fills.len());
    for fill in fills {
        if fill.shares == 0 || !is_price(fill.price) {
            return Err(Fault::Input("a fill needs shares and a usable price".into()));
        }
        let change = match fill.side {
            Side::Buy => i128::from(fill.shares),
            Side::Sell => -i128::from(fill.shares),
        };
        *held.entry(fill.name.clone()).or_default() += change;
        costs.push(change as f64 * fill.price);
    }
    // Add in a fixed order so reordering fills can't change the verdict at a cash limit.
    costs.sort_unstable_by(f64::total_cmp);
    let expected = before.cash - costs.iter().sum::<f64>() - fees + paid;
    let cash = after.cash - expected;
    known("cash difference", cash)?;

    for name in after.held.keys() {
        held.entry(name.clone()).or_default();
    }
    let mut shares = ByName::new();
    for (name, expected) in held {
        let expected = u64::try_from(expected).map_err(|_| Fault::Input("the day's shares can't be held".into()))?;
        let actual = after.held.get(&name).copied().unwrap_or(0);
        if expected != actual {
            shares.insert(name, (expected, actual));
        }
    }

    let cents = (cash.abs() * 10_000.0).round() / 100.0;
    let verdict = if !shares.is_empty() || cents > 100.0 {
        Verdict::Look
    } else if cents > 5.0 {
        Verdict::Small
    } else {
        Verdict::Fine
    };
    Ok(Explained { cash, shares, verdict })
}

#[cfg(test)]
mod tests {
    use super::{Verdict::*, *};

    fn fill(name: &str, side: Side, shares: u64, price: f64) -> Fill {
        Fill {
            name: name.into(),
            side,
            shares,
            price,
        }
    }

    fn day(cash: f64, aaa: u64, ccc: u64) -> Explained {
        let before = State {
            cash: 1000.00,
            held: ByName::from([("AAA".into(), 10), ("BBB".into(), 3)]),
        };
        let fills = [fill("AAA", Side::Buy, 5, 20.10), fill("BBB", Side::Sell, 3, 50.00)];
        let after = State {
            cash,
            held: ByName::from([("AAA".into(), aaa), ("CCC".into(), ccc)]),
        };
        explained(&before, &fills, 0.35, 1.25, &after).unwrap()
    }

    #[test]
    fn a_sale_fee_or_payment_goes_the_wrong_way() {
        for (cash, verdict) in [(1050.40, Fine), (1050.38, Fine), (1049.90, Small), (1049.00, Look)] {
            let got = day(cash, 15, 0);
            assert!((got.cash - (cash - 1050.40)).abs() < 1e-9);
            assert!(got.shares.is_empty());
            assert_eq!(got.verdict, verdict);
        }
    }

    #[test]
    fn rounding_puts_five_cents_or_a_dollar_over_the_limit() {
        for (cash, verdict) in [
            (1050.45, Fine),
            (1050.45004, Fine),
            (1050.45006, Small),
            (1049.40, Small),
            (1049.39994, Look),
        ] {
            assert_eq!(day(cash, 15, 0).verdict, verdict);
        }
    }

    #[test]
    fn the_right_cash_hides_a_missing_share_or_a_name_nobody_bought() {
        let missing = day(1050.40, 14, 0);
        assert_eq!(missing.verdict, Look);
        assert_eq!(missing.shares["AAA"], (15, 14));
        let extra = day(1050.40, 15, 1);
        assert_eq!(extra.verdict, Look);
        assert_eq!(extra.shares["CCC"], (0, 1));
    }

    #[test]
    fn a_sale_listed_first_looks_short_or_a_real_short_passes() {
        let empty = State::default();
        let mut fills = [fill("AAA", Side::Sell, 1, 2.0), fill("AAA", Side::Buy, 1, 2.0)];
        let check = |fills: &[Fill]| explained(&empty, fills, 0.0, 0.0, &empty);
        assert!(check(&fills[..1]).is_err());
        let sold_first = check(&fills).unwrap();
        assert_eq!(sold_first.verdict, Fine);
        fills.reverse();
        assert_eq!(check(&fills).unwrap(), sold_first);
    }

    #[test]
    fn bad_cash_or_a_fill_without_shares_or_price_passes() {
        let empty = State::default();
        let check = |shares, price| explained(&empty, &[fill("AAA", Side::Buy, shares, price)], 0.0, 0.0, &empty);
        assert!(check(0, 1.0).is_err());
        assert!(check(1, 0.0).is_err());
        assert!(check(1, -1.0).is_err());
        assert!(check(2, f64::MAX).is_err());
        assert!(explained(&empty, &[], -0.01, 0.0, &empty).is_err());
        for cash in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let bad = State {
                cash,
                ..State::default()
            };
            assert!(check(1, cash).is_err());
            assert!(explained(&bad, &[], 0.0, 0.0, &empty).is_err());
            assert!(explained(&empty, &[], 0.0, 0.0, &bad).is_err());
            assert!(explained(&empty, &[], cash, 0.0, &empty).is_err());
            assert!(explained(&empty, &[], 0.0, cash, &empty).is_err());
        }
    }
}
