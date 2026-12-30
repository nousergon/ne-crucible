//! Which inputs of the model have more gaps on a day or have stopped varying across stocks.

use std::collections::BTreeMap;

use tracing::{error, info, warn};

use crate::{Fault, alone, calendar::Date, evening::SHOWN, learn::Archive, recipe::Recipe};

/// A rise of the gaps by more than so many percent of the stocks is said. In the 531 days to 2026-12-28 none was above 0.55.
const MORE_GAPS: i128 = 2;

/// Compares what the recipe takes of each of the newest days in the archive with the latest day before it there, and logs
/// it. A day that can't be compared is an error of its own, and the fault comes once all others are said.
pub fn inputs(archive: &Archive, recipe: &Recipe) -> Result<(), Fault> {
    // Scores that come in meanwhile would be missing on one side of a comparison only.
    let _alone = alone(&archive.folder)?;
    let days: Vec<_> = archive.featured()?.into_iter().rev().collect();
    let mut failed = 0;
    for (at, day) in days.iter().take(SHOWN).enumerate() {
        let since = days.get(at + 1);
        let broken = match since {
            Some(since) => Broken::of(archive, recipe, *since, *day),
            None => Err(Fault::Input("the archive begins with this day".into())),
        };
        let since = since.map(Date::to_string);
        match broken {
            Ok(Broken { worse, stuck, all }) => {
                for (column, [before, today]) in &worse {
                    warn!(%day, since, column, before, today, "an input has more gaps");
                }
                for column in &stuck {
                    warn!(%day, since, column, "an input has one value for all stocks");
                }
                let (more_gaps, stuck) = (worse.len(), stuck.len());
                info!(%day, since, inputs = all, more_gaps, stuck, "the inputs of a day");
            }
            Err(fault) => {
                failed += 1;
                error!(%day, since, %fault, "the inputs of a day can't be compared");
            }
        }
    }
    match failed {
        _ if days.is_empty() => Err(Fault::Input("the archive has no features to compare".into())),
        0 => Ok(()),
        _ => Err(Fault::Input(format!("the inputs of {failed} days can't be compared"))),
    }
}

/// The inputs of a day that broke, of so many in all.
struct Broken {
    /// The part of the stocks without a value, on the day before and on the day.
    worse: BTreeMap<String, [f64; 2]>,
    stuck: Vec<String>,
    all: usize,
}

impl Broken {
    fn of(archive: &Archive, recipe: &Recipe, since: Date, day: Date) -> Result<Self, Fault> {
        let (mut before, today) = (archive.inputs(recipe, since)?, archive.inputs(recipe, day)?);
        let mut broken = Self {
            worse: BTreeMap::new(),
            stuck: Vec::new(),
            all: today.len(),
        };
        for (column, today) in today {
            let before = before.remove(&column).unwrap_or_default();
            if before.is_empty() || today.is_empty() {
                return Err(Fault::Input("a day has no stocks".into()));
            }
            if more_gaps(&before, &today) {
                let part = |of: &[f64]| gaps(of) as f64 / of.len() as f64;
                broken.worse.insert(column.clone(), [part(&before), part(&today)]);
            }
            if stuck(&before, &today) {
                broken.stuck.push(column);
            }
        }
        Ok(broken)
    }
}

/// How many stocks have no value.
fn gaps(of: &[f64]) -> usize {
    of.iter().filter(|value| !value.is_finite()).count()
}

/// Whole numbers, so nothing is rounded at the limit.
fn more_gaps(before: &[f64], today: &[f64]) -> bool {
    let [was, is] = [before, today].map(|of| gaps(of) as i128);
    let [all_before, all] = [before, today].map(|of| of.len() as i128);
    100 * (is * all_before - was * all) > MORE_GAPS * all * all_before
}

/// Whether all stocks have the same value today, and didn't before.
fn stuck(before: &[f64], today: &[f64]) -> bool {
    let known: Vec<&f64> = before.iter().filter(|value| value.is_finite()).collect();
    today[0].is_finite() && today.iter().all(|value| *value == today[0]) && known.iter().any(|value| *value != known[0])
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{
        learn::tests::{FORMULA, Files, behind_first, day, recipe},
        model,
    };

    #[test]
    fn an_input_or_a_score_that_another_recipe_learns_from_breaks_unseen() -> Result<(), Fault> {
        let files = Files::new(0);
        let (archive, moved) = (files.archive(), FORMULA.replace("size", crate::features::MOVED));
        let second = recipe(&[("second", &behind_first()), ("first", &moved)]);
        files.features(1, &[1, 2, 3], |n| if n == 3 { f64::NAN } else { n as f64 });
        files.features(2, &[1, 2, 3], |_| 0.5);
        for at in 0..3 {
            // On day 1 the third stock has no score, on day 2 all have the same.
            let stocks = if at == 1 { 1..=2 } else { 1..=3 };
            let alpha = stocks
                .map(|n| (format!("S{n}"), if at == 2 { 1.0 } else { n as f64 }))
                .collect();
            let (first, scores) = (&second.others[0], model::Scores { alpha, spread: None });
            let file = archive.scores_of(first, day(at));
            fs::create_dir_all(file.parent().unwrap())?;
            model::write_scores(&file, &day(at).to_string(), scores, &first.said)?;
        }
        let both = ["predictions[first]", crate::features::MOVED];
        let look = |at| Broken::of(&archive, &second, day(at - 1), day(at));
        let worse = |of: &Broken| of.worse.keys().cloned().collect::<Vec<_>>();
        let (gap, still) = (look(1)?, look(2)?);
        assert!(gap.stuck.is_empty() && worse(&gap) == both);
        assert!(still.worse.is_empty() && still.stuck == both);
        // Only the archive's first day has none to compare with, and that isn't passed over.
        assert!(inputs(&archive, &second).unwrap_err().to_string().contains("of 1 days"));
        // The evening failed before the first recipe scored the day.
        fs::remove_file(archive.scores_of(&second.others[0], day(2)))?;
        assert_eq!(worse(&look(2)?), ["predictions[first]"]);
        // A day that can't be read is a fault, but hides no other.
        fs::write(archive.features_of(day(2)), "not a table")?;
        files.features(3, &[1, 2, 3], |n| n as f64);
        assert!(inputs(&archive, &second).unwrap_err().to_string().contains("of 3 days"));
        for at in 0..=3 {
            fs::remove_file(archive.features_of(day(at)))?;
        }
        assert!(
            inputs(&archive, &second)
                .unwrap_err()
                .to_string()
                .contains("no features")
        );
        Ok(())
    }

    #[test]
    fn a_rise_at_the_limit_is_said_or_one_just_above_it_is_not() {
        let of = |gaps: usize, all: usize| {
            (0..all)
                .map(|at| if at < gaps { f64::NAN } else { 1.0 })
                .collect::<Vec<_>>()
        };
        // As floats, 0.05 - 0.03 is above 0.02.
        assert!(!more_gaps(&of(3, 100), &of(5, 100)));
        assert!(more_gaps(&of(3, 100), &of(6, 100)));
        // By 2.0000001 percent.
        assert!(more_gaps(&of(119, 4577), &of(211, 4587)));
    }

    #[test]
    fn an_input_that_never_varied_is_said_to_be_stuck() {
        assert!(stuck(&[0.0, 1.0, f64::NAN], &[0.0, 0.0]));
        assert!(!stuck(&[0.0, 0.0, f64::NAN], &[0.0, 0.0]));
        assert!(!stuck(&[0.0, 1.0], &[0.0, f64::NAN]));
    }
}
