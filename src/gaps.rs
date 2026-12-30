//! Which inputs of the model have more gaps on a day or have stopped varying across stocks.

use std::collections::{BTreeMap, BTreeSet};

use tracing::{error, info, warn};

use crate::{Fault, calendar::Date, evening::SHOWN, learn::Archive, recipe::Recipe};

/// A rise above this share of the stocks is said. In the 531 days to 2026-12-28 none was above 0.0055.
const MORE_GAPS: f64 = 0.02;

/// Compares what the recipe takes of each of the newest days in the archive with the latest day before it there, and logs
/// it. A day that can't be compared is an error of its own, and the fault comes once all others are said.
pub fn inputs(archive: &Archive, recipe: &Recipe) -> Result<(), Fault> {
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
                for Worse { column, before, today } in &worse {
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
    worse: Vec<Worse>,
    stuck: Vec<String>,
    all: usize,
}

impl Broken {
    fn of(archive: &Archive, recipe: &Recipe, since: Date, day: Date) -> Result<Self, Fault> {
        let (before, today) = (archive.inputs(recipe, since)?, archive.inputs(recipe, day)?);
        Ok(Self {
            worse: worse(&of(&before)?, &of(&today)?, MORE_GAPS)?,
            stuck: stuck(&before, &today),
            all: today.len(),
        })
    }
}

/// The share of each column that isn't finite. An empty column is all gaps.
fn of(columns: &BTreeMap<String, Vec<f64>>) -> Result<BTreeMap<String, f64>, Fault> {
    let rows = columns.values().next().map_or(0, Vec::len);
    let mut gaps = BTreeMap::new();
    for (name, values) in columns {
        if values.len() != rows {
            return Err(Fault::Input("feature columns have different lengths".into()));
        }
        let share = if rows == 0 {
            1.0
        } else {
            values.iter().filter(|x| !x.is_finite()).count() as f64 / rows as f64
        };
        gaps.insert(name.clone(), share);
    }
    Ok(gaps)
}

#[derive(Debug, PartialEq)]
struct Worse {
    column: String,
    before: f64,
    today: f64,
}

impl Worse {
    fn rise(&self) -> f64 {
        self.today - self.before
    }
}

/// The largest rises first. A new column starts at zero gaps and a lost one is all gaps.
/// A non-finite threshold or gap share is a fault, not a column to skip.
fn worse(before: &BTreeMap<String, f64>, today: &BTreeMap<String, f64>, more: f64) -> Result<Vec<Worse>, Fault> {
    if !more.is_finite() {
        return Err(Fault::Input("the gap threshold isn't finite".into()));
    }
    let names: BTreeSet<_> = before.keys().chain(today.keys()).collect();
    let mut rises = Vec::new();
    for name in names {
        let change = Worse {
            column: name.clone(),
            before: before.get(name).copied().unwrap_or(0.0),
            today: today.get(name).copied().unwrap_or(1.0),
        };
        let rise = change.rise();
        // A finite rise requires both shares to be finite.
        if !rise.is_finite() {
            return Err(Fault::Input("the change in gap shares isn't finite".into()));
        }
        // A share is rounded. A rise by one stock more is far above that.
        if rise > more + 1e-9 {
            rises.push(change);
        }
    }
    // The stable sort keeps equal rises in name order.
    rises.sort_by(|a, b| b.rise().total_cmp(&a.rise()));
    Ok(rises)
}

/// One finite number across all stocks today, where there were at least two distinct finite numbers before.
fn stuck(before: &BTreeMap<String, Vec<f64>>, today: &BTreeMap<String, Vec<f64>>) -> Vec<String> {
    let mut stuck = Vec::new();
    for (name, values) in today {
        let Some((&first, rest)) = values.split_first() else {
            continue;
        };
        if !first.is_finite() || rest.iter().any(|&x| x != first) {
            continue;
        }
        let mut known = before.get(name).into_iter().flatten().filter(|x| x.is_finite());
        if let Some(old) = known.next()
            && known.any(|x| x != old)
        {
            stuck.push(name.clone());
        }
    }
    stuck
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
        let worse = |of: &Broken| of.worse.iter().map(|of| of.column.clone()).collect::<BTreeSet<_>>();
        let (gap, still) = (look(1)?, look(2)?);
        assert!(gap.stuck.is_empty() && worse(&gap) == both.map(String::from).into());
        assert!(still.worse.is_empty() && still.stuck == both);
        // Only the archive's first day has none to compare with, and that isn't passed over.
        assert!(inputs(&archive, &second).unwrap_err().to_string().contains("of 1 days"));
        // The evening failed before the first recipe scored the day.
        fs::remove_file(archive.scores_of(&second.others[0], day(2)))?;
        assert_eq!(worse(&look(2)?), ["predictions[first]".to_string()].into());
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
    fn missing_a_rise_from_one_gap_in_four_to_three() {
        let before = of(&BTreeMap::from([("a".into(), vec![f64::NAN, 1.0, 2.0, 3.0])])).unwrap();
        let today = of(&BTreeMap::from([(
            "a".into(),
            vec![f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 3.0],
        )]))
        .unwrap();
        assert_eq!(
            worse(&before, &today, 0.1).unwrap(),
            [Worse {
                column: "a".into(),
                before: 0.25,
                today: 0.75,
            }]
        );
    }

    #[test]
    fn reporting_a_rise_exactly_at_the_limit() {
        let before = BTreeMap::from([("a".into(), 0.25)]);
        let today = BTreeMap::from([("a".into(), 0.5), ("new".into(), 0.25)]);
        assert!(worse(&before, &today, 0.25).unwrap().is_empty());
        // As floats, 0.05 - 0.03 is above 0.02.
        let share = |gaps| BTreeMap::from([("a".into(), gaps as f64 / 100.0)]);
        assert!(worse(&share(3), &share(5), 0.02).unwrap().is_empty());
        assert_eq!(worse(&share(3), &share(6), 0.02).unwrap().len(), 1);
    }

    #[test]
    fn overlooking_a_lost_column_or_ranking_it_below_smaller_rises() {
        let before = BTreeMap::from([("z".into(), 0.0), ("b".into(), 0.25)]);
        let today = BTreeMap::from([("a".into(), 0.5), ("b".into(), 0.75)]);
        let rises = worse(&before, &today, 0.1).unwrap();
        assert_eq!(
            rises.iter().map(|r| r.column.as_str()).collect::<Vec<_>>(),
            ["z", "a", "b"]
        );
        assert_eq!(rises[0].today, 1.0);
        assert_eq!(rises[1].before, 0.0);
    }

    #[test]
    fn an_invalid_threshold_looks_like_no_regressions() {
        let empty = BTreeMap::new();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(worse(&empty, &empty, bad).is_err());
        }
    }

    #[test]
    fn an_invalid_share_leaves_a_partial_report() {
        let before = BTreeMap::from([("a".into(), 0.0), ("b".into(), 0.25)]);
        let today = BTreeMap::from([("a".into(), 0.5), ("b".into(), 0.25)]);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut bad_before = before.clone();
            bad_before.insert("b".into(), bad);
            assert!(worse(&bad_before, &today, 0.1).is_err());

            let mut bad_today = today.clone();
            bad_today.insert("b".into(), bad);
            assert!(worse(&before, &bad_today, 0.1).is_err());
        }
    }

    #[test]
    fn an_empty_or_short_column_passes_as_complete() {
        let mut columns = BTreeMap::from([("a".into(), vec![])]);
        assert_eq!(of(&columns).unwrap()["a"], 1.0);
        columns.insert("b".into(), vec![1.0]);
        assert!(of(&columns).is_err());
    }

    #[test]
    fn confusing_a_newly_stuck_column_with_one_always_zero() {
        let before = BTreeMap::from([("a".into(), vec![0.0, 1.0]), ("b".into(), vec![0.0, 0.0])]);
        let today = BTreeMap::from([("a".into(), vec![0.0, 0.0]), ("b".into(), vec![0.0, 0.0])]);
        assert_eq!(stuck(&before, &today), ["a"]);
    }
}
