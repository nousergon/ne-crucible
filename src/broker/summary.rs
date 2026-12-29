//! What became of each of our orders in a day, and what waiting for a good moment cost or saved.

use serde::Serialize;

use super::{Key, Kind, Known};
use crate::{
    Fault,
    orders::{ByName, Side, price},
};

/// One of our orders of the day, as the broker and the prices at which it was sized tell it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Row {
    pub key: String,
    pub name: String,
    pub side: Side,
    pub stop: Option<f64>,
    pub ordered: u64,
    pub filled: u64,
    pub average: f64,
    pub open: bool,
    /// What the filled shares cost more than at the price in `sized`; below 0 when waiting saved money.
    pub cost: Option<f64>,
}

/// The day's orders counted and added up.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Total {
    pub orders: usize,
    pub whole: usize,
    pub part: usize,
    pub none: usize,
    pub bought: f64,
    pub sold: f64,
    pub cost: f64,
    pub cost_bps: f64,
}

/// One row for each order of ours on `day`, sorted by key. Orders of others and of other days are left out.
pub fn rows(day: &str, known: &[Known], sized: &ByName<f64>) -> Result<Vec<Row>, Fault> {
    let mut rows = Vec::new();
    for of in known {
        let Some(key) = Key::read(&of.key) else { continue };
        if key.day != day {
            continue;
        }
        let fits = match key.kind {
            Kind::Buy => of.order.side == Side::Buy && of.stop.is_none(),
            Kind::Sell => of.order.side == Side::Sell && of.stop.is_none(),
            Kind::Stop(_) => of.order.side == Side::Sell && of.stop.is_some(),
        };
        if key.name != of.order.name || !fits {
            return Err(Fault::Input(format!("{} doesn't match its order", of.key)));
        }
        if of.filled > of.order.shares {
            return Err(Fault::Input(format!("{} has more filled than ordered", of.key)));
        }
        if of.filled > 0 && !(of.average.is_finite() && of.average > 0.0) {
            return Err(Fault::Input(format!("{} has no usable average price", of.key)));
        }
        let cost = if of.stop.is_some() || of.filled == 0 {
            None
        } else {
            price(sized, &key.name).map(|at| match of.order.side {
                Side::Buy => (of.average - at) * of.filled as f64,
                Side::Sell => (at - of.average) * of.filled as f64,
            })
        };
        rows.push(Row {
            key: of.key.clone(),
            name: of.order.name.clone(),
            side: of.order.side,
            stop: of.stop,
            ordered: of.order.shares,
            filled: of.filled,
            average: of.average,
            open: of.open,
            cost,
        });
    }
    rows.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(rows)
}

/// The day's orders counted and their money added up.
pub fn total(rows: &[Row]) -> Total {
    let mut total = Total {
        orders: rows.len(),
        ..Total::default()
    };
    let mut costed = 0.0;
    for row in rows {
        let money = row.filled as f64 * row.average;
        match row.side {
            Side::Buy => total.bought += money,
            Side::Sell => total.sold += money,
        }
        if row.filled == 0 {
            total.none += 1;
        } else if row.filled == row.ordered {
            total.whole += 1;
        } else {
            total.part += 1;
        }
        if let Some(cost) = row.cost {
            total.cost += cost;
            costed += money;
        }
    }
    total.cost_bps = if costed == 0.0 {
        0.0
    } else {
        total.cost / costed * 10_000.0
    };
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orders::Order;

    fn known(
        day: &str,
        name: &str,
        kind: Kind,
        stop: Option<f64>,
        shares: (u64, u64),
        average: f64,
        open: bool,
    ) -> Known {
        Known {
            key: Key {
                day: day.into(),
                name: name.into(),
                kind,
            }
            .text(),
            order: Order {
                name: name.into(),
                side: match kind {
                    Kind::Buy => Side::Buy,
                    Kind::Sell | Kind::Stop(_) => Side::Sell,
                },
                shares: shares.0,
            },
            stop,
            filled: shares.1,
            average,
            open,
        }
    }

    #[test]
    fn what_a_day_of_orders_became_and_what_waiting_cost() -> Result<(), Fault> {
        let day = "2026-03-06";
        let known = [
            known(day, "AAA", Kind::Buy, None, (10, 10), 9.0, false),
            known(day, "BBB", Kind::Sell, None, (5, 5), 22.0, false),
            known(day, "CCC", Kind::Stop(1), Some(18.0), (4, 4), 17.5, false),
            known(day, "DDD", Kind::Buy, None, (10, 0), 0.0, true),
            known("2026-03-07", "EEE", Kind::Buy, None, (3, 3), 5.0, false),
            Known {
                key: "someone-else/2026-03-06/FFF/buy".into(),
                ..known(day, "FFF", Kind::Buy, None, (1, 1), 5.0, false)
            },
        ];
        let sized: ByName<f64> = [
            ("AAA".into(), 10.0),
            ("BBB".into(), 20.0),
            ("CCC".into(), 20.0),
            ("DDD".into(), 10.0),
        ]
        .into();
        let rows = rows(day, &known, &sized)?;
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["AAA", "BBB", "CCC", "DDD"]);
        assert_eq!(rows[0].cost, Some(-10.0), "a buy that got cheaper saved money");
        assert_eq!(rows[1].cost, Some(-10.0), "a sell that got dearer saved money");
        assert_eq!(rows[2].cost, None, "a stop has no cost");
        assert_eq!(rows[3].cost, None, "an order without fills has no cost");
        assert_eq!(rows[0].ordered, 10);
        assert_eq!(rows[0].filled, 10);
        assert_eq!(rows[0].average, 9.0);
        assert!(!rows[0].open);
        assert!(rows[3].open);

        let total = total(&rows);
        assert_eq!(total.orders, 4);
        assert_eq!(total.whole, 3);
        assert_eq!(total.part, 0);
        assert_eq!(total.none, 1);
        assert_eq!(total.bought, 90.0);
        assert_eq!(total.sold, 180.0);
        assert_eq!(total.cost, -20.0);
        assert!((total.cost_bps - (-20.0 / 200.0 * 10_000.0)).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn a_partial_fill_counts_in_part_and_without_a_price_has_no_cost() -> Result<(), Fault> {
        let day = "2026-03-06";
        let known = [known(day, "AAA", Kind::Buy, None, (10, 4), 11.0, true)];
        let rows = rows(day, &known, &ByName::new())?;
        assert_eq!(rows[0].cost, None);
        let total = total(&rows);
        assert_eq!((total.orders, total.whole, total.part, total.none), (1, 0, 1, 0));
        assert_eq!(total.bought, 44.0);
        assert_eq!(total.cost, 0.0);
        assert_eq!(total.cost_bps, 0.0);
        Ok(())
    }
}
