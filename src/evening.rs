//! The new engine's evening: makes the features and scores of each published day that the archive lacks.
//!
//! The scores by the last recipe are written last of all that a day needs, so a day that has them is done. Nothing else is
//! kept about it, so nothing else can be out of date.

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    ops::Bound,
    path::Path,
    time::Instant,
};

use tracing::info;

use crate::{Fault, alone, calendar::Date, learn::Archive, model, ranked, recipe::Recipe};

/// So many days are in what an evening says, so one that was made up for later is still seen.
const SHOWN: usize = 10;

/// What an evening says of a day.
#[derive(Debug, PartialEq)]
struct Row {
    day: Date,
    stocks: usize,
    /// How alike the other engine ranks the stocks that both scored: 1 is the same order. None if it has no scores.
    alike: Option<f64>,
    stocks_in_both: Option<usize>,
    /// Only of a day that this evening made: from how many rows the last recipe learned, and how long the day took.
    rows_learned: Option<usize>,
    ms: Option<u64>,
}

/// Makes each published day that isn't done, the oldest first, and logs what the archive has of the newest days.
/// `published` lists the days, and `features` writes those of a day to a file.
///
/// The past ends with the first day that the recipe has scored. It is a fault if nothing is published after it, or if the
/// other engine, whose scores are in `others`, has none of the newest days to compare with.
pub fn evening(
    published: impl Fn() -> Result<BTreeSet<Date>, Fault>,
    archive: &Archive,
    recipe: &Recipe,
    others: &Path,
    features: impl Fn(Date, &Path) -> Result<(), Fault>,
) -> Result<(), Fault> {
    // Until the last line is said, nobody else changes what it is about.
    let _alone = alone(&archive.folder)?;
    for row in catch_up(&published()?, archive, recipe, others, features)? {
        info!(
            day = %row.day,
            stocks = row.stocks,
            alike = row.alike,
            stocks_in_both = row.stocks_in_both,
            rows_learned = row.rows_learned,
            ms = row.ms,
            "in the archive"
        );
    }
    Ok(())
}

fn catch_up(
    published: &BTreeSet<Date>,
    archive: &Archive,
    recipe: &Recipe,
    others: &Path,
    features: impl Fn(Date, &Path) -> Result<(), Fault>,
) -> Result<Vec<Row>, Fault> {
    let mut scores = archive.own(recipe)?;
    let past = scores.keys().next().copied();
    let past = past.ok_or_else(|| Fault::Input("the archive has no scores to go on from".into()))?;
    // What a run that was cut short has left, also of a day that isn't published any more: the next day would learn from it.
    let left = archive.begun(recipe)?.into_iter();
    for day in left.filter(|day| *day > past && !scores.contains_key(day)) {
        archive.clear(recipe, day)?;
    }
    scores.retain(|day, _| *day > past && published.contains(day));
    let days = published.range((Bound::Excluded(past), Bound::Unbounded));
    let new: Vec<Date> = days.filter(|day| !scores.contains_key(day)).copied().collect();
    let mut made = BTreeMap::new();
    for day in &new {
        let start = Instant::now();
        features(*day, &archive.features_of(*day))?;
        let mut last = 0;
        for (name, stocks, rows_learned) in archive.score_alone(recipe, *day)? {
            info!(%day, name, stocks, rows_learned, "scored");
            last = rows_learned;
        }
        scores.insert(*day, archive.scores(recipe, *day)?);
        made.insert(
            *day,
            (last, u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)),
        );
    }

    if scores.is_empty() {
        return Err(Fault::Input("nothing is published after the archive's past".into()));
    }
    let mut rows = Vec::new();
    for (day, ours) in scores.into_iter().rev().take(SHOWN) {
        let theirs = others.join(format!("{day}.json"));
        let mut row = Row {
            day,
            stocks: ours.alpha.len(),
            alike: None,
            stocks_in_both: None,
            rows_learned: made.get(&day).map(|(rows, _)| *rows),
            ms: made.get(&day).map(|(_, ms)| *ms),
        };
        if theirs.try_exists().map_err(|fault| unusable(&fault))? {
            let theirs = model::read_scores(&theirs, &day.to_string())?.alpha;
            row.alike = ranked::agreement(&ours.alpha, &theirs)?;
            if row.alike.is_none() {
                return Err(Fault::Input(format!("the two scores of {day} can't be compared")));
            }
            row.stocks_in_both = Some(ours.alpha.keys().filter(|name| theirs.contains_key(*name)).count());
        }
        rows.push(row);
    }
    if rows.iter().all(|row| row.alike.is_none()) {
        return Err(Fault::Input("the other engine has no scores of the newest days".into()));
    }
    Ok(rows)
}

