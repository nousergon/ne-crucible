//! A dry run: trades a day that is over with a book of its own at the pretended broker, from what was known before that
//! day to the account after it. Everything but the broker is what a real day has, and nothing is sent.
//!
//! The folder has the operator's settings and, in `days`, a file for each day that was traded. A day that broke off
//! leaves no such file, so it can be run again from the start. Only one run at a time has the folder.

use std::{collections::BTreeSet, fs, path::Path};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    Fault,
    broker::{
        Account, Broker as _,
        journal::{self, Beginning, Journal},
        market::{Clock, Market, Path as Way},
        run::{self, run},
        summary::{Row, total},
    },
    calendar::Date,
    collected,
    features::{self, Bar},
    hard_risk, model,
    morning::{Before, Morning, Rules},
    opening::{Notes, Position},
    orders::{ByName, is_price, price},
    rankings,
    session::{self, Session},
    settings,
    timing::{Moments, Time, Timing},
};

/// No broker has it, so nothing of a dry run passes for an order of a real account.
const ACCOUNT: &str = "DRY-RUN";
/// Of a usual day. The few short ones are played as long as any other.
const OPEN: Time = 9 * 3600 + 30 * 60;
const CLOSE: Time = 16 * 3600;

/// `dry_run.yaml`: what the day's book leaves open.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    /// Of the first day.
    cash: f64,
    /// The most money that the book uses.
    money: f64,
    max_order: f64,
    max_session: f64,
    gap: f64,
    least_small: f64,
    cash_kept: f64,
    stop_below: f64,
    moments: Moments,
}

/// A holding between two days.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
struct Held {
    shares: u64,
    /// The mean price that was paid for a share.
    cost: f64,
}

/// A day that was traded.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Done {
    run: String,
    notes: Notes,
    cash: f64,
    held: ByName<Held>,
    rows: Vec<Row>,
}

/// What somebody may have to look at.
struct Report {
    planned: usize,
    worth_before: f64,
    /// No book fitted the limits.
    fallback: bool,
    /// Without a close or a volume of the session before.
    unknown: Vec<String>,
    /// Held or wanted, and without a price on the day. Nobody can have traded them, so no order goes, and no stop is reached.
    unpriced: Vec<String>,
    unsent: Vec<String>,
    lost: Vec<String>,
    without_stop: Vec<String>,
}

impl Report {
    fn log(&self, done: &Done) {
        let (day, run) = (done.notes.day.to_string(), &done.run);
        let names = [
            &self.unknown,
            &self.unpriced,
            &self.unsent,
            &self.lost,
            &self.without_stop,
        ];
        // Each session has at least one order, however small.
        if self.planned == 0 || self.fallback || names.iter().any(|names| !names.is_empty()) {
            let [unknown, unpriced, unsent, lost, without_stop] = names.map(|names| names.join(" "));
            warn!(
                day,
                run,
                planned = self.planned,
                fallback = self.fallback,
                unknown,
                unpriced,
                unsent,
                lost,
                without_stop,
                "look at this day"
            );
        }
        let total = total(&done.rows);
        info!(
            day,
            run,
            planned = self.planned,
            orders = total.orders,
            bought = total.bought,
            sold = total.sold,
            worth_before = self.worth_before,
            "traded"
        );
    }
}

/// What is known when the day begins, and how its prices went.
struct Known<'a> {
    day: Date,
    session: &'a Session,
    /// Until the session before.
    bars: &'a [Bar],
    volumes: &'a ByName<f64>,
    /// Of the day itself.
    prices: &'a [Bar],
}

