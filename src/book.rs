//! The new engine's own book: trades scored days in a dry run, then reports recent closes and performance since inception.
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
    earned::{self, Day},
    evening::SHOWN,
    learn::{Archive, unusable},
    recipe::Recipe,
};

/// Trades each day that is scored and later than the newest one in the book, the oldest first, and logs how the newest days
/// of the book ended and what the whole book has earned. `trade` gets the scores of the day before, the day, the file
/// of the day before if the book had begun, and the file for how the day ends. It is a fault if the book doesn't end on
/// the newest day that is scored.
pub fn book(
    archive: &Archive,
    recipe: &Recipe,
    trade: impl Fn(&Path, Date, Option<&Path>, &Path) -> Result<(), Fault>,
) -> Result<(), Fault> {
    // Until the last line is said, nobody else changes what it is about.
    let _alone = alone(&archive.folder)?;
    let rows = catch_up(archive, recipe, trade)?;
    let earned = if rows.len() >= earned::MIN_DAYS {
        let days: Vec<Day> = rows
            .iter()
            .map(|row| Day {
                worth: row.worth,
                paid_in: 0.0,
                traded: row.bought + row.sold,
            })
            .collect();
        Some(earned::of(&days)?)
    } else {
        None
    };
    for row in rows.iter().rev().take(SHOWN) {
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
    if let Some(earned) = earned {
        info!(
            days = rows.len(),
            total = earned.total,
            yearly = earned.yearly,
            spread_yearly = earned.spread_yearly,
            // The JSON log says null when Sharpe is undefined.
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
    let traded = archive.traded()?;
    if traded.is_empty() || traded.last() != days.last() {
        return Err(Fault::Input(
            "the book doesn't end on the newest day that is scored".into(),
        ));
    }
    traded
        .into_iter()
        .map(|day| dry_run::ended(&of(day), day).map_err(|_| Fault::Input("a book close can't be read".into())))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, io, sync::Arc, thread};

    use serde_json::Value;

    use super::*;
    use crate::{
        dry_run::tests::end,
        learn::tests::{FORMULA, Files, day, recipe},
    };

    fn book_lines(days: usize) -> Result<Vec<Value>, Fault> {
        let files = Files::new(days);
        let (archive, recipe) = (files.archive(), recipe(&[("first", FORMULA)]));
        fs::create_dir(files.0.join("book"))?;
        for at in 0..=days {
            archive.score(&recipe, day(at))?;
            if at > 0 {
                // Only the oldest close is higher. None of the days shown accounts for the fall.
                let extra_cash = if at == 1 { 50.0 } else { 0.0 };
                end(&archive.book_of(day(at)), day(at), extra_cash)?;
            }
        }
        let (reader, writer) = io::pipe()?;
        let read = thread::spawn(move || io::read_to_string(reader));
        let log = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            .with_writer(Arc::new(writer))
            .finish();
        tracing::subscriber::with_default(log, || book(&archive, &recipe, |_, _, _, _| panic!("already traded")))?;
        let lines = read.join().unwrap()?;
        lines.lines().map(|line| Ok(serde_json::from_str(line)?)).collect()
    }

    #[test]
    fn the_book_so_far_counts_only_the_days_shown() -> Result<(), Fault> {
        let days = 12;
        let lines = book_lines(days)?;
        assert_eq!(lines.len(), 11);
        for (line, at) in lines[..10].iter().zip((1..=days).rev()) {
            assert_eq!(line["message"], "in the book");
            assert_eq!(line["day"], day(at).to_string());
        }
        let summary = &lines[10];
        assert_eq!(summary["message"], "the book so far");
        assert_eq!(summary["days"], days);
        for key in ["total", "yearly", "sharpe", "deepest_fall"] {
            assert!(summary[key].as_f64().unwrap() < 0.0);
        }
        for key in ["spread_yearly", "turnover_yearly"] {
            assert!(summary[key].as_f64().unwrap() > 0.0);
        }
        Ok(())
    }

    #[test]
    fn a_two_day_book_logs_performance_or_fails() -> Result<(), Fault> {
        let lines = book_lines(2)?;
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
            end(out, on, 0.0)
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
        let newest = rows.last().unwrap();
        assert!(rows.len() == 3 && newest.day == day(4) && newest.holdings == 2);
        assert!((newest.worth - 1000.0).abs() < 20.0);
        // Without a day in the middle, the book can't say what it earned.
        let middle = archive.book_of(day(3));
        fs::remove_file(&middle)?;
        assert!(book().is_err());
        end(&middle, day(3), 0.0)?;
        // The scores that the newest day of the book was to be traded by are gone.
        fs::remove_file(files.0.join(scores(4)))?;
        assert!(book().is_err());
        Ok(())
    }
}
