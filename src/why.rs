//! Which stocks made the gain or loss of a day or of several, in dollars.

use crate::{Fault, orders::ByName, ranked::finite};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Holding {
    pub shares: f64,
    pub price: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stock {
    pub before: Holding,
    pub after: Holding,
    pub bought: f64,
    pub sold: f64,
    /// Money from the stock, such as a dividend.
    pub paid: f64,
}

pub fn made(stocks: &ByName<Stock>) -> Result<ByName<f64>, Fault> {
    let mut made = ByName::new();
    for (name, stock) in stocks {
        let Stock {
            before,
            after,
            bought,
            sold,
            paid,
        } = *stock;
        let amounts = [before.shares, before.price, after.shares, after.price, bought, sold];
        if !finite(&amounts) || amounts.iter().any(|&x| x < 0.0) || !paid.is_finite() {
            return Err(Fault::Input("invalid holding or cash flow".into()));
        }
        let dollars = after.shares * after.price - before.shares * before.price - bought + sold + paid;
        if !dollars.is_finite() {
            return Err(Fault::Input("a stock's result is out of range".into()));
        }
        made.insert(name.clone(), dollars);
    }
    Ok(made)
}

#[derive(Debug, Default)]
pub struct Most {
    pub best: Vec<(String, f64)>,
    pub worst: Vec<(String, f64)>,
    pub rest: f64,
    /// A non-finite result leaves both lists empty and the remainder unknown.
    pub fault: Option<Fault>,
}

/// Up to `count` on each side. The stable sort keeps equal amounts in name order.
pub fn most(made: &ByName<f64>, count: usize) -> Most {
    let mut ranked: Vec<_> = made.iter().collect();
    ranked.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
    let mut most = Most::default();
    for (name, &dollars) in ranked {
        if dollars > 0.0 && most.best.len() < count {
            most.best.push((name.clone(), dollars));
        } else if dollars < 0.0 && most.worst.len() < count {
            most.worst.push((name.clone(), dollars));
        } else {
            most.rest += dollars;
        }
        if !finite(&[dollars, most.rest]) {
            return Most {
                fault: Some(Fault::Input("stock results are out of range".into())),
                rest: f64::NAN,
                ..Most::default()
            };
        }
    }
    most
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(shares: f64, price: f64) -> Holding {
        Holding { shares, price }
    }

    fn stock(before: Holding, after: Holding, bought: f64, sold: f64, paid: f64) -> Stock {
        Stock {
            before,
            after,
            bought,
            sold,
            paid,
        }
    }

    #[test]
    fn purchases_sales_or_dividends_distort_the_days_gain() -> Result<(), Fault> {
        let empty = Holding::default();
        let day = made(&ByName::from([
            ("AAA".into(), stock(held(10.0, 100.0), held(10.0, 103.0), 0.0, 0.0, 0.0)),
            ("BBB".into(), stock(held(5.0, 40.0), empty, 0.0, 205.0, 0.0)),
            ("CCC".into(), stock(empty, held(2.0, 49.0), 100.0, 0.0, 0.0)),
            ("DDD".into(), stock(held(4.0, 10.0), held(4.0, 9.0), 0.0, 0.0, 2.0)),
            ("EEE".into(), Stock::default()),
        ]))?;
        assert_eq!(day.values().sum::<f64>(), 31.0);
        let one = most(&day, 1);
        assert_eq!(one.best, [("AAA".into(), 30.0)]);
        assert_eq!(one.worst, [("CCC".into(), -2.0)]);
        assert_eq!(one.rest, 3.0);

        let all = most(&day, 9);
        assert!(all.fault.is_none());
        assert_eq!(all.best, [("AAA".into(), 30.0), ("BBB".into(), 5.0)]);
        assert_eq!(all.worst, [("CCC".into(), -2.0), ("DDD".into(), -2.0)]);
        assert_eq!(all.rest, 0.0);
        Ok(())
    }

    #[test]
    fn the_smallest_loss_or_a_later_equal_gain_is_shown_first() {
        let day = ByName::from([
            ("A".into(), -1.0),
            ("B".into(), 1.0),
            ("C".into(), 1.0),
            ("D".into(), -3.0),
        ]);
        let one = most(&day, 1);
        assert_eq!(one.best, [("B".into(), 1.0)]);
        assert_eq!(one.worst, [("D".into(), -3.0)]);
        assert_eq!(most(&day, 0).rest, -2.0);
    }

    #[test]
    fn invalid_amounts_pass_for_a_days_result() {
        let rejects = |stock| made(&ByName::from([("A".into(), stock)])).is_err();
        let empty = Holding::default();
        for x in [-1.0, f64::NAN, f64::INFINITY] {
            for bad in [held(x, 0.0), held(0.0, x)] {
                assert!(rejects(stock(bad, empty, 0.0, 0.0, 0.0)));
                assert!(rejects(stock(empty, bad, 0.0, 0.0, 0.0)));
            }
            assert!(rejects(stock(empty, empty, x, 0.0, 0.0)));
            assert!(rejects(stock(empty, empty, 0.0, x, 0.0)));
        }
        assert!(rejects(stock(empty, empty, 0.0, 0.0, f64::NAN)));
        assert!(rejects(stock(empty, empty, 0.0, f64::MAX, f64::MAX)));
        assert!(most(&ByName::from([("A".into(), f64::INFINITY)]), 1).fault.is_some());
    }
}