/// Trades `day` from a copy of ne-data's store, and from what the model says of the session before. `floor` is the dollar
/// volume a name must trade in a day to count as liquid.
pub fn dry_run(store: &Path, day: &str, scores: &Path, folder: &Path, floor: f64) -> Result<(), Fault> {
    let on = Date::parse(day)?;
    let days = folder.join("days");
    fs::create_dir_all(&days).map_err(|e| journal::unusable(&e))?;
    // Two runs at once would both go on from the same day.
    let _alone = journal::alone(&days)?;
    let last = last(&days, on)?;
    let of = |name: &str| {
        let text = fs::read_to_string(folder.join(name));
        text.map_err(|e| Fault::Input(format!("{name} can't be read: {:?}", e.kind())))
    };
    let (book, recipe) = (of("s_params.yaml")?, of("s_arm.yaml")?);
    let limits: Limits = serde_yaml_ng::from_str(&of("dry_run.yaml")?)?;
    let rules = Rules {
        book: settings::settings(&book)?,
        money: limits.money,
        recipe: settings::recipe(&recipe)?,
        hard_risk: hard_risk::limits(&book)?,
        max_order: limits.max_order,
        max_session: limits.max_session,
        gap: limits.gap,
        least_small: limits.least_small,
    };

    let mut before = on.days_later(-1);
    while !before.is_trading_day()? {
        before = before.days_later(-1);
    }
    let known = before.to_string();
    let built = collected::day(store, &known)?;
    let features = features::build(&built.bars, &known, &built.companies, floor)?;
    let members = rankings::members(&features, &rankings::cut(&of("u_arm.yaml")?)?)?;
    let scores = model::read_scores(scores, &known)?;
    let session = session::build(&scores, &members, &built.bars, &features, &known);
    let volumes = features.columns.get(features::VOLUME);
    let volumes = volumes.ok_or_else(|| Fault::Input("the features have no volume".into()))?;
    let volumes = features.tickers.iter().cloned().zip(volumes.iter().copied()).collect();
    // Also of what is in no index, such as the benchmark and a holding that has left.
    let bars = collected::bars(&collected::newest(store, &known)?)?;
    let mut prices = collected::bars(&collected::newest(store, day)?)?;
    prices.retain(|bar| bar.day == day);

    let known = Known {
        day: on,
        session: &session,
        bars: &bars,
        volumes: &volumes,
        prices: &prices,
    };
    let run = Uuid::new_v4().to_string();
    // Of this run alone. It stays, so that an order can be looked up later.
    let journal = folder.join("runs").join(&run);
    fs::create_dir_all(&journal).map_err(|e| journal::unusable(&e))?;
    let (done, report) = trade(&known, last.as_ref(), &rules, &limits, &journal, run)?;
    journal::once(folder, &done, &days.join(format!("{day}.json")))?;
    report.log(&done);
    Ok(())
}

/// The session after this day.
fn after(day: Date) -> Result<Date, Fault> {
    let mut next = day.next();
    while !next.is_trading_day()? {
        next = next.next();
    }
    Ok(next)
}

/// The day that was traded last. It must be the session before `on`, or none at all, and none may be missing before it.
fn last(days: &Path, on: Date) -> Result<Option<Done>, Fault> {
    let mut all = BTreeSet::new();
    for entry in fs::read_dir(days).map_err(|e| journal::unusable(&e))? {
        let name = entry
            .map_err(|e| journal::unusable(&e))?
            .file_name()
            .into_string()
            .unwrap_or_default();
        all.insert(Date::parse(name.strip_suffix(".json").unwrap_or_default())?);
    }
    for (day, next) in all.iter().zip(all.iter().skip(1)) {
        if after(*day)? != *next {
            return Err(Fault::Input(format!("the day after {day} is missing")));
        }
    }
    let Some(last) = all.pop_last() else {
        return Ok(None);
    };
    let next = after(last)?;
    if next != on {
        return Err(Fault::Rule(format!("the next day to trade is {next}")));
    }
    let done = journal::read(&days.join(format!("{last}.json")));
    let done = done.filter(|of: &Done| of.notes.day == last);
    done.ok_or_else(|| Fault::Input(format!("nobody can read how {last} ended")))
        .map(Some)
}

