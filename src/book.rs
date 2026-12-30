//! The new engine's own book: trades each day that is scored in the archive in a dry run, and says how the book has done.
//!
//! `book/DAY.json` in the archive is the file of a dry run, and the next day goes on from it. The book begins with cash alone
//! on the newest day, because it is to be compared with others from now on, not to make up a past.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use tracing::info;

use crate::{
    Fault, alone, beside,
    calendar::Date,
    collected::Known,
    dry_run::{self, Ended},
    earned,
    evening::SHOWN,
    exposure::{self, Exposure},
    features::Bar,
    learn::{Archive, unusable},
    lineup::{names, returns},
    morning::CASH,
    orders::{ByName, is_price},
    recipe::Recipe,
    risk::Risk,
    why::{self, Most, Stock},
};

/// Of so many stocks each that gained and that lost the most it is said how much.
const NAMED: usize = 5;

/// Trades each day that is scored and later than the newest one in the book, the oldest first, and logs how the newest days
/// of the book ended. If it has enough closes, it then says what the book earned since it began, and how that compares with
/// `benchmark`. Then come the stocks that made most of it, and how the book is spread. `known` says what the end of a day
/// knew of the stocks. `trade` gets the scores of the day before,
/// the day, the file of the day before if the book had begun, and the file for how the day ends. It is a fault if the book
/// doesn't end on the newest day that is scored.
pub fn book(
    archive: &Archive,
    recipe: &Recipe,
    benchmark: &str,
    trade: impl Fn(&Path, Date, Option<&Path>, &Path) -> Result<(), Fault>,
    known: impl FnOnce(Date) -> Result<Known, Fault>,
) -> Result<(), Fault> {
    // Until the last line is said, nobody else changes what it is about.
    let _alone = alone(&archive.folder)?;
    let rows = catch_up(archive, recipe, trade)?;
    let known = known(rows[rows.len() - 1].day)?;
    let so_far = if rows.len() >= earned::MIN_DAYS {
        let days: Vec<_> = rows
            .iter()
            .map(|row| earned::Day {
                worth: row.worth,
                paid_in: 0.0,
                traded: row.bought + row.sold,
            })
            .collect();
        let earned = earned::of(&days)?;
        let pairs = pairs(&rows, &earned.returns, &closes(&known.bars, benchmark)?);
        let beside = beside::market(&pairs)?;
        Some((earned, pairs, beside))
    } else {
        None
    };
    // Since the book began, and on the newest day if there is one before it.
    let mut made = vec![(rows[0].day, most(&rows, 0)?)];
    if let newest @ 1.. = rows.len() - 1 {
        made.push((rows[newest].day, most(&rows, newest)?));
    }
    let newest = &rows[rows.len() - 1];
    let scores = archive.scores(recipe, newest.day)?.alpha;
    let spread = spread(newest, &known, &scores, benchmark)?;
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
    if let Some((earned, pairs, beside)) = so_far {
        info!(
            days = rows.len(),
            total = earned.total,
            yearly = earned.yearly,
            spread_yearly = earned.spread_yearly,
            // The JSON logger writes NaN as null, rather than omitting an undefined Sharpe ratio.
            sharpe = earned.sharpe.unwrap_or(f64::NAN),
            deepest_fall = earned.deepest_fall,
            turnover_yearly = earned.turnover_yearly,
            "the book so far"
        );
        let market = pairs.iter().map(|(_, market)| 1.0 + market).reduce(|all, of| all * of);
        // A number that isn't known is null.
        let known = |number: Option<f64>| number.unwrap_or(f64::NAN);
        info!(
            days = pairs.len(),
            market_total = known(market.map(|all| all - 1.0)),
            beta = known(beside.beta),
            alpha = known(beside.alpha),
            alpha_error = known(beside.alpha_error),
            alpha_yearly = known(beside.alpha_yearly),
            correlation = known(beside.correlation),
            apart_yearly = known(beside.apart_yearly),
            "beside the market"
        );
    }
    for (since, most) in made {
        for (stock, dollars) in most.best.iter().chain(&most.worst) {
            info!(%since, stock, dollars, "made by a stock");
        }
        info!(%since, dollars = most.rest, "made by all others");
    }
    for (sector, weight) in &spread.sectors {
        info!(sector, weight, "in a sector");
    }
    info!(
        invested = spread.invested,
        largest = spread.largest,
        effective = spread.effective,
        swing_yearly = spread.swing_yearly,
        "how the book is spread"
    );
    Ok(())
}

