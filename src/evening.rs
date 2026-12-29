//! What an evening adds to the archive: the features and scores of each day that ne-data has published and that isn't done.
//! Then it says how alike these scores and those of another engine rank the stocks.
//!
//! `days/DAY.json` in the archive says what came of a day. It is written last, so a day without it isn't done, and is made
//! anew from what is published then. A day that is done stays as it is. An archive is for one recipe and those it learns from.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    ops::Bound,
    path::{Path, PathBuf},
    time::Instant,
};

use serde::{Deserialize, Serialize};
use tracing::info;

use crate::{
    Fault, alone,
    broker::journal,
    calendar::Date,
    learn::{self, Archive},
    model, ranked,
    recipe::Recipe,
};

/// So many days are in a record, so one that is made up for later is still seen.
pub(crate) const SHOWN: usize = 10;

/// What came of a day.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Came {
    stocks: usize,
    /// How many rows the model learned from.
    rows_learned: usize,
    ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Done {
    day: Date,
    /// All that the recipe says, as in the scores.
    recipe: String,
    came: Came,
}

/// A day in the record of an evening.
#[derive(Debug, PartialEq, Serialize)]
pub struct Row {
    day: Date,
    #[serde(flatten)]
    came: Came,
    /// The rank correlation with the other engine's scores, once it has some for the day. 1 is the same order.
    alike: Option<f64>,
    /// Over so many stocks, those that both have.
    stocks_in_both: Option<usize>,
}

fn unusable(fault: &io::Error) -> Fault {
    Fault::Input(format!("the evening's files can't be used: {:?}", fault.kind()))
}

fn done_of(archive: &Archive, day: Date) -> PathBuf {
    archive.folder.join("days").join(format!("{day}.json"))
}

/// Removes a file that a run before may have left.
pub fn clear(file: &Path) -> Result<(), Fault> {
    match fs::remove_file(file) {
        Err(fault) if fault.kind() != io::ErrorKind::NotFound => Err(unusable(&fault)),
        _ => Ok(()),
    }
}

/// The days that are done, each looked at, because one that only seems done would never be made.
pub(crate) fn done(archive: &Archive, recipe: &Recipe) -> Result<BTreeMap<Date, Came>, Fault> {
    let mut all = BTreeMap::new();
    for day in learn::files(&archive.folder.join("days"), ".json")? {
        let text = fs::read(done_of(archive, day)).map_err(|fault| unusable(&fault))?;
        let done: Option<Done> = journal::whole(&text);
        let done = done.filter(|done| done.day == day && done.recipe == recipe.said);
        let done = done.ok_or_else(|| {
            Fault::Input(format!(
                "the archive doesn't say what came of {day}, or it is of another recipe"
            ))
        })?;
        all.insert(day, done.came);
    }
    Ok(all)
}

