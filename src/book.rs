//! The new engine's own book: trades each day that is done in the archive in a dry run, and says how the newest of them ended.
//!
//! `book/DAY.json` in the archive is the file of a dry run, and the next day goes on from it. The book begins with cash alone
//! on the newest day, because it is to be compared with others from now on, not to make up a past.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use crate::{
    Fault, alone,
    calendar::Date,
    dry_run::{self, Ended},
    evening::{SHOWN, done},
    learn::{self, Archive},
    recipe::Recipe,
};

/// Trades each day that is done and later than the newest one in the book, the oldest first. `trade` gets the scores of the
/// day before, the day, the file of the day before if the book had begun, and the file for how the day ends. It is a
/// fault if no day could be traded so far.
pub fn catch_up(
    archive: &Archive,
    recipe: &Recipe,
    trade: impl Fn(&Path, Date, Option<&Path>, &Path) -> Result<(), Fault>,
) -> Result<Vec<Ended>, Fault> {
    let _alone = alone(&archive.folder)?;
    let folder = archive.folder.join("book");
    let of = |day: Date| folder.join(format!("{day}.json"));
    let days: Vec<Date> = done(archive, recipe)?.into_keys().collect();
    let pairs: Vec<(Date, Date)> = days.iter().copied().zip(days.iter().skip(1).copied()).collect();
    let mut last = learn::files(&folder, ".json")?.last().copied();
    let new = match last {
        Some(last) => pairs.partition_point(|(_, day)| *day <= last),
        None => pairs.len().saturating_sub(1),
    };
    for (before, day) in &pairs[new..] {
        fs::create_dir_all(&folder).map_err(|fault| learn::unusable(&fault))?;
        let ended: Option<PathBuf> = last.map(of);
        trade(&archive.scores_of(recipe, *before), *day, ended.as_deref(), &of(*day))?;
        last = Some(*day);
    }
    let all: BTreeSet<Date> = learn::files(&folder, ".json")?;
    if all.is_empty() {
        return Err(Fault::Input("the archive has no two days that are done".into()));
    }
    let newest = all.into_iter().rev().take(SHOWN);
    newest.map(|day| dry_run::ended(&of(day), day)).collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{
        dry_run::tests::end,
        evening,
        learn::tests::{FORMULA, Files, day, recipe},
    };

    #[test]
    fn the_book_skips_a_day_or_trades_one_twice() -> Result<(), Fault> {
        let files = Files::new(0);
        let (archive, recipe) = (files.archive(), recipe(&[("first", FORMULA)]));
        archive.score(&recipe, day(0))?;
        let score = |days: &[usize]| {
            let days = days.iter().map(|at| day(*at)).collect();
            let features = |on: Date, _: &Path| {
                let at = (0..9).find(|at| day(*at) == on).unwrap();
                files.features(at, &[1, 2, 3], |n| n as f64);
                Ok(())
            };
            evening::catch_up(&days, &archive, &recipe, features)
        };
        let traded = RefCell::new(Vec::new());
        let named = |path: &Path| path.strip_prefix(&files.0).unwrap().display().to_string();
        let trade = |scores: &Path, on: Date, last: Option<&Path>, out: &Path| {
            assert!(scores.exists() && named(out) == format!("book/{on}.json"));
            traded.borrow_mut().push((named(scores), on, last.map(named)));
            end(out, on)
        };
        let book = || catch_up(&archive, &recipe, trade);

        score(&[1])?;
        assert!(book().is_err());
        // It begins on the newest day.
        score(&[1, 2, 3])?;
        assert_eq!(book()?.len(), 1);
        score(&[1, 2, 3, 4, 5])?;
        let rows = book()?;
        assert_eq!(rows, book()?);
        let file = |at: usize| format!("book/{}.json", day(at));
        let scores = |at: usize| format!("scores/first/{}.json", day(at));
        assert_eq!(
            *traded.borrow(),
            [
                (scores(2), day(3), None),
                (scores(3), day(4), Some(file(3))),
                (scores(4), day(5), Some(file(4))),
            ]
        );
        let row = serde_json::to_value(&rows[0])?;
        assert!(rows.len() == 3 && row["day"] == day(5).to_string() && row["holdings"] == 2);
        assert!((row["worth"].as_f64().unwrap() - 1000.0).abs() < 20.0);
        Ok(())
    }
}
