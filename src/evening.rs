//! What an evening adds to the archive: the features and scores of each day that ne-data has published since the archive's
//! first scores. Then it says how alike these scores and those of another engine rank the stocks.
//!
//! `days/DAY.json` in the archive says what came of a day. It is written last, so a day without it isn't done, and the next
//! evening does it again: what is there already must come out the same.

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::Instant,
};

use serde::{Deserialize, Serialize};
use tracing::info;

use crate::{
    Fault,
    broker::journal,
    calendar::Date,
    learn::{self, Archive},
    model, ranked,
    recipe::Recipe,
};

/// So many days are in the record of an evening, so one that is made up for later is still seen.
const SHOWN: usize = 10;

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Done {
    day: Date,
    stocks: usize,
    /// How many rows the model learned from.
    rows_learned: usize,
    ms: u64,
}

/// A day in the record of an evening.
#[derive(Debug, PartialEq, Serialize)]
pub struct Row {
    #[serde(flatten)]
    done: Done,
    /// The rank correlation with the other engine's scores, once it has some for the day. 1 is the same order.
    alike: Option<f64>,
    /// Over so many stocks, those that both have.
    stocks_in_both: Option<usize>,
}

fn unusable(fault: &io::Error) -> Fault {
    Fault::Input(format!("the evening's files can't be used: {:?}", fault.kind()))
}

fn there(file: &Path) -> Result<bool, Fault> {
    file.try_exists().map_err(|fault| unusable(&fault))
}

fn done_of(archive: &Archive, day: Date) -> PathBuf {
    archive.folder.join("days").join(format!("{day}.json"))
}

/// Does each of these published days that isn't done yet, the oldest first. `features` writes a day's features to a file. If
/// a trading day is missing between them, its successors can't be scored, and that is a fault.
pub fn catch_up(
    published: &BTreeSet<Date>,
    archive: &Archive,
    recipe: &Recipe,
    features: impl Fn(Date, &Path) -> Result<(), Fault>,
) -> Result<(), Fault> {
    // The past before it came from elsewhere.
    let first = archive.scored(recipe)?.first().copied();
    let first = first.ok_or_else(|| Fault::Input("the archive has no scores to go on from".into()))?;
    if published.range(first..).next().is_none() {
        return Err(Fault::Input(
            "nothing is published since the archive's first scores".into(),
        ));
    }
    for day in published.range(first..) {
        let (start, file) = (Instant::now(), done_of(archive, *day));
        if there(&file)? {
            continue;
        }
        let of_day = archive.features_of(*day);
        if !there(&of_day)? {
            features(*day, &of_day)?;
        }
        // The last one is the recipe itself.
        let mut last = None;
        for (name, stocks, rows_learned) in archive.score(recipe, *day)? {
            info!(%day, name, stocks, rows_learned, "scored");
            last = Some((stocks, rows_learned));
        }
        let (stocks, rows_learned) = last.ok_or_else(|| Fault::Input("a day has no scores".into()))?;
        let done = Done {
            day: *day,
            stocks,
            rows_learned,
            ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        fs::create_dir_all(archive.folder.join("days")).map_err(|fault| unusable(&fault))?;
        model::save(&file, &serde_json::to_vec(&done)?)?;
    }
    Ok(())
}

/// The newest days that are done. `others` has the other engine's scores, a file `DAY.json` for each day. They may come later
/// than ours, but if there are none for any of these days, or they can't be compared, that is a fault.
pub fn record(archive: &Archive, recipe: &Recipe, others: &Path) -> Result<Vec<Row>, Fault> {
    let days = learn::files(&archive.folder.join("days"), ".json")?;
    let mut rows = Vec::new();
    for day in days.into_iter().rev().take(SHOWN) {
        let text = fs::read(done_of(archive, day)).map_err(|fault| unusable(&fault))?;
        let done: Option<Done> = journal::whole(&text);
        let done = done.filter(|done| done.day == day);
        let done = done.ok_or_else(|| Fault::Input(format!("the archive doesn't say what came of {day}")))?;
        let theirs = others.join(format!("{day}.json"));
        let (mut alike, mut stocks_in_both) = (None, None);
        if there(&theirs)? {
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
            done,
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
        // The days 0 and 1 are the past, and day 1 has the first scores.
        let files = Files::new(1);
        let (archive, recipe) = (files.archive(), recipe(&[(NAME, FORMULA)]));
        let made = RefCell::new(Vec::new());
        let features = |on: Date, _: &Path| {
            let at = (0..9).find(|at| day(*at) == on).unwrap();
            files.features(at, &[1, 2, 3], |n| n as f64);
            made.borrow_mut().push(at);
            Ok(())
        };
        let catch_up = |of: &[usize]| catch_up(&days(of), &archive, &recipe, features);
        assert!(catch_up(&[1]).is_err());
        archive.score(&recipe, day(1)).unwrap();
        assert!(catch_up(&[]).is_err() && catch_up(&[0]).is_err());

        // Day 3 isn't published yet, so day 4 can't be scored.
        assert!(
            catch_up(&[0, 1, 2, 4])
                .unwrap_err()
                .to_string()
                .contains("lacks a file")
        );
        assert_eq!(learn::files(&files.0.join("days"), ".json").unwrap(), days(&[1, 2]));
        fs::remove_file(files.0.join("features").join(format!("{}.parquet", day(4)))).unwrap();
        catch_up(&[0, 1, 2, 3, 4]).unwrap();
        assert_eq!(
            learn::files(&files.0.join("days"), ".json").unwrap(),
            days(&[1, 2, 3, 4])
        );
        assert_eq!(*made.borrow(), [2, 4, 3, 4]);

        // The run ended before it said that day 4 is done. Its scores are there and stay.
        fs::remove_file(done_of(&archive, day(4))).unwrap();
        catch_up(&[1, 2, 3, 4]).unwrap();
        assert!(done_of(&archive, day(4)).exists() && made.borrow().len() == 4);
    }

    #[test]
    fn an_evening_says_all_is_well_without_a_comparison() {
        let files = Files::new(3);
        let (archive, recipe) = (files.archive(), recipe(&[(NAME, FORMULA)]));
        archive.score(&recipe, day(1)).unwrap();
        catch_up(&days(&[1, 2, 3]), &archive, &recipe, |_, _| unreachable!()).unwrap();
        let theirs = files.0.join("theirs");
        fs::create_dir(&theirs).unwrap();
        let record = || record(&archive, &recipe, &theirs);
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
        let of = |row: &Row| (row.done.day, row.done.stocks, row.alike, row.stocks_in_both);
        assert_eq!(of(&rows[0]), (day(3), 3, None, None));
        assert_eq!(of(&rows[1]), (day(2), 3, Some(0.5), Some(3)));
        assert_eq!(rows.len(), 3);
        assert_eq!(serde_json::to_value(&rows[1]).unwrap()["day"], day(2).to_string());

        other(3, r#"{"S1": 0.1, "S2": 0.1, "S3": 0.1}"#);
        assert!(record().is_err());
        fs::remove_file(theirs.join(format!("{}.json", day(3)))).unwrap();
        fs::copy(done_of(&archive, day(1)), done_of(&archive, day(2))).ok();
        assert!(record().is_err());
    }
}