/// Does each of these published days that isn't done yet, the oldest first, and gives all that are done. The first day that
/// the recipe has scored ends the past, which came from elsewhere. `features` writes a day's features to a file. If a trading day is missing between them, its successors can't be scored, and that is a fault.
pub fn catch_up(
    published: &BTreeSet<Date>,
    archive: &Archive,
    recipe: &Recipe,
    features: impl Fn(Date, &Path) -> Result<(), Fault>,
) -> Result<BTreeMap<Date, Came>, Fault> {
    let _alone = alone(&archive.folder)?;
    let mut all = done(archive, recipe)?;
    let past = archive.scored(recipe)?.first().copied();
    let past = past.ok_or_else(|| Fault::Input("the archive has no scores to go on from".into()))?;
    let days = published.range((Bound::Excluded(past), Bound::Unbounded));
    for day in days.filter(|day| !all.contains_key(day)).collect::<Vec<_>>() {
        let start = Instant::now();
        // From a run that was cut short. The day may have been published again since.
        for file in archive.files_of(recipe, *day) {
            clear(&file)?;
        }
        features(*day, &archive.features_of(*day))?;
        // The last one is the recipe itself.
        let mut last = None;
        for (name, stocks, rows_learned) in archive.score_alone(recipe, *day)? {
            info!(%day, name, stocks, rows_learned, "scored");
            last = Some((stocks, rows_learned));
        }
        let (stocks, rows_learned) = last.ok_or_else(|| Fault::Input("a day has no scores".into()))?;
        let came = Came {
            stocks,
            rows_learned,
            ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        let done = Done {
            day: *day,
            recipe: recipe.said.clone(),
            came: came.clone(),
        };
        fs::create_dir_all(archive.folder.join("days")).map_err(|fault| unusable(&fault))?;
        model::save(&done_of(archive, *day), &serde_json::to_vec(&done)?)?;
        all.insert(*day, came);
    }
    if all.is_empty() {
        return Err(Fault::Input("nothing is published after the archive's past".into()));
    }
    Ok(all)
}

/// The newest of the days that are done. `others` has the other engine's scores, a file `DAY.json` for each day. They may
/// come later than ours, but if there are none for any of these days, or they can't be compared, that is a fault.
pub fn record(
    done: BTreeMap<Date, Came>,
    archive: &Archive,
    recipe: &Recipe,
    others: &Path,
) -> Result<Vec<Row>, Fault> {
    let mut rows = Vec::new();
    for (day, came) in done.into_iter().rev().take(SHOWN) {
        let theirs = others.join(format!("{day}.json"));
        let (mut alike, mut stocks_in_both) = (None, None);
        if theirs.try_exists().map_err(|fault| unusable(&fault))? {
            let (ours, theirs) = (
                archive.scores(recipe, day)?.alpha,
                model::read_scores(&theirs, &day.to_string())?.alpha,
            );
            alike = ranked::agreement(&ours, &theirs)?;
            if alike.is_none() {
                return Err(Fault::Input(format!("the two scores of {day} can't be compared")));
            }
            stocks_in_both = Some(ours.keys().filter(|name| theirs.contains_key(*name)).count());
        }
        rows.push(Row {
            day,
            came,
            alike,
            stocks_in_both,
        });
    }
    if rows.iter().all(|row| row.alike.is_none()) {
        return Err(Fault::Input("the other engine has no scores of the newest days".into()));
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::learn::tests::{FORMULA, Files, day, recipe};

    const NAME: &str = "first";

    fn days(of: &[usize]) -> BTreeSet<Date> {
        of.iter().map(|at| day(*at)).collect()
    }

    #[test]
    fn a_day_that_came_late_or_was_cut_short_is_passed_over() {
        // Day 0 is the past.
        let files = Files::new(0);
        let (archive, first) = (files.archive(), recipe(&[(NAME, FORMULA)]));
        let made = RefCell::new(Vec::new());
        let features = |on: Date, _: &Path| {
            let at = (0..9).find(|at| day(*at) == on).unwrap();
            // Each time as many stocks as days were made.
            let stocks: Vec<usize> = (1..made.borrow().len() + 2).collect();
            files.features(at, &stocks, |n| n as f64);
            made.borrow_mut().push(at);
            Ok(())
        };
        let catch_up = |of: &[usize]| catch_up(&days(of), &archive, &first, features);
        let listed = || learn::files(&files.0.join("days"), ".json").unwrap();
        assert!(catch_up(&[1]).is_err());
        archive.score(&first, day(0)).unwrap();
        assert!(catch_up(&[0]).is_err());

        // Day 3 isn't published yet, so day 4 can't be scored.
        let missing = catch_up(&[0, 1, 2, 4]).unwrap_err().to_string();
        assert!(missing.contains("lacks a file"));
        assert_eq!(listed(), days(&[1, 2]));
        let all = catch_up(&[0, 1, 2, 3, 4]).unwrap();
        assert_eq!(listed(), days(&[1, 2, 3, 4]));
        assert_eq!(*made.borrow(), [1, 2, 4, 3, 4]);
        let stocks: Vec<usize> = all.values().map(|came| came.stocks).collect();
        assert_eq!(stocks, [1, 2, 4, 5]);

        // The run ended before it said that day 4 is done, and the day has been published again since.
        fs::remove_file(done_of(&archive, day(4))).unwrap();
        assert_eq!(catch_up(&[1, 2, 3, 4]).unwrap()[&day(4)].stocks, 6);
        assert_eq!(archive.scores(&first, day(4)).unwrap().alpha.len(), 6);
        assert_eq!(made.borrow().len(), 6);

        // What only seems done, and what another recipe did.
        let other = recipe(&[("other", FORMULA)]);
        archive.score(&other, day(0)).unwrap();
        assert!(super::catch_up(&days(&[1, 2, 3, 4]), &archive, &other, features).is_err());
        fs::copy(done_of(&archive, day(2)), done_of(&archive, day(1))).unwrap();
        assert!(catch_up(&[1, 2, 3, 4]).is_err());
    }

    #[test]
    fn an_evening_says_all_is_well_without_a_comparison() {
        let files = Files::new(0);
        let (archive, recipe) = (files.archive(), recipe(&[(NAME, FORMULA)]));
        let features = |on: Date, _: &Path| {
            let at = (0..9).find(|at| day(*at) == on).unwrap();
            files.features(at, &[1, 2, 3], |n| n as f64);
            Ok(())
        };
        archive.score(&recipe, day(0)).unwrap();
        let done = catch_up(&days(&[1, 2, 3]), &archive, &recipe, features).unwrap();
        let theirs = files.0.join("theirs");
        fs::create_dir(&theirs).unwrap();
        let record = || record(done.clone(), &archive, &recipe, &theirs);
        assert!(record().is_err());

        // The size is what the recipe ranks by, and S4 is only here.
        let other = |at: usize, alpha: &str| {
            let text = format!(
                r#"{{"schema_version": "arm_predictions.v1", "trading_day": "{}", "predicted_alpha": {alpha}, "more": 1}}"#,
                day(at)
            );
            fs::write(theirs.join(format!("{}.json", day(at))), text).unwrap();
        };
        other(2, r#"{"S1": 0.1, "S2": 0.3, "S3": 0.2, "S4": 9.0}"#);
        let rows = record().unwrap();
        let of = |row: &Row| (row.day, row.came.stocks, row.alike, row.stocks_in_both);
        assert_eq!(of(&rows[0]), (day(3), 3, None, None));
        assert_eq!(of(&rows[1]), (day(2), 3, Some(0.5), Some(3)));
        assert_eq!(rows.len(), 3);
        let row = serde_json::to_value(&rows[1]).unwrap();
        assert!(row["day"] == day(2).to_string() && row["stocks"] == 3);

        other(3, r#"{"S1": 0.1, "S2": 0.1, "S3": 0.1}"#);
        assert!(record().is_err());
    }
}