fn trade(
    of: &Known,
    last: Option<&Done>,
    rules: &Rules,
    limits: &Limits,
    journal: &Path,
    run_id: String,
) -> Result<(Done, Report), Fault> {
    let (ways, priced) = ways(of);
    let first = |name: &String| ways.get(name).map(|way| way.first);
    let mut positions = ByName::new();
    for (name, held) in last.into_iter().flat_map(|last| &last.held) {
        let price = first(name).ok_or_else(|| Fault::Input("a holding never had a price".into()))?;
        let Held { shares, cost } = *held;
        positions.insert(name.clone(), Position { shares, cost, price });
    }
    let cash = last.map_or(limits.cash, |last| last.cash);
    let worth = positions.values().map(|of| of.shares as f64 * of.price).sum::<f64>();
    let account = Account {
        id: ACCOUNT.into(),
        cash,
        worth: cash + worth,
    };
    let before = Before {
        day: of.day,
        account: &account,
        positions: &positions,
        notes: last.map(|last| &last.notes),
        session: of.session,
        bars: of.bars,
        volumes: of.volumes,
    };
    let morning = Morning::new(&before, rules)?;
    let prices = morning.unpriced().into_iter();
    let prices = prices
        .filter_map(|name| Some((first(&name)?, name)))
        .map(|(at, name)| (name, at));
    let mut orders = morning.orders(&prices.collect())?;
    let planned = orders.len();
    // The last price that it had is no price at which somebody would have traded it.
    let names = orders.iter().map(|of| &of.order.name).chain(positions.keys());
    let unpriced: BTreeSet<String> = names.filter(|name| !priced.contains(*name)).cloned().collect();
    orders.retain(|of| !unpriced.contains(&of.order.name));
    let day = of.day.to_string();
    let mut journal = Journal::open(journal, &day)?;
    journal.begin(&Beginning {
        notes: morning.notes.clone(),
        orders: orders.clone(),
        run: run_id.clone(),
    })?;

    let set = run::Settings {
        account: ACCOUNT.into(),
        timing: Timing::new(limits.moments.clone(), OPEN, CLOSE)?,
        cash_kept: limits.cash_kept,
        max_order: limits.max_order,
        max_session: limits.max_session,
        stop_below: limits.stop_below,
        // The pretended broker does everything at once.
        tries: 1,
        run: run_id.clone(),
    };
    let clock = Clock::new(OPEN, CLOSE);
    let held = positions.iter().map(|(name, of)| (name.clone(), of.shares)).collect();
    let paid = positions.iter().map(|(name, of)| (name.clone(), of.cost)).collect();
    let mut market = Market::new(ACCOUNT, cash, held, ways, &clock)?.with_paid(paid);
    let mut trade = |market: &mut Market, orders| {
        let end = run(market, &mut &clock, &mut journal, &set, orders);
        end.map_err(|broken| broken.fault)
    };
    let unsent = trade(&mut market, orders)?.unsent;
    // It ends with the last order. The stops stay at the broker, so what they sold until the close is seen only then.
    market.rest()?;
    let end = trade(&mut market, Vec::new())?;

    // The model may know names that the store doesn't. That matters only for those that could be bought or are held.
    let ours = of.session.tickers.iter().zip(&of.session.eligible);
    let ours: BTreeSet<&String> = ours.filter(|(_, eligible)| **eligible).map(|(name, _)| name).collect();
    let unknown = morning.unknown.iter();
    let unknown = unknown.filter(|name| ours.contains(name) || positions.contains_key(*name));
    let report = Report {
        planned,
        worth_before: account.worth,
        fallback: morning.fallback,
        unknown: unknown.cloned().collect(),
        unpriced: unpriced.into_iter().collect(),
        unsent,
        lost: end.unknown,
        without_stop: end.without_stop,
    };
    let mut held = ByName::new();
    for (name, shares) in market.held()? {
        let cost = price(market.paid(), &name);
        let cost = cost.ok_or_else(|| Fault::Input("nobody knows what a holding cost".into()))?;
        held.insert(name, Held { shares, cost });
    }
    let done = Done {
        run: run_id,
        notes: morning.notes,
        cash: market.account()?.cash,
        held,
        rows: end.rows,
    };
    Ok((done, report))
}

