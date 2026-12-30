//! The new engine's evening: makes the features and scores of each published day that the archive lacks.
//!
//! The scores by the last recipe are written last of all that a day needs, so a day that has them is done. Nothing in the
//! archive is ever taken away or replaced: what a run that was cut short has left is made again and must be the same.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
    time::Instant,
};

use tracing::{info, warn};

use crate::{
    Fault, alone,
    calendar::Date,
    gaps::{self, Worse},
    learn::Archive,
    model, ranked,
    recipe::Recipe,
};

/// So many days are in what a run says, so one that was made up for later is still seen.
pub(crate) const SHOWN: usize = 10;

/// An input that lacks its value for so many more of the stocks than the day before is worth a look. In more than 500 days
/// of the past none ever lacked it for 0.6% more.
const MORE_GAPS: f64 = 0.02;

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

/// The inputs of the model that broke since the day before.
#[derive(Debug, PartialEq)]
struct Broken {
    worse: Vec<Worse>,
    /// With one value for all stocks.
    stuck: Vec<String>,
}

/// Makes each published day that isn't done, the oldest first, and logs what the archive has of the newest days.
/// `published` lists the days, and `features` makes the file with those of a day.
///
/// The past ends with the first day that the recipe has scored. It is a fault if nothing is published after it, or if the
/// other engine, whose scores are in `others`, has none of the newest days to compare with.
pub fn evening(
    published: impl Fn() -> Result<BTreeSet<Date>, Fault>,
    archive: &Archive,
    recipe: &Recipe,
    others: &Path,
    features: impl Fn(Date) -> Result<Vec<u8>, Fault>,
) -> Result<(), Fault> {
    // Until the last line is said, nobody else changes what it is about.
    let _alone = alone(&archive.folder)?;
    let rows = catch_up(&published()?, archive, recipe, others, features);
    // An input that broke may be why the evening failed, so it is said in any case.
    let broken = broken(archive, recipe);
    for (day, Broken { worse, stuck }) in broken.iter().flatten() {
        for Worse { column, before, today } in worse {
            warn!(%day, column, before, today, "an input has more gaps than the day before");
        }
        for column in stuck {
            warn!(%day, column, "an input has one value for all stocks");
        }
    }
    let (rows, broken) = (rows?, broken?);
    for row in rows {
        let broken = broken.get(&row.day);
        info!(
            day = %row.day,
            stocks = row.stocks,
            alike = row.alike,
            stocks_in_both = row.stocks_in_both,
            rows_learned = row.rows_learned,
            ms = row.ms,
            more_gaps = broken.map(|of| of.worse.len()),
            stuck = broken.map(|of| of.stuck.len()),
            "in the archive"
        );
    }
    Ok(())
}

/// Which inputs broke on each of the newest days that have features. It is read from the archive, so it is the same whenever
/// a day was made, and also of one that couldn't be scored.
fn broken(archive: &Archive, recipe: &Recipe) -> Result<BTreeMap<Date, Broken>, Fault> {
    let days: Vec<Date> = archive.featured()?.into_iter().rev().take(SHOWN + 1).collect();
    let mut all = BTreeMap::new();
    for [day, before] in days.array_windows() {
        let (before, today) = (archive.inputs(recipe, *before)?, archive.inputs(recipe, *day)?);
        let worse = gaps::worse(&gaps::of(&before)?, &gaps::of(&today)?, MORE_GAPS)?;
        let stuck = gaps::stuck(&before, &today);
        all.insert(*day, Broken { worse, stuck });
    }
    Ok(all)
}

