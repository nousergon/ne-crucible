//! From what is known at the end of a day to the names that its book is made of.

use std::collections::{BTreeMap, BTreeSet};

use crate::{Fault, features::Bar, orders::ByName, portfolio::Stock, session::Session};

/// The covariance looks at so many days.
const DAYS: usize = 260;

/// What is known at the end of a day.
pub struct Known<'a> {
    pub day: &'a str,
    pub session: &'a Session,
    /// The weights of the book held, also of the benchmark and cash.
    pub held: &'a ByName<f64>,
    /// For how many sessions each has been held. A name without a number has been held for `min_hold`, long enough.
    pub ages: &'a ByName<u32>,
    pub min_hold: Option<u32>,
    /// Names that hard risk sells whole.
    pub forced: &'a BTreeSet<String>,
    /// Dollars traded in a day, over the last 20 days.
    pub volumes: &'a ByName<f64>,
    pub bars: &'a [Bar],
    pub benchmark: &'a str,
    pub cash: &'a str,
}

/// The names of the day: each that has an alpha or is held, by its ticker, then the benchmark and cash.
pub struct Lineup {
    pub names: Vec<String>,
    pub stocks: Vec<Stock>,
    /// The returns of each name on the last days.
    pub returns: Vec<Vec<f64>>,
}

pub fn lineup(of: &Known) -> Result<Lineup, Fault> {
    let session = of.session;
    let count = session.tickers.len();
    let lengths = [
        session.alpha.len(),
        session.eligible.len(),
        session.stance_cap.len(),
        session.spread.as_ref().map_or(count, Vec::len),
    ];
    if lengths.iter().any(|length| *length != count) {
        return Err(Fault::Input(format!(
            "the session's lists don't all have {count} names"
        )));
    }
    let position: BTreeMap<&String, usize> = session.tickers.iter().zip(0..).collect();
    let held = of.held.iter().filter(|(_, weight)| **weight > 0.0);
    let names = names(
        held.map(|(name, _)| name).chain(&session.tickers),
        of.benchmark,
        of.cash,
    );
    let (own, others) = names.split_at(names.len() - 2);

    // The model names a return. The book wants how much better a name is than the others.
    let alphas: Vec<f64> = own
        .iter()
        .filter_map(|name| Some(session.alpha[*position.get(name)?]))
        .collect();
    let mean = alphas.iter().sum::<f64>() / alphas.len().max(1) as f64;
    let common = |name: &String| Stock {
        held: of.held.get(name).copied().unwrap_or_default(),
        age: of.ages.get(name).copied().or(of.min_hold).unwrap_or(1).max(1),
        exit: of.forced.contains(name),
        volume: of.volumes.get(name).copied(),
        ..Stock::default()
    };
    let stocks = own.iter().map(|name| match position.get(name) {
        Some(&at) => Stock {
            alpha: session.alpha[at] - mean,
            doubt: session.spread.as_ref().map(|spread| spread[at]),
            eligible: session.eligible[at],
            most: session.stance_cap[at],
            ..common(name)
        },
        None => common(name),
    });
    let others = others.iter().map(|name| Stock {
        eligible: true,
        most: 1.0,
        ..common(name)
    });
    let stocks = stocks.chain(others).collect();
    Ok(Lineup {
        returns: returns(of.bars, of.day, &names),
        names,
        stocks,
    })
}

/// The names of a day in the order of its covariance: `own`, each once and by its ticker, then the benchmark and cash.
pub(crate) fn names<'a>(own: impl Iterator<Item = &'a String>, benchmark: &str, cash: &str) -> Vec<String> {
    let own: BTreeSet<&String> = own.filter(|name| *name != cash && *name != benchmark).collect();
    let others = [benchmark, cash].map(str::to_owned);
    own.into_iter().cloned().chain(others).collect()
}

/// A name without a price on a day has a return of 0 there, and the whole change on its next day.
pub(crate) fn returns(bars: &[Bar], day: &str, names: &[String]) -> Vec<Vec<f64>> {
    let mut prices: BTreeMap<&str, BTreeMap<&str, f64>> = BTreeMap::new();
    let mut days = BTreeSet::new();
    for bar in bars.iter().filter(|bar| bar.day.as_str() <= day && !bar.close.is_nan()) {
        days.insert(bar.day.as_str());
        prices.entry(&bar.ticker).or_default().insert(&bar.day, bar.close);
    }
    let last: Vec<&str> = days.iter().skip(days.len().saturating_sub(DAYS)).copied().collect();
    let of = |name: &String| {
        let Some(prices) = prices.get(name.as_str()) else {
            return vec![0.0; last.len()];
        };
        let change = |on: &&str| {
            let before = prices.range(..*on).next_back();
            before
                .zip(prices.get(on))
                .map_or(0.0, |((_, before), now)| now / before - 1.0)
        };
        last.iter().map(change).collect()
    };
    names.iter().map(of).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names<T: Copy>(of: &[(&str, T)]) -> ByName<T> {
        of.iter().map(|(name, value)| ((*name).to_owned(), *value)).collect()
    }

    fn bar(day: &str, ticker: &str, close: f64) -> Bar {
        Bar {
            day: day.into(),
            ticker: ticker.into(),
            high: close,
            low: close,
            close,
            volume: 1.0,
        }
    }

    #[test]
    fn a_name_that_is_held_without_a_forecast_shifts_the_others_or_may_be_bought() {
        let session = Session {
            tickers: vec!["B".into(), "C".into()],
            alpha: vec![0.1, 0.3],
            spread: None,
            eligible: vec![true, false],
            stance_cap: vec![0.7, 1.0],
        };
        let mut known = Known {
            day: "2026-03-06",
            session: &session,
            held: &names(&[("A", 0.2), ("B", 0.0), ("GONE", 0.0), ("FUND", 0.1), ("CASH", 0.7)]),
            ages: &names(&[("A", 0)]),
            min_hold: Some(5),
            forced: &BTreeSet::from(["A".to_owned()]),
            volumes: &names(&[("A", 5.0)]),
            bars: &[
                bar("2026-03-04", "A", 1.0),
                bar("2026-03-05", "B", 1.0),
                bar("2026-03-05", "A", f64::NAN),
                bar("2026-03-06", "A", 2.0),
                bar("2026-03-07", "A", 9.0),
            ],
            benchmark: "FUND",
            cash: "CASH",
        };
        let of = lineup(&known).unwrap();
        assert_eq!(of.names, ["A", "B", "C", "FUND", "CASH"]);
        let alphas: Vec<f64> = of.stocks.iter().map(|stock| stock.alpha).collect();
        assert!(
            alphas
                .iter()
                .zip([0.0, -0.1, 0.1, 0.0, 0.0])
                .all(|(a, b)| (a - b).abs() < 1e-12)
        );
        let held = &of.stocks[0];
        assert!(!held.eligible && held.exit && held.most == 0.0 && held.held == 0.2 && held.age == 1);
        assert_eq!(of.stocks[1].age, 5);
        assert_eq!(of.stocks[3].held, 0.1);
        // The day without a price counts with the next one.
        assert_eq!(of.returns[0], [0.0, 0.0, 1.0]);

        let session = Session {
            alpha: vec![0.1],
            ..session.clone()
        };
        known.session = &session;
        assert!(lineup(&known).is_err());
    }
}