/// What a stock closed at on each day that has a price of it.
fn closes(bars: &[Bar], ticker: &str) -> Result<BTreeMap<Date, f64>, Fault> {
    let bars = bars.iter().filter(|bar| bar.ticker == ticker && is_price(bar.close));
    bars.map(|bar| Ok((Date::parse(&bar.day)?, bar.close))).collect()
}

/// How what is held at the end of the day is spread, as parts of the book's worth. The covariance is the one that the next
/// orders go by, so it is estimated from all that is scored or held, as they do it.
fn spread(row: &Ended, known: &Known, scores: &ByName<f64>, benchmark: &str) -> Result<Exposure, Fault> {
    let worth = |of: &Stock| of.after.shares * of.after.price;
    let held: ByName<f64> = row
        .stocks
        .iter()
        .map(|(name, of)| (name.clone(), worth(of) / row.worth))
        .filter(|(_, weight)| *weight > 0.0)
        .collect();
    let names = names(held.keys().chain(scores.keys()), benchmark, CASH);
    let risk = Risk::new(&returns(&known.bars, &row.day.to_string(), &names))?;
    let (mut places, mut weights, mut sectors) = (Vec::new(), Vec::new(), Vec::new());
    for (place, name) in names.iter().enumerate() {
        if let Some(weight) = held.get(name) {
            places.push(place);
            weights.push(*weight);
            sectors.push(known.sectors.get(name).map(String::as_str));
        }
    }
    exposure::of(&weights, &sectors, |a, b| risk.of(places[a], places[b]))
}

/// What the book and the market earned on each day of the book that the market has a return for. `returns` are the book's,
/// from its second day on.
fn pairs(rows: &[Ended], returns: &[f64], market: &BTreeMap<Date, f64>) -> Vec<(f64, f64)> {
    let days = rows.array_windows().zip(returns);
    let pair = |([before, on], ours): (&[Ended; 2], &f64)| {
        let theirs = market.get(&on.day)? / market.get(&before.day)? - 1.0;
        Some((*ours, theirs))
    };
    days.filter_map(pair).collect()
}

