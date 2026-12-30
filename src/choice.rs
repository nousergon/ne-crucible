//! Whether the first model is better on the days both models have.

use std::collections::BTreeMap;

use crate::{Fault, better, calendar::Date, graded, ranked};

const MIN_DAYS: usize = 60;
const TOLERANCE: f64 = 1e-9;
const RHO: f64 = 0.37; // Makes the interval narrowest at 60 days.
const ALPHA: f64 = 0.05;

#[derive(Debug)]
pub struct Compared {
    pub days: usize,
    pub found: Option<Found>,
}

#[derive(Debug)]
pub struct Found {
    pub mean: f64,
    pub lower: f64,
    pub upper: f64,
    pub better: bool,
}

pub fn compared(first: &BTreeMap<Date, f64>, second: &BTreeMap<Date, f64>, ahead: usize) -> Result<Compared, Fault> {
    let (differences, lags) = graded::differences(first, second, ahead)?;
    if !ranked::finite(&differences) {
        return Err(Fault::Input("daily differences are not finite".into()));
    }
    let days = differences.len();
    let unknown = Compared { days, found: None };
    if days < MIN_DAYS || !ranked::enough(days, lags) {
        return Ok(unknown);
    }

    // Rounding the mean can leave a spread even for identical differences.
    let smallest = differences.iter().copied().fold(f64::INFINITY, f64::min);
    let largest = differences.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if largest - smallest <= TOLERANCE {
        return Ok(unknown);
    }
    let sigma = graded::estimate(&differences, lags)?.spread();
    if sigma <= TOLERANCE {
        return Ok(unknown);
    }

    let interval = better::sequence(&differences, sigma, RHO, ALPHA)?;
    Ok(Compared {
        days,
        found: Some(Found {
            mean: interval.mean,
            lower: interval.lower,
            upper: interval.upper,
            better: interval.better(),
        }),
    })
}

pub fn chosen(lived: &Compared, tried: &Compared) -> bool {
    [lived, tried]
        .iter()
        .all(|c| c.found.as_ref().is_some_and(|f| f.better))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(days: i64, even: f64, odd: f64) -> BTreeMap<Date, f64> {
        let start = Date::parse("2026-03-03").unwrap();
        (0..days)
            .map(|i| (start.days_later(i), if i % 2 == 0 { even } else { odd }))
            .collect()
    }

    fn example(mean: f64) -> Compared {
        compared(&series(60, mean + 0.25, mean - 0.25), &series(60, 0.0, 0.0), 1).unwrap()
    }

    #[test]
    fn missing_a_narrow_lead_or_claiming_one_when_the_interval_crosses_zero() {
        for (mean, better) in [(0.1, true), (0.09, false)] {
            let found = example(mean).found.unwrap();
            assert!((found.mean - mean).abs() < 1e-6);
            assert!((found.lower - (mean - 0.097958)).abs() < 1e-6);
            assert!((found.upper - (mean + 0.097958)).abs() < 1e-6);
            assert_eq!(found.better, better);
        }
    }

    #[test]
    fn an_unshared_day_turns_59_days_into_an_answer() {
        let first = series(60, 0.5, 0.0);
        let second = series(59, 0.0, 0.0);
        for result in [compared(&first, &second, 1), compared(&second, &first, 1)] {
            let comparison = result.unwrap();
            assert_eq!(comparison.days, 59);
            assert!(comparison.found.is_none());
        }
    }

    #[test]
    fn too_few_days_for_the_horizon_treated_as_a_fault() {
        let first = series(60, 0.5, 0.0);
        let second = series(60, 0.0, 0.0);
        assert!(compared(&first, &second, 60).unwrap().found.is_none());
        assert!(compared(&first, &second, 0).is_err());
    }

    #[test]
    fn rounding_or_a_tiny_spread_gives_a_lead() {
        let zero = series(60, 0.0, 0.0);
        for first in [
            series(60, 0.1, 0.1),
            series(60, 1.6 - 1e-16, 1.6),
            series(60, 0.1, 0.1 + 1.5e-9),
        ] {
            assert!(compared(&first, &zero, 1).unwrap().found.is_none());
        }
    }

    #[test]
    fn changes_in_both_models_count_as_a_change_in_their_difference() {
        let first = series(60, 0.9, 0.8);
        let second = series(60, -0.7, -0.8);
        assert!(compared(&first, &second, 1).unwrap().found.is_none());
    }

    #[test]
    fn a_non_finite_difference_passes_as_constant() {
        assert!(compared(&series(60, f64::NAN, 0.1), &series(60, 0.0, 0.0), 1).is_err());
    }

    #[test]
    fn choosing_a_model_without_two_leads() {
        let lead = example(0.1);
        assert!(chosen(&lead, &lead));
        for other in [example(0.09), Compared { days: 0, found: None }] {
            assert!(!chosen(&lead, &other));
            assert!(!chosen(&other, &lead));
        }
    }
}
