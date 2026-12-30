//! Whether the first model is better on the days both models have.

use std::collections::BTreeMap;

use tracing::info;

use crate::{
    Fault, alone, better,
    calendar::Date,
    graded,
    learn::Archive,
    ranked,
    recipe::{Estimator, Recipe},
};

const MIN_DAYS: usize = 60;
const TOLERANCE: f64 = 1e-9;
const RHO: f64 = 0.37; // Makes the interval narrowest at 60 days.
const ALPHA: f64 = 0.05;

#[derive(Debug)]
pub struct Compared {
    pub days: usize,
    pub found: Option<Found>,
}

impl Compared {
    fn better(&self) -> bool {
        self.found.as_ref().is_some_and(|f| f.better)
    }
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

/// Whether chance beats the model on its own days.
pub fn faded(days: &BTreeMap<Date, f64>, ahead: usize) -> Result<Compared, Fault> {
    let chance = days.keys().map(|&day| (day, 0.0)).collect();
    compared(&chance, days, ahead)
}

pub fn chosen(lived: &Compared, tried: &Compared) -> bool {
    lived.better() && tried.better()
}

struct Grades {
    lived: BTreeMap<Date, f64>,
    tried: BTreeMap<Date, f64>,
}

/// Reports the monthly comparisons without changing which recipe is used.
pub fn choose(archive: &Archive, current: &Recipe, others: &[Recipe]) -> Result<(), Fault> {
    if others
        .iter()
        .any(|other| other.ahead != current.ahead || other.target != current.target)
    {
        return Err(Fault::Input(
            "recipes with different horizons or targets can't be compared".into(),
        ));
    }

    let _alone = alone(&archive.folder)?;
    let results = archive.results(current)?;
    let grade = |recipe: &Recipe| -> Result<Grades, Fault> {
        let scores = archive
            .whole(recipe)?
            .into_iter()
            .map(|(day, scores)| (day, scores.alpha))
            .collect();
        let lived = graded::days(&scores, &results)?;
        let tried = match recipe.estimator {
            Estimator::Learned { .. } if recipe.folds.is_some() => archive.tried(recipe)?,
            _ => BTreeMap::new(),
        };
        for (how, series) in [("lived", &lived), ("tried", &tried)] {
            let days = series.len();
            let mean = (days > 0).then(|| series.values().sum::<f64>() / days as f64);
            info!(name = recipe.name, how, days, mean, "graded");
        }
        Ok(Grades { lived, tried })
    };

    let against = &current.name;
    let used = grade(current)?;
    let comparison = faded(&used.lived, current.ahead)?;
    let faded = u8::from(comparison.better());
    info!(name = against, how = "lived", days = comparison.days, faded, "faded");
    for other in others {
        let name = &other.name;
        let candidate = grade(other)?;
        let lived = compared(&candidate.lived, &used.lived, current.ahead)?;
        let tried = compared(&candidate.tried, &used.tried, current.ahead)?;
        for (how, comparison) in [("lived", &lived), ("tried", &tried)] {
            let days = comparison.days;
            let found = comparison.found.as_ref();
            let mean = found.map(|f| f.mean);
            let lower = found.map(|f| f.lower);
            let upper = found.map(|f| f.upper);
            info!(name, against, how, days, mean, lower, upper, "compared");
        }
        let better = u8::from(chosen(&lived, &tried));
        info!(name, against, better, "chosen");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs, io,
        path::{Path, PathBuf},
        sync::Arc,
    };

    use serde_json::{Value, json};

    use super::*;
    use crate::learn::tests::{FORMULA, Files, day, recipe};

    fn contents(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut all = BTreeMap::new();
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                all.extend(contents(&path));
                all.insert(path, Vec::new());
            } else {
                all.insert(path.clone(), fs::read(path).unwrap());
            }
        }
        all
    }

    #[test]
    fn comparing_formulas_changes_the_archive_or_counts_scores_as_cross_validation() -> Result<(), Fault> {
        let files = Files::new(3);
        let archive = files.archive();
        let down = recipe(&[("down", &FORMULA.replace("size: 2.0", "size: -2.0"))]);
        let up = recipe(&[("up", FORMULA)]);
        for at in 0..=3 {
            archive.score(&down, day(at))?;
            archive.score(&up, day(at))?;
        }

        let before = contents(&files.0);
        let (reader, writer) = io::pipe()?;
        let log = tracing_subscriber::fmt().json().with_writer(Arc::new(writer)).finish();
        tracing::subscriber::with_default(log, || choose(&archive, &down, &[up]))?;
        assert_eq!(contents(&files.0), before);
        let lines = io::read_to_string(reader)?;
        let mut rows = lines
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].take());
        for (name, mean) in [("down", -1.0), ("up", 1.0)] {
            assert_eq!(
                rows.next().unwrap(),
                json!({"message":"graded", "name":name, "how":"lived", "days":2, "mean":mean})
            );
            assert_eq!(
                rows.next().unwrap(),
                json!({"message":"graded", "name":name, "how":"tried", "days":0})
            );
            if name == "down" {
                assert_eq!(
                    rows.next().unwrap(),
                    json!({"message":"faded", "name":name, "how":"lived", "days":2, "faded":0})
                );
            }
        }
        for (how, days) in [("lived", 2), ("tried", 0)] {
            assert_eq!(
                rows.next().unwrap(),
                json!({"message":"compared", "name":"up", "against":"down", "how":how, "days":days})
            );
        }
        assert_eq!(
            rows.next().unwrap(),
            json!({"message":"chosen", "name":"up", "against":"down", "better":0})
        );
        assert!(rows.next().is_none());
        Ok(())
    }

    #[test]
    fn the_archive_is_opened_before_a_different_horizon_or_target_is_refused() -> Result<(), Fault> {
        let files = Files::new(0);
        let _alone = alone(&files.0)?;
        let current = recipe(&[("current", FORMULA)]);
        let mut other = recipe(&[("other", FORMULA)]);
        let refused = |other: &Recipe| {
            let fault = choose(&files.archive(), &current, std::slice::from_ref(other)).unwrap_err();
            assert!(fault.to_string().contains("horizons or targets"));
        };
        other.ahead += 1;
        refused(&other);
        other.ahead = current.ahead;
        other.target = crate::recipe::Target::AbsForwardReturn;
        refused(&other);
        Ok(())
    }

    fn series(days: i64, even: f64, odd: f64) -> BTreeMap<Date, f64> {
        let start = Date::parse("2026-03-03").unwrap();
        (0..days)
            .map(|i| (start.days_later(i), if i % 2 == 0 { even } else { odd }))
            .collect()
    }

    #[test]
    fn missing_a_model_clearly_worse_than_chance() {
        assert!(faded(&series(60, -0.35, 0.15), 1).unwrap().found.unwrap().better);
    }

    #[test]
    fn flagging_a_model_that_beats_chance() {
        assert!(!faded(&series(60, 0.35, -0.15), 1).unwrap().found.unwrap().better);
    }

    #[test]
    fn declaring_a_model_faded_after_only_59_days() {
        assert!(faded(&series(59, -0.35, 0.15), 1).unwrap().found.is_none());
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
