//! How well each model ranked the day's returns, and how much better one did on the days both have.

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
    /// The spread of one day's difference if the days were independent.
    pub fn spread(&self) -> f64 {
        self.error * (self.days as f64).sqrt()
    }
}

/// First less second. Consecutive results overlap for `ahead - 1` days.
pub fn paired(first: &BTreeMap<Date, f64>, second: &BTreeMap<Date, f64>, ahead: usize) -> Result<Paired, Fault> {
    let (days, lags) = differences(first, second, ahead)?;
    estimate(&days, lags)
}

pub(crate) fn differences(
    first: &BTreeMap<Date, f64>,
    second: &BTreeMap<Date, f64>,
    ahead: usize,
) -> Result<(Vec<f64>, usize), Fault> {
    let lags = ahead
        .checked_sub(1)
        .ok_or_else(|| Fault::Input("results must look ahead at least one day".into()))?;
    let differences: Vec<_> = first
        .iter()
        .filter_map(|(day, a)| second.get(day).map(|b| a - b))
        .collect();
    Ok((differences, lags))
}

pub(crate) fn estimate(differences: &[f64], lags: usize) -> Result<Paired, Fault> {
    let (mean, error) = ranked::mean(differences, lags)
        .ok_or_else(|| Fault::Input("too few shared days or invalid daily differences".into()))?;
    Ok(Paired {
        days: differences.len(),
        mean,
        error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn four_days() -> (BTreeMap<Date, f64>, BTreeMap<Date, f64>) {
        let start = Date::parse("2026-03-03").unwrap();
        let dates = [0, 1, 2, 3].map(|i| start.days_later(i));
        let series = |values: [f64; 4]| dates.into_iter().zip(values).collect();
        (series([0.10, 0.20, 0.30, 0.20]), series([0.05, 0.10, 0.10, 0.15]))
    }

    #[test]
    fn overlapping_results_counted_as_independent_days() {
        let (first, second) = four_days();
        let comparison = paired(&first, &second, 2).unwrap();
        assert_eq!(comparison.days, 4);
        assert!((comparison.mean - 0.1).abs() < 1e-12);
        assert!((comparison.error - 0.025).abs() < 1e-12);
        assert!((comparison.spread() - 0.05).abs() < 1e-12);
    }

    #[test]
    fn an_unshared_day_changes_the_comparison() {
        let (mut first, second) = four_days();
        let shared = paired(&first, &second, 2).unwrap();
        first.insert(Date::parse("2026-03-02").unwrap(), 0.90);
        let extra = paired(&first, &second, 2).unwrap();
        assert_eq!(
            (extra.days, extra.mean, extra.error),
            (shared.days, shared.mean, shared.error)
        );
    }

    #[test]
    fn zero_horizon_or_too_few_days_give_an_estimate() {
        let (first, second) = four_days();
        for ahead in [0, 4] {
            assert!(paired(&first, &second, ahead).is_err());
        }
    }

    fn named(values: [f64; 3]) -> BTreeMap<String, f64> {
        ["A", "B", "C"].map(String::from).into_iter().zip(values).collect()
    }

    #[test]
    fn a_day_still_waiting_for_results_is_graded() {
        let day = Date::parse("2026-03-02").unwrap();
        let scores = BTreeMap::from([(day, named([3.0, 2.0, 1.0])), (day.next(), named([1.0; 3]))]);
        let results = BTreeMap::from([(day, named([1.0, 2.0, 3.0]))]);
        assert_eq!(days(&scores, &results).unwrap(), BTreeMap::from([(day, -1.0)]));
    }

    #[test]
    fn constant_scores_pass_without_identifying_the_day() {
        let day = Date::parse("2026-03-02").unwrap();
        let scores = BTreeMap::from([(day, named([1.0; 3]))]);
        let results = BTreeMap::from([(day, named([1.0, 2.0, 3.0]))]);
        assert!(
            days(&scores, &results)
                .unwrap_err()
                .to_string()
                .contains(&day.to_string())
        );
    }
}