/// What the stocks made from the day at `since` until the newest one.
fn most(rows: &[Ended], since: usize) -> Result<Most, Fault> {
    let mut stocks: ByName<Stock> = ByName::new();
    // The book began with cash alone, so before its first day it held nothing.
    for row in &rows[since.saturating_sub(1)..since] {
        for (name, of) in &row.stocks {
            stocks.entry(name.clone()).or_default().before = of.after;
        }
    }
    for row in &rows[since..] {
        for (name, day) in &row.stocks {
            let stock = stocks.entry(name.clone()).or_default();
            stock.bought += day.bought;
            stock.sold += day.sold;
            stock.paid += day.paid;
        }
    }
    let end = |name: &String| rows.last()?.stocks.get(name).map(|of| of.after);
    for (name, stock) in &mut stocks {
        stock.after = end(name).unwrap_or_default();
    }
    let most = why::most(&why::made(&stocks)?, NAMED);
    match most.fault {
        Some(fault) => Err(fault),
        None => Ok(most),
    }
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
    traded.into_iter().map(|day| dry_run::ended(&of(day), day)).collect()
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, io, sync::Arc};

    use serde_json::Value;

    use super::*;
    use crate::why::Holding;
    use crate::{
        dry_run::tests::end,
        learn::tests::{FORMULA, Files, day, recipe},
    };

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
        assert_eq!(rows.len(), 3);
        let newest = &rows[2];
        assert!(newest.day == day(4) && newest.holdings == 2);
        assert!((newest.worth - 1000.0).abs() < 20.0);
        // An already traded day between two others is gone.
        let missing = files.0.join(file(3));
        let saved = fs::read(&missing)?;
        fs::remove_file(&missing)?;
        assert!(book().is_err());
        fs::write(missing, saved)?;
        // The scores that the newest day of the book was to be traded by are gone.
        fs::remove_file(files.0.join(scores(4)))?;
        assert!(book().is_err());
        Ok(())
    }

    fn bar(on: Date, ticker: &str, close: f64) -> Bar {
        Bar {
            day: on.to_string(),
            ticker: ticker.into(),
            high: close,
            low: close,
            close,
            volume: 1.0,
        }
    }

    fn stock(shares: f64, price: f64, bought: f64, sold: f64, paid: f64) -> Stock {
        Stock {
            after: Holding { shares, price },
            bought,
            sold,
            paid,
            ..Stock::default()
        }
    }

    fn row(at: usize, stocks: &[(&str, Stock)]) -> Ended {
        Ended {
            day: day(at),
            worth: 1000.0,
            cash: 0.0,
            holdings: 0,
            planned: 0,
            orders: 0,
            bought: 0.0,
            sold: 0.0,
            paid_out: 0.0,
            look: 0,
            stocks: stocks.iter().map(|(name, of)| (name.to_string(), *of)).collect(),
        }
    }

    /// The log of a book of so many days, beside a market with these closes.
    fn report(days: usize, market: &[(usize, f64)]) -> Result<Vec<Value>, Fault> {
        let files = Files::new(days);
        let (archive, recipe) = (files.archive(), recipe(&[("first", FORMULA)]));
        for at in 0..=days {
            archive.score(&recipe, day(at))?;
        }
        fs::create_dir(files.0.join("book"))?;
        for at in 1..=days {
            let cash_change = if at == 1 { 100.0 } else { 0.0 };
            end(&archive.book_of(day(at)), day(at), cash_change)?;
        }
        let said = ["in the book", "the book so far", "beside the market"];
        let (reader, writer) = io::pipe()?;
        let log = tracing_subscriber::fmt().json().with_writer(Arc::new(writer)).finish();
        tracing::subscriber::with_default(log, || {
            let trade = |_: &Path, _, _: Option<&Path>, _: &Path| panic!("the book already has this day");
            book(&archive, &recipe, "MARKET", trade, |last| {
                assert_eq!(last, day(days));
                // The covariance needs some days of prices, though not of what is held.
                let past = (0..40).map(|ago| bar(last.days_later(-ago), "CCC", 1.0));
                let market = market.iter().map(|&(at, close)| bar(day(at), "MARKET", close));
                Ok(Known {
                    bars: past.chain(market).collect(),
                    sectors: BTreeMap::new(),
                })
            })
        })?;
        Ok(io::read_to_string(reader)?
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].take())
            // What each stock made and how the book is spread have tests of their own.
            .filter(|row| said.contains(&row["message"].as_str().unwrap()))
            .collect())
    }

    #[test]
    fn the_book_so_far_counts_only_the_days_shown() -> Result<(), Fault> {
        let rows = report(12, &[])?;
        assert_eq!(rows.len(), 12);
        for (row, at) in rows[..10].iter().zip((3..=12).rev()) {
            assert_eq!(row["message"], "in the book");
            assert_eq!(row["day"], day(at).to_string());
        }
        let summary = &rows[10];
        assert_eq!(summary["message"], "the book so far");
        assert_eq!(summary["days"], 12);
        // Only the first, undisplayed close differs in worth, so the visible closes alone would show no loss.
        let total = summary["total"].as_f64().unwrap();
        assert!(total < 0.0);
        assert_eq!(summary["deepest_fall"], total);
        assert!(summary["yearly"].as_f64().unwrap() < 0.0);
        assert!(summary["spread_yearly"].as_f64().unwrap() > 0.0);
        assert!(summary["sharpe"].as_f64().unwrap() < 0.0);
        assert!(summary["turnover_yearly"].as_f64().unwrap() > 0.0);
        // No market is known, and that isn't a market that stood still.
        assert_eq!(rows[11]["days"], 0);
        assert!(rows[11]["market_total"].is_null() && rows[11]["beta"].is_null());
        Ok(())
    }

    #[test]
    fn a_day_without_a_market_shifts_the_others_beside_the_book() -> Result<(), Fault> {
        // The book fell on its second day only. The market did so too, and has no close on the fifth.
        let closes = [(1, 100.0), (2, 90.0), (3, 99.0), (4, 99.0), (6, 50.0), (7, 55.0)];
        let rows = report(7, &closes)?;
        let beside = &rows[8];
        assert_eq!(beside["message"], "beside the market");
        assert_eq!(beside["days"], 4);
        assert!((beside["market_total"].as_f64().unwrap() - 0.089).abs() < 1e-9);
        assert!(beside["beta"].as_f64().unwrap() > 0.0 && beside["correlation"].as_f64().unwrap() > 0.5);
        Ok(())
    }

    #[test]
    fn a_sale_or_a_dividend_is_left_out_of_what_a_stock_made() -> Result<(), Fault> {
        let rows = [
            row(1, &[("AAA", stock(10.0, 10.0, 100.0, 0.0, 0.0))]),
            row(
                2,
                &[
                    ("AAA", stock(10.0, 12.0, 0.0, 0.0, 0.0)),
                    ("BBB", stock(5.0, 20.0, 100.0, 0.0, 0.0)),
                ],
            ),
            row(
                3,
                &[
                    ("AAA", stock(0.0, 0.0, 0.0, 130.0, 5.0)),
                    ("BBB", stock(5.0, 18.0, 0.0, 0.0, 0.0)),
                ],
            ),
        ];
        let best_and_worst = |since| most(&rows, since).map(|of| (of.best, of.worst));
        let made = |a, b| (vec![("AAA".into(), a)], vec![("BBB".into(), b)]);
        assert_eq!(best_and_worst(0)?, made(35.0, -10.0));
        assert_eq!(best_and_worst(2)?, made(15.0, -10.0));
        Ok(())
    }

    #[test]
    fn a_holding_without_a_sector_or_a_price_is_missing_in_the_spread() -> Result<(), Fault> {
        // AAA goes up or down by a tenth each day. Of BBB nobody knows a price or a sector.
        let bars = (0..40).map(|ago| bar(day(1).days_later(-ago), "AAA", 10.0 + (ago % 2) as f64));
        let known = Known {
            bars: bars.collect(),
            sectors: [("AAA".into(), "Energy".into())].into(),
        };
        let held = |shares| stock(shares, 10.0, 0.0, 0.0, 0.0);
        let scores = [("AAA".into(), 0.1), ("DDD".into(), 0.2)].into();
        let of = |stocks: &[(&str, Stock)]| spread(&row(1, stocks), &known, &scores, "MARKET");
        let both = of(&[("AAA", held(30.0)), ("BBB", held(10.0)), ("CCC", held(0.0))])?;
        assert!((both.invested - 0.4).abs() < 1e-12 && (both.effective - 1.6).abs() < 1e-12);
        assert_eq!(both.sectors, [("Energy".into(), 0.3), ("unknown".into(), 0.1)].into());
        assert!(both.swing_yearly > 0.3 * 0.09 * 252_f64.sqrt());
        // The orders estimate the covariance from AAA too, which is scored. So BBB alone isn't without a risk.
        assert!(of(&[("BBB", held(10.0))])?.swing_yearly > 0.0);
        // Cash alone.
        assert_eq!(of(&[])?.invested, 0.0);
        Ok(())
    }

    #[test]
    fn two_days_report_earnings_or_fail() -> Result<(), Fault> {
        let rows = report(2, &[])?;
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row["message"] == "in the book"));
        Ok(())
    }
}
