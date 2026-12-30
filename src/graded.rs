//! How a model's scores did against what happened, day by day, and how two models' days compare.

use std::collections::BTreeMap;

use crate::{Fault, calendar::Date, model::Scores, ranked};

/// One way of grading a recipe: its days, and the mean and standard error of its daily rank correlations when
/// there are enough days to measure them.
#[derive(Debug, Clone, PartialEq)]
pub struct Graded {
    pub days: usize,
    pub mean: Option<f64>,
    pub error: Option<f64>,
    /// Each graded day's rank correlation, for pairing two recipes on the days both have.
    pub daily: BTreeMap<Date, f64>,
}

/// Grades each day of `scores` that has a result in `results` by the rank agreement between the scores and the
/// result. `ahead` is how many sessions the result covers, so that many overlapping days are allowed for in the
/// standard error.
pub fn days(
    scores: &BTreeMap<Date, Scores>,
    results: &BTreeMap<Date, BTreeMap<String, f64>>,
    ahead: usize,
) -> Result<Graded, Fault> {
    let mut daily = BTreeMap::new();
    for (day, scores) in scores {
        let Some(result) = results.get(day) else {
            continue;
        };
        if let Some(agreement) = ranked::agreement(&scores.alpha, result)? {
            daily.insert(*day, agreement);
        }
    }
    let count = daily.len();
    let values: Vec<f64> = daily.values().copied().collect();
    let lags = ahead.saturating_sub(1);
    let (mean, error) = match ranked::mean(&values, lags) {
        Some((mean, error)) => (Some(mean), Some(error)),
        None => (None, None),
    };
    Ok(Graded {
        days: count,
        mean,
        error,
        daily,
    })
}

/// How two recipes' daily grades compare on the days both have. `spread()` is the long-run standard deviation of
/// the daily difference, allowing for the overlap that a result of `ahead` sessions creates.
#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub days: usize,
    pub mean: Option<f64>,
    pub spread: Option<f64>,
}

impl Pair {
    pub fn spread(&self) -> Option<f64> {
        self.spread
    }
}

/// Pairs two recipes' daily grades on the days both have, subtracting `name` from `other`.
pub fn paired(other: &BTreeMap<Date, f64>, name: &BTreeMap<Date, f64>, ahead: usize) -> Result<Pair, Fault> {
    let mut differences = Vec::new();
    for (day, other) in other {
        if let Some(name) = name.get(day) {
            differences.push(other - name);
        }
    }
    let count = differences.len();
    let lags = ahead.saturating_sub(1);
    let (mean, spread) = match ranked::mean(&differences, lags) {
        Some((mean, error)) => (Some(mean), Some(error * (count as f64).sqrt())),
        None => (None, None),
    };
    Ok(Pair {
        days: count,
        mean,
        spread,
    })
}
