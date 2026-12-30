//! The new engine's own book: trades each day that is scored in the archive in a dry run, and reports what it earned.
//!
//! `book/DAY.json` in the archive is the file of a dry run, and the next day goes on from it. The book begins with cash alone
//! on the newest day, because it is to be compared with others from now on, not to make up a past.

use std::{
    fs,
    path::{Path, PathBuf},
};

use tracing::info;

use crate::{
    Fault, alone,
    calendar::Date,
    dry_run::{self, Ended},
    earned,
    evening::SHOWN,
    learn::{Archive, unusable},
    recipe::Recipe,
};

/// Trades each day that is scored and later than the newest one in the book, the oldest first, and logs how the newest days
/// of the book ended and what the whole book earned. `trade` gets the scores of the day before, the day,
/// the file of the day before if the book had begun, and the file for how the day ends. The book must cover every
/// scored day from its first trade on.
pub fn book(
    archive: &Archive,
    recipe: &Recipe,
    trade: impl Fn(&Path, Date, Option<&Path>, &Path) -> Result<(), Fault>,
) -> Result<(), Fault> {
    // Until the last line is said, nobody else changes what it is about.
    let _alone = alone(&archive.folder)?;
    let rows = catch_up(archive, recipe, trade)?;
    for row in rows.iter().take(SHOWN) {
        info!(
            day = %row.day,
            worth = row.worth,
            cash = row.cash,
            holdings = row.holdings,
            planned = row.planned,
            orders = row.orders,
            bought = row.bought,
            sold = row.sold,
            paid_out = row.paid_out,
            look = row.look,
            "in the book"
        );
    }
    if rows.len() >= earned::MIN_DAYS {
        let days: Vec<_> = rows
            .iter()
            .rev()
            .map(|row| earned::Day {
                worth: row.worth,
                paid_in: 0.0,
                traded: row.bought + row.sold,
            })
            .collect();
        let earned = earned::of(&days)?;
        info!(
            days = days.len(),
            total = earned.total,
            yearly = earned.yearly,
            spread_yearly = earned.spread_yearly,
            // The JSON logger writes an undefined ratio as null.
            sharpe = earned.sharpe.unwrap_or(f64::NAN),
            deepest_fall = earned.deepest_fall,
            turnover_yearly = earned.turnover_yearly,
            "the book so far"
        );
    }
    Ok(())
}

fn catch_up(
    archive: &Archive,
    recipe: &Recipe,
    trade: impl Fn(&Path, Date, Option<&Path>, &Path) -> Result<(), Fault>,
) -> Result<Vec<Ended>, Fault> {
    let of = |day: Date| archive.book_of(day);
    let days: Vec<Date> = archive.whole(recipe)?.into_keys().collect();
    let pairs: Vec<(Date, Date)> = days.iter().copied().zip(days.iter().skip(1).copied()).collect();
    let mut last = archive.traded()?.last().copied();
    let new = match last {
        Some(last) => pairs.partition_point(|(_, day)| *day <= last),
        None => pairs.len().saturating_sub(1),
    };
    for (before, day) in &pairs[new..] {
        let made = of(*day).parent().map_or(Ok(()), fs::create_dir_all);
        made.map_err(|fault| unusable(&fault))?;
        let ended: Option<PathBuf> = last.map(of);
        trade(&archive.scores_of(recipe, *before), *day, ended.as_deref(), &of(*day))?;
        last = Some(*day);
    }
    let traded: Vec<_> = archive.traded()?.into_iter().collect();
    if traded.is_empty() || !days.ends_with(&traded) {
        return Err(Fault::Input(
            "the book doesn't cover the newest scored days without a gap".into(),
        ));
    }
    traded
        .into_iter()
        .rev()
        .map(|day| dry_run::ended(&of(day), day))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{
        dry_run::tests::end,
        learn::tests::{FORMULA, Files, day, recipe},
    };

    fn report(count: usize) -> Result<Vec<serde_json::Value>, Fault> {
        let files = Files::new(count);
        let (archive, recipe) = (files.archive(), recipe(&[("first", FORMULA)]));
        for at in 0..=count {
            archive.score(&recipe, day(at))?;
        }
        fs::create_dir(files.0.join("book"))?;
        for at in 1..=count {
            end(&archive.book_of(day(at)), day(at))?;
        }
        let log = files.0.join("log");
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_writer(fs::File::create(&log)?)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            book(&archive, &recipe, |_, _, _, _| panic!("already traded"))
        })?;
        Ok(fs::read_to_string(log)?
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect())
    }

    #[test]
    fn earnings_count_only_the_ten_days_shown() -> Result<(), Fault> {
        let lines = report(12)?;
        assert_eq!(lines.len(), SHOWN + 1);
        for (at, line) in lines[..SHOWN].iter().enumerate() {
            assert_eq!(line["message"], "in the book");
            assert_eq!(line["day"], day(12 - at).to_string());
        }
        let summary = &lines[SHOWN];
        assert_eq!(summary["message"], "the book so far");
        assert_eq!(summary["days"], 12);
        assert!(summary.get("sharpe").unwrap().is_null());
        assert!(summary["turnover_yearly"].as_f64().unwrap() > 0.0);
        Ok(())
    }

    #[test]
    fn two_days_fail_or_report_earnings() -> Result<(), Fault> {
        let lines = report(2)?;
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line["message"] == "in the book"));
        Ok(())
    }

    #[test]
    fn the_book_skips_a_day_or_trades_one_twice() -> Result<(), Fault> {
        let files = Files::new(0);
        let (archive, recipe) = (files.archive(), recipe(&[("first", FORMULA)]));
        let score = |days: &[usize]| -> Result<(), Fault> {
            for at in days {
                files.features(*at, &[1, 2, 3], |n| n as f64);
                archive.score(&recipe, day(*at))?;
            }
            Ok(())
        };
        let traded = RefCell::new(Vec::new());
        let named = |path: &Path| path.strip_prefix(&files.0).unwrap().display().to_string();
        let trade = |scores: &Path, on: Date, last: Option<&Path>, out: &Path| {
            assert!(scores.exists() && named(out) == format!("book/{on}.json"));
            traded.borrow_mut().push((named(scores), on, last.map(named)));
            end(out, on)
        };
        let book = || catch_up(&archive, &recipe, trade);

        score(&[0])?;
        assert!(book().is_err());
        // It begins on the newest day.
        score(&[1, 2])?;
        assert_eq!(book()?.len(), 1);
        score(&[3, 4])?;
        let rows = book()?;
        assert_eq!(rows, book()?);
        let file = |at: usize| format!("book/{}.json", day(at));
        let scores = |at: usize| format!("scores/first/{}.json", day(at));
        assert_eq!(
            *traded.borrow(),
            [
                (scores(1), day(2), None),
                (scores(2), day(3), Some(file(2))),
                (scores(3), day(4), Some(file(3))),
            ]
        );
        assert!(rows.len() == 3 && rows[0].day == day(4) && rows[0].holdings == 2);
        assert!((rows[0].worth - 1000.0).abs() < 20.0);
        fs::remove_file(archive.book_of(day(3)))?;
        assert!(book().is_err());
        end(&archive.book_of(day(3)), day(3))?;
        // The scores that the newest day of the book was to be traded by are gone.
        fs::remove_file(files.0.join(scores(4)))?;
        assert!(book().is_err());
        Ok(())
    }
}