fn unusable(fault: &io::Error) -> Fault {
    Fault::Input(format!("the other engine's scores can't be used: {:?}", fault.kind()))
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, fs};

    use super::*;
    use crate::learn::tests::{FORMULA, Files, day, recipe};

    fn days(of: &[usize]) -> BTreeSet<Date> {
        of.iter().map(|at| day(*at)).collect()
    }

    /// The other engine's scores of a day.
    fn other(files: &Files, at: usize, alpha: &str) {
        let text = format!(
            r#"{{"schema_version": "arm_predictions.v1", "trading_day": "{}", "predicted_alpha": {alpha}, "more": 1}}"#,
            day(at)
        );
        fs::create_dir_all(files.0.join("theirs")).unwrap();
        fs::write(files.0.join("theirs").join(format!("{}.json", day(at))), text).unwrap();
    }

    /// Each day has one stock more than the one made before it.
    struct Evenings {
        files: Files,
        made: RefCell<Vec<usize>>,
    }

    impl Evenings {
        fn run(&self, published: &[usize], by: &Recipe) -> Result<Vec<Row>, String> {
            let features = |on: Date, _: &Path| {
                let at = (0..9).find(|at| day(*at) == on).unwrap();
                let stocks: Vec<usize> = (1..self.made.borrow().len() + 4).collect();
                self.files.features(at, &stocks, |n| n as f64);
                self.made.borrow_mut().push(at);
                Ok(())
            };
            let others = self.files.0.join("theirs");
            catch_up(&days(published), &self.files.archive(), by, &others, features).map_err(|fault| fault.to_string())
        }
    }

    #[test]
    fn a_day_that_came_late_or_was_cut_short_is_passed_over() {
        let evenings = Evenings {
            files: Files::new(0),
            made: RefCell::default(),
        };
        let (files, archive) = (&evenings.files, evenings.files.archive());
        let first = recipe(&[("first", FORMULA)]);
        other(files, 1, r#"{"S1": 0.1, "S2": 0.3, "S3": 0.2}"#);
        assert!(evenings.run(&[1], &first).is_err());
        archive.score(&first, day(0)).unwrap();
        assert!(evenings.run(&[0], &first).unwrap_err().contains("nothing is published"));

        // Day 3 isn't published yet. What day 4 left is gone on the next evening, also if day 4 isn't published then.
        let missing = |published: &[usize]| evenings.run(published, &first).unwrap_err().contains("lacks a file");
        assert!(missing(&[0, 1, 2, 4]) && missing(&[0, 1, 2, 5]));
        assert_eq!(archive.scored(&first).unwrap(), days(&[0, 1, 2]));
        let rows = evenings.run(&[0, 1, 2, 3, 4], &first).unwrap();
        assert_eq!(*evenings.made.borrow(), [1, 2, 4, 5, 3, 4]);
        let stocks: Vec<(Date, usize)> = rows.iter().map(|row| (row.day, row.stocks)).collect();
        assert_eq!(stocks, [(day(4), 8), (day(3), 7), (day(2), 4), (day(1), 3)]);
        assert!(!files.0.join("features").join(format!("{}.parquet", day(5))).exists());

        // Nothing to do. Only a day that was made says how long it took.
        let again = evenings.run(&[1, 2, 3, 4], &first).unwrap();
        assert_eq!(evenings.made.borrow().len(), 6);
        assert!(rows[0].ms.is_some() && rows[2].ms.is_none() && again[0].ms.is_none());

        // The same name, another recipe.
        let changed = recipe(&[("first", &FORMULA.replace("2.0", "3.0"))]);
        assert!(
            evenings
                .run(&[1, 2, 3, 4, 5], &changed)
                .unwrap_err()
                .contains("another recipe")
        );
        assert_eq!(evenings.made.borrow().len(), 6);
    }

    #[test]
    fn an_evening_clears_or_goes_on_with_an_archive_that_is_not_its_own_or_not_whole() {
        let evenings = Evenings {
            files: Files::new(0),
            made: RefCell::default(),
        };
        let (files, archive) = (&evenings.files, evenings.files.archive());
        let first = recipe(&[("first", FORMULA)]);
        other(files, 1, r#"{"S1": 0.1, "S2": 0.3, "S3": 0.2}"#);
        archive.score(&first, day(0)).unwrap();
        // Another recipe's day.
        files.features(1, &[1, 2, 3], |n| n as f64);
        archive.score(&recipe(&[("other", FORMULA)]), day(1)).unwrap();
        let fault = || evenings.run(&[1, 2, 3], &first).unwrap_err();
        assert!(fault().contains("doesn't learn from"));
        assert!(archive.features_of(day(1)).exists());
        fs::remove_dir_all(files.0.join("scores/other")).unwrap();
        assert_eq!(evenings.run(&[1, 2, 3], &first).unwrap().len(), 3);

        // A day in the middle lacks a file, and the newest is there.
        for file in [archive.features_of(day(2)), archive.scores_of(&first, day(2))] {
            let kept = files.0.join("kept");
            fs::rename(&file, &kept).unwrap();
            assert!(fault().contains("lacks a file"));
            fs::rename(&kept, &file).unwrap();
        }
        let (folder, elsewhere) = (files.0.join("features"), files.0.join("elsewhere"));
        fs::rename(&folder, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &folder).unwrap();
        assert!(fault().contains("link"));
    }

    #[test]
    fn an_evening_says_all_is_well_without_a_comparison() {
        let evenings = Evenings {
            files: Files::new(0),
            made: RefCell::default(),
        };
        let first = recipe(&[("first", FORMULA)]);
        evenings.files.archive().score(&first, day(0)).unwrap();
        let run = || evenings.run(&[1, 2], &first);
        assert!(run().unwrap_err().contains("no scores of the newest days"));
        other(&evenings.files, 1, r#"{"S1": 0.1, "S2": 0.3, "S3": 0.2, "S4": 9.0}"#);
        let rows = run().unwrap();
        assert_eq!((rows[0].alike, rows[0].stocks_in_both), (None, None));
        assert_eq!((rows[1].alike, rows[1].stocks_in_both), (Some(0.5), Some(3)));
        other(&evenings.files, 2, r#"{"S1": 0.1, "S2": 0.1, "S3": 0.1}"#);
        assert!(run().unwrap_err().contains("can't be compared"));
    }
}