/// How the price of each name went, and which have one on the day. The others keep their last one, because a holding must
/// be worth something.
fn ways(of: &Known) -> (ByName<Way>, BTreeSet<String>) {
    let mut last: ByName<(&str, f64)> = ByName::new();
    for bar in of.bars.iter().filter(|bar| is_price(bar.close)) {
        let newest = last.entry(bar.ticker.clone()).or_insert((&bar.day, bar.close));
        if *bar.day >= *newest.0 {
            *newest = (&bar.day, bar.close);
        }
    }
    let still = |at: f64| Way {
        first: at,
        high: at,
        low: at,
        close: at,
    };
    let mut ways: ByName<Way> = last.into_iter().map(|(name, (_, at))| (name, still(at))).collect();
    let usable = |bar: &&Bar| [bar.high, bar.low, bar.close].into_iter().all(is_price) && bar.low <= bar.high;
    let mut priced = BTreeSet::new();
    for bar in of.prices.iter().filter(usable) {
        // Some vendors' close is a bit outside of the day.
        let (low, high) = (bar.low.min(bar.close), bar.high.max(bar.close));
        let first = ways
            .get(&bar.ticker)
            .map_or(bar.close, |way| way.close)
            .clamp(low, high);
        let way = Way {
            first,
            high,
            low,
            close: bar.close,
        };
        ways.insert(bar.ticker.clone(), way);
        priced.insert(bar.ticker.clone());
    }
    (ways, priced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::morning::tests::{RECIPE, SETTINGS, bars};

    const FIRST: &str = "2026-03-04";
    const SECOND: &str = "2026-03-05";

    fn limits() -> Limits {
        serde_yaml_ng::from_str(
            "{cash: 1000.0, money: 1000.0, max_order: 1.0e+6, max_session: 1.0e+6, gap: 0.15, least_small: 20.0, \
             cash_kept: 0.0, stop_below: 0.1, moments: {near_price_from: 50400, all_from: 54000, from_high: 0.03, \
             above_support: 0.02, from_low: 0.03, near_price: 0.015}}",
        )
        .unwrap()
    }

    /// Trades a day on which each of these names had these prices, and every other one 10 all day.
    fn traded(
        day: &str,
        last: Option<&Done>,
        bars: &[Bar],
        prices: &[(&str, [f64; 3])],
    ) -> Result<(Done, Report), Fault> {
        let yaml = SETTINGS.replace("BAND", "0.02");
        let limits = limits();
        let rules = Rules {
            book: settings::settings(&yaml)?,
            money: limits.money,
            recipe: settings::recipe(RECIPE)?,
            hard_risk: hard_risk::limits(&yaml)?,
            max_order: limits.max_order,
            max_session: limits.max_session,
            gap: limits.gap,
            least_small: limits.least_small,
        };
        let names = ["AAA", "BBB", "CCC"].map(str::to_owned);
        let mut went: ByName<Bar> = names
            .iter()
            .map(|name| (name.clone(), bar(day, name, [10.0; 3])))
            .collect();
        went.extend(
            prices
                .iter()
                .map(|(name, of)| ((*name).to_owned(), bar(day, name, *of))),
        );
        let known = Known {
            day: Date::parse(day)?,
            session: &Session {
                tickers: names.to_vec(),
                alpha: vec![0.3, 0.2, 0.0],
                spread: None,
                eligible: vec![true; 3],
                stance_cap: vec![1.0; 3],
            },
            bars,
            volumes: &names.into_iter().map(|name| (name, 1.0)).collect(),
            prices: &went.into_values().collect::<Vec<_>>(),
        };
        let journal = std::env::temp_dir().join(format!("ne-crucible-{}", Uuid::new_v4()));
        fs::create_dir(&journal)?;
        let done = trade(&known, last, &rules, &limits, &journal, "run".into());
        fs::remove_dir_all(&journal)?;
        done
    }

    fn bar(day: &str, name: &str, [high, low, close]: [f64; 3]) -> Bar {
        Bar {
            day: day.into(),
            ticker: name.into(),
            high,
            low,
            close,
            volume: 1.0,
        }
    }

    #[test]
    fn a_day_forgets_what_the_one_before_it_bought_or_paid() -> Result<(), Fault> {
        let mut bars = bars();
        let (first, _) = traded(FIRST, None, &bars, &[("AAA", [10.2, 9.9, 10.0])])?;
        // Half of the book may be in one name, and a tenth stays in cash. It waits, so it pays another price than 10.
        let bought = first.held["AAA"];
        assert_eq!((bought.shares, first.held["BBB"].shares), (50, 40));
        let paid = first
            .rows
            .iter()
            .map(|row| row.filled as f64 * row.average)
            .sum::<f64>();
        assert!((first.cash + paid - 1000.0).abs() < 1e-9);
        assert_eq!(first.held["BBB"].cost, 10.0);

        for name in ["AAA", "BBB", "CCC", "FUND"] {
            bars.push(bar(FIRST, name, [10.0; 3]));
        }
        // One falls through its stop and rises again. The other stays where it is.
        let (second, _) = traded(SECOND, Some(&first), &bars, &[("AAA", [10.0, 8.0, 9.9])])?;
        assert_eq!(second.held.keys().collect::<Vec<_>>(), ["BBB"]);
        assert_eq!(second.held["BBB"], first.held["BBB"]);
        assert!(second.cash > first.cash + 50.0 * 8.0 && second.cash < first.cash + 50.0 * 9.1);
        assert_eq!(second.notes.since["BBB"], Some(Date::parse(FIRST)?));
        Ok(())
    }

    #[test]
    fn a_day_is_left_out_or_traded_twice() -> Result<(), Fault> {
        let days = std::env::temp_dir().join(format!("ne-crucible-{}", Uuid::new_v4()));
        fs::create_dir(&days)?;
        assert_eq!(last(&days, Date::parse(FIRST)?)?, None);
        let (done, _) = traded(FIRST, None, &bars(), &[])?;
        let file = days.join(format!("{FIRST}.json"));
        journal::once(&days, &done, &file)?;
        assert_eq!(last(&days, Date::parse(SECOND)?)?.as_ref(), Some(&done));
        for other in [FIRST, "2026-03-06", "2026-03-03"] {
            assert!(last(&days, Date::parse(other)?).is_err(), "{other}");
        }
        // A day further back is gone.
        let far = days.join("2026-03-02.json");
        fs::write(&far, "")?;
        assert!(last(&days, Date::parse(SECOND)?).is_err());
        fs::remove_file(&far)?;
        // Nothing of ours looks like that.
        fs::write(&file, fs::read_to_string(&file)?.replace("\"cash\"", "\"cash \""))?;
        assert!(last(&days, Date::parse(SECOND)?).is_err());
        fs::remove_dir_all(&days)?;
        Ok(())
    }

    #[test]
    fn a_name_that_did_not_trade_is_traded_at_its_last_price() -> Result<(), Fault> {
        let (done, report) = traded(FIRST, None, &bars(), &[("AAA", [f64::NAN; 3])])?;
        assert_eq!(done.held.keys().collect::<Vec<_>>(), ["BBB"]);
        assert_eq!((report.planned, report.unpriced), (2, vec!["AAA".to_owned()]));
        Ok(())
    }

    #[test]
    fn two_runs_go_on_from_the_same_day() -> Result<(), Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-{}", Uuid::new_v4()));
        let days = folder.join("days");
        fs::create_dir_all(&days)?;
        let other = journal::alone(&days)?;
        let second = || dry_run(&folder, FIRST, &folder, &folder, 1.0).unwrap_err().to_string();
        assert!(second().contains("another run"));
        drop(other);
        assert!(!second().contains("another run"));
        fs::remove_dir_all(&folder)?;
        Ok(())
    }
}