fn catch_up(
    published: &BTreeSet<Date>,
    archive: &Archive,
    recipe: &Recipe,
    others: &Path,
    features: impl Fn(Date) -> Result<Vec<u8>, Fault>,
) -> Result<Vec<Row>, Fault> {
    let mut scores = archive.whole(recipe)?;
    let (past, last) = match (scores.keys().next(), scores.keys().next_back()) {
        (Some(past), Some(last)) => (*past, *last),
        _ => return Err(Fault::Input("the archive has no scores to go on from".into())),
    };
    // The next day would learn from features that nobody can make again.
    let begun = archive.featured()?;
    if let Some(day) = begun.range(last.next()..).find(|day| !published.contains(day)) {
        return Err(Fault::Input(format!(
            "the archive has features of {day}, which isn't published"
        )));
    }
    scores.retain(|day, _| *day > past && published.contains(day));
    let mut made = BTreeMap::new();
    for day in published.range(last.next()..) {
        let start = Instant::now();
        let (made_now, file) = (features(*day)?, archive.features_of(*day));
        if !begun.contains(day) {
            model::save(&file, &made_now)?;
        } else if fs::read(file).map_err(|fault| unusable(&fault))? != made_now {
            return Err(Fault::Input(format!("the archive has other features of {day} already")));
        }
        let mut learned = 0;
        for (name, stocks, rows_learned) in archive.score_alone(recipe, *day)? {
            info!(%day, name, stocks, rows_learned, "scored");
            learned = rows_learned;
        }
        scores.insert(*day, archive.scores(recipe, *day)?);
        let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        made.insert(*day, (learned, ms));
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
    Fault::Input(format!("a file can't be used: {:?}", fault.kind()))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::learn::tests::{FORMULA, Files, behind_first, day, recipe};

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

    /// Which days were made, in this order, with so many stocks.
    struct Evenings {
        files: Files,
        made: RefCell<Vec<usize>>,
        stocks: RefCell<usize>,
    }

    impl Evenings {
        fn new() -> (Self, Archive, Recipe) {
            let files = Files::new(0);
            let (archive, first) = (files.archive(), recipe(&[("first", FORMULA)]));
            (
                Self {
                    files,
                    made: RefCell::default(),
                    stocks: RefCell::new(3),
                },
                archive,
                first,
            )
        }

        fn run(&self, published: &[usize], by: &Recipe) -> Result<Vec<Row>, String> {
            let features = |on: Date| {
                let at = (0..9).find(|at| day(*at) == on).unwrap();
                let stocks: Vec<usize> = (1..=*self.stocks.borrow()).collect();
                self.made.borrow_mut().push(at);
                Ok(self.files.table(at, &stocks, |n| n as f64))
            };
            let (archive, others) = (self.files.archive(), self.files.0.join("theirs"));
            catch_up(&days(published), &archive, by, &others, features).map_err(|fault| fault.to_string())
        }
    }

    #[test]
    fn a_day_that_came_late_or_was_cut_short_is_passed_over() {
        let (evenings, archive, first) = Evenings::new();
        other(&evenings.files, 1, r#"{"S1": 0.1, "S2": 0.3, "S3": 0.2}"#);
        assert!(evenings.run(&[1], &first).unwrap_err().contains("no scores to go on"));
        archive.score(&first, day(0)).unwrap();
        assert!(evenings.run(&[0], &first).unwrap_err().contains("nothing is published"));

        // Day 3 isn't published yet. What is left of day 4 is made again, and must be the same.
        let fault = |published: &[usize]| evenings.run(published, &first).unwrap_err();
        assert!(fault(&[0, 1, 2, 4]).contains("lacks a file"));
        assert_eq!(archive.scored(&first).unwrap(), days(&[0, 1, 2]));
        assert!(fault(&[0, 1, 2, 5]).contains("isn't published"));
        evenings.stocks.replace(4);
        assert!(fault(&[0, 1, 2, 3, 4]).contains("other features"));
        fs::remove_file(archive.features_of(day(4))).unwrap();
        let rows = evenings.run(&[0, 1, 2, 3, 4], &first).unwrap();
        assert_eq!(*evenings.made.borrow(), [1, 2, 4, 3, 4, 4]);
        let stocks: Vec<(Date, usize)> = rows.iter().map(|row| (row.day, row.stocks)).collect();
        assert_eq!(stocks, [(day(4), 4), (day(3), 4), (day(2), 3), (day(1), 3)]);

        // Without the last scores the day isn't done.
        fs::remove_file(archive.scores_of(&first, day(4))).unwrap();
        let again = evenings.run(&[1, 2, 3, 4], &first).unwrap();
        assert!(again[0].ms.is_some() && again[1].ms.is_none());
        let made = evenings.made.borrow().len();
        assert!(evenings.run(&[1, 2, 3, 4], &first).unwrap()[0].ms.is_none());
        assert_eq!(evenings.made.borrow().len(), made);
    }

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
        let looks = broken(&archive, &second)?;
        assert_eq!(looks.keys().copied().collect::<BTreeSet<_>>(), days(&[1, 2]));
        let worse = |of: &Broken| of.worse.iter().map(|of| of.column.clone()).collect::<BTreeSet<_>>();
        let (gap, still) = (&looks[&day(1)], &looks[&day(2)]);
        assert!(gap.stuck.is_empty() && worse(gap) == both.map(String::from).into());
        assert!(still.worse.is_empty() && still.stuck == both);
        // The evening failed before the first recipe scored the day.
        fs::remove_file(archive.scores_of(&second.others[0], day(2)))?;
        assert_eq!(
            worse(&broken(&archive, &second)?[&day(2)]),
            ["predictions[first]".to_string()].into()
        );
        Ok(())
    }

    #[test]
    fn an_evening_goes_on_from_an_archive_with_a_hole_or_of_another_recipe() {
        let (evenings, archive, first) = Evenings::new();
        archive.score(&first, day(0)).unwrap();
        other(&evenings.files, 1, r#"{"S1": 0.1, "S2": 0.3, "S3": 0.2}"#);
        evenings.run(&[1, 2], &first).unwrap();
        let changed = recipe(&[("first", &FORMULA.replace("2.0", "3.0"))]);
        assert!(
            evenings
                .run(&[1, 2, 3], &changed)
                .unwrap_err()
                .contains("another recipe")
        );
        for at in [0, 1, 2] {
            for file in [archive.features_of(day(at)), archive.scores_of(&first, day(at))] {
                // Without its first or last scores the archive is a shorter one, and whole.
                if at != 1 && file.extension().unwrap() == "json" {
                    continue;
                }
                let kept = evenings.files.0.join("kept");
                fs::rename(&file, &kept).unwrap();
                assert!(evenings.run(&[1, 2, 3], &first).unwrap_err().contains("lacks a file"));
                fs::rename(&kept, &file).unwrap();
            }
        }
        assert_eq!(*evenings.made.borrow(), [1, 2]);

        // The same holds for the scores that it learns from, also of the newest day.
        let evenings = Evenings::new().0;
        let (archive, second) = (
            evenings.files.archive(),
            recipe(&[("second", &behind_first()), ("first", FORMULA)]),
        );
        archive.score(&second, day(0)).unwrap();
        other(&evenings.files, 1, r#"{"S1": 0.1, "S2": 0.3, "S3": 0.2}"#);
        evenings.run(&[1], &second).unwrap();
        for at in [0, 1] {
            let file = archive.scores_of(&second.others[0], day(at));
            let kept = fs::read(&file).unwrap();
            fs::remove_file(&file).unwrap();
            assert!(evenings.run(&[1], &second).unwrap_err().contains("lacks a file"));
            fs::write(&file, kept).unwrap();
        }
    }

    #[test]
    fn an_evening_says_all_is_well_without_a_comparison() {
        let (evenings, archive, first) = Evenings::new();
        archive.score(&first, day(0)).unwrap();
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
