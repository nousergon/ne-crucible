//! Daily rank agreement and the comparison of two models on the same days.

use std::collections::BTreeMap;

use crate::{Fault, calendar::Date, ranked};

pub fn days(
    scores: &BTreeMap<Date, BTreeMap<String, f64>>,
    results: &BTreeMap<Date, BTreeMap<String, f64>>,
) -> Result<BTreeMap<Date, f64>, Fault> {
    let mut graded = BTreeMap::new();
    for (&day, scores) in scores {
        let Some(results) = results.get(&day) else { continue };
        let agreement = ranked::agreement(scores, results)?
            .ok_or_else(|| Fault::Input(format!("rank agreement can't be measured on {day}")))?;
        graded.insert(day, agreement);
    }
    Ok(graded)
}

#[derive(Debug)]
pub struct Paired {
    pub days: usize,
    pub mean: f64,
    pub error: f64,
}

impl Paired {
    /// The spread of one day's difference if days were independent.
    pub fn spread(&self) -> f64 {
        self.error * (self.days as f64).sqrt()
    }
}

/// First less second, with Newey-West lags for the days the results overlap.
pub fn paired(first: &BTreeMap<Date, f64>, second: &BTreeMap<Date, f64>, ahead: usize) -> Result<Paired, Fault> {
    let lags = ahead
        .checked_sub(1)
        .ok_or_else(|| Fault::Input("the horizon must be positive".into()))?;
    let differences: Vec<_> = first
        .iter()
        .filter_map(|(day, a)| second.get(day).map(|b| a - b))
        .collect();
    let (mean, error) = ranked::mean(&differences, lags)
        .ok_or_else(|| Fault::Input("the shared days give no estimate of the difference".into()))?;
    Ok(Paired {
        days: differences.len(),
        mean,
        error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(offset: i64) -> Date {
        Date::parse("2026-01-05").unwrap().days_later(offset)
    }

    fn series(values: &[f64]) -> BTreeMap<Date, f64> {
        (0..).zip(values).map(|(i, &value)| (day(i), value)).collect()
    }

    #[test]
    fn overlapping_results_giving_the_wrong_error_or_spread() {
        let first = series(&[0.10, 0.20, 0.30, 0.20]);
        let mut second = series(&[0.05, 0.10, 0.10, 0.15]);
        let check = |pair: Paired| {
            assert_eq!(pair.days, 4);
            assert!((pair.mean - 0.1).abs() < 1e-12);
            assert!((pair.error - 0.025).abs() < 1e-12);
            assert!((pair.spread() - 0.05).abs() < 1e-12);
        };
        check(paired(&first, &second, 2).unwrap());
        second.insert(day(-3), 1.0);
        check(paired(&first, &second, 2).unwrap());
    }

    #[test]
    fn a_zero_horizon_or_too_few_shared_days_giving_an_estimate() {
        let first = series(&[0.1, 0.2, 0.3]);
        let second = series(&[0.2, 0.1]);
        assert!(paired(&first, &second, 0).is_err());
        assert!(paired(&first, &second, 2).is_err());
    }

    fn ranks(last: f64) -> BTreeMap<String, f64> {
        BTreeMap::from([("a".into(), 1.0), ("b".into(), 1.0), ("c".into(), last)])
    }

    #[test]
    fn grading_a_day_before_its_result() {
        let scores = BTreeMap::from([(day(0), ranks(2.0)), (day(1), ranks(1.0))]);
        let results = BTreeMap::from([(day(0), ranks(0.0))]);
        assert_eq!(days(&scores, &results).unwrap(), series(&[-1.0]));
    }

    #[test]
    fn a_constant_score_passing_without_naming_the_day() {
        let scores = BTreeMap::from([(day(0), ranks(1.0))]);
        let results = BTreeMap::from([(day(0), ranks(2.0))]);
        let fault = days(&scores, &results).unwrap_err();
        assert!(fault.to_string().contains(&day(0).to_string()));
    }
}
