//! A dry run: trades a day that is over with a book of its own at the pretended broker, from what was known before that
//! day to the account after it. Everything but the broker is what a real day has, and nothing is sent.
//!
//! It keeps nothing itself. The caller names the file of the session before and the one that this day gets.

use std::{collections::BTreeSet, env, fs, io, os::unix::fs::DirBuilderExt as _, path::Path};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use twox_hash::XxHash64;
use uuid::Uuid;

use crate::{
    Fault,
    broker::{
        Broker as _, Key, Kind, Ticket,
        journal::{self, Beginning, Journal},
        market::{Clock, Market, Path as Way},
        run::{self, run},
        summary::{self, Row, total},
    },
    calendar::{Date, OPEN},
    collected::{self, Night},
    features::{self, Bar},
    hard_risk, model,
    morning::{Before, Morning, Rules},
    opening::{Notes, Position},
    orders::{ByName, Side, is_price, price},
    rankings,
    session::{self, Session},
    settings,
    timing::{Moments, Time, Timing},
    why::{Holding, Stock},
};

/// No broker has it, so nothing of a dry run passes for an order of a real account.
pub(crate) const ACCOUNT: &str = "DRY-RUN";

/// `dry_run.yaml`: what the day's book leaves open.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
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

impl Limits {
    /// How the orders of a session go at a pretended broker. It does everything at once, so one try is enough.
    pub(crate) fn of_run(&self, day: Date, run: &str) -> Result<run::Settings, Fault> {
        Ok(run::Settings {
            account: ACCOUNT.into(),
            timing: Timing::new(self.moments.clone(), OPEN, close(day)?)?,
            cash_kept: self.cash_kept,
            max_order: self.max_order,
            max_session: self.max_session,
            stop_below: self.stop_below,
            floors: ByName::new(),
            tries: 1,
            run: run.to_owned(),
        })
    }
}

/// The operator's settings for a day's book and its orders.
pub(crate) fn rules(folder: &Path) -> Result<(Rules, Limits), Fault> {
    let book = setting(folder, "s_params.yaml")?;
    let limits: Limits = serde_yaml_ng::from_str(&setting(folder, "dry_run.yaml")?)?;
    let rules = Rules {
        book: settings::settings(&book)?,
        money: limits.money,
        recipe: settings::recipe(&setting(folder, RECIPE)?)?,
        hard_risk: hard_risk::limits(&book)?,
        max_order: limits.max_order,
        max_session: limits.max_session,
        gap: limits.gap,
        least_small: limits.least_small,
    };
    Ok((rules, limits))
}

/// What ne-data and the model say of a day before it begins.
pub(crate) struct Eve {
    pub session: Session,
    /// Until the session before, as the vendor wrote them then.
    went: Vec<Bar>,
    /// The same in shares of the day, as far as the morning knows what splits.
    pub bars: Vec<Bar>,
    pub splits_known: bool,
    pub volumes: ByName<f64>,
}

impl Eve {
    /// `floor` is the dollar volume a name must trade in a day to count as liquid.
    pub(crate) fn read(store: &Path, scores: &Path, settings: &Path, day: Date, floor: f64) -> Result<Self, Fault> {
        let known = day.session_before()?.to_string();
        let built = collected::day(store, &known)?;
        let features = features::build(&built.bars, &known, &built.companies, floor)?;
        let members = rankings::members(&features, &rankings::cut(&setting(settings, "u_arm.yaml")?)?)?;
        let scores = model::read_scores(scores, &known)?;
        // Also of what is in no index, such as the benchmark and a holding that has left.
        let went = collected::bars(&collected::newest(store, &known)?)?;
        let mut bars = went.clone();
        Ok(Self {
            session: session::build(&scores, &members, &built.bars, &features, &known),
            splits_known: collected::in_shares_of(store, day, &mut bars)?,
            volumes: features.volumes()?,
            went,
            bars,
        })
    }
}

/// A holding between two days.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
struct Held {
    shares: u64,
    /// The mean price that was paid for a share.
    cost: f64,
    /// The last price that it had. Later it may be in no list of prices any more.
    price: f64,
    /// It stays at the broker over night, so the next open can already reach it.
    stop: Option<Stop>,
}

/// An open stop for all shares of its holding.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
struct Stop {
    /// When it was sent. It can be older than the last session, because a day without orders leaves the stops as they are.
    day: Date,
    number: u32,
    price: f64,
}

/// A day that was traded.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Done {
    run: String,
    notes: Notes,
    cash: f64,
    /// What came in from each stock before the session: dividends, the worth of spin-offs and parts of shares.
    paid_out: ByName<f64>,
    held: ByName<Held>,
    rows: Vec<Row>,
    look: Look,
}

/// What somebody may have to look at.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Look {
    planned: usize,
    worth_before: f64,
    /// No book fitted the limits.
    fallback: bool,
    splits_known: bool,
    /// Without a close or a volume of the session before.
    unknown: Vec<String>,
    /// Held or wanted, and without a price on the day. Then the day has only the stops of what is held, and none of theirs is reached.
    unpriced: Vec<String>,
    unsent: Vec<String>,
    lost: Vec<String>,
    without_stop: Vec<String>,
}

impl Look {
    fn names(&self) -> [&Vec<String>; 5] {
        [
            &self.unknown,
            &self.unpriced,
            &self.unsent,
            &self.lost,
            &self.without_stop,
        ]
    }

    /// Each session has at least one order, however small.
    fn fine(&self) -> bool {
        self.planned > 0 && !self.fallback && self.splits_known && self.names().iter().all(|names| names.is_empty())
    }
}

/// How a day ended, for people.
#[derive(Debug, PartialEq)]
pub struct Ended {
    pub day: Date,
    pub worth: f64,
    pub cash: f64,
    pub holdings: usize,
    pub planned: usize,
    pub orders: usize,
    pub bought: f64,
    pub sold: f64,
    pub paid_out: f64,
    /// 1 if somebody should look at the day. The file of the day says at what.
    pub look: u8,
    /// Each stock that was held, traded or paid on the day. What was held before isn't in the day's file.
    pub(crate) stocks: ByName<Stock>,
}

/// Reads how `day` ended.
pub fn ended(path: &Path, day: Date) -> Result<Ended, Fault> {
    let done = read(path, day)?;
    let total = total(&done.rows);
    let held = done.held.values().map(|held| held.shares as f64 * held.price);
    Ok(Ended {
        day,
        worth: done.cash + held.sum::<f64>(),
        cash: done.cash,
        holdings: done.held.len(),
        planned: done.look.planned,
        orders: total.orders,
        bought: total.bought,
        sold: total.sold,
        paid_out: done.paid(),
        look: u8::from(!done.look.fine()),
        stocks: done.stocks(),
    })
}

impl Done {
    /// The sum of nothing is -0 in Rust.
    fn paid(&self) -> f64 {
        self.paid_out.values().sum::<f64>() + 0.0
    }

    /// What the day did with each stock.
    fn stocks(&self) -> ByName<Stock> {
        let mut stocks: ByName<Stock> = ByName::new();
        for (name, held) in &self.held {
            let (shares, price) = (held.shares as f64, held.price);
            stocks.entry(name.clone()).or_default().after = Holding { shares, price };
        }
        for row in &self.rows {
            let stock = stocks.entry(row.name.clone()).or_default();
            match row.side {
                Side::Buy => stock.bought += row.money(),
                Side::Sell => stock.sold += row.money(),
            }
        }
        for (name, paid) in &self.paid_out {
            stocks.entry(name.clone()).or_default().paid = *paid;
        }
        stocks
    }

    fn warn(&self) {
        let look = &self.look;
        if look.fine() {
            return;
        }
        let [unknown, unpriced, unsent, lost, without_stop] = look.names().map(|names| names.join(" "));
        warn!(
            day = %self.notes.day,
            run = self.run,
            planned = look.planned,
            fallback = look.fallback,
            splits_known = look.splits_known,
            unknown,
            unpriced,
            unsent,
            lost,
            without_stop,
            "look at this day"
        );
    }
}

/// What is known when the day begins, and how its prices went.
struct Known<'a> {
    day: Date,
    session: &'a Session,
    /// Until the session before, as the vendor wrote them then.
    went: &'a [Bar],
    /// The same in shares of the day, as far as the morning knows what splits.
    bars: &'a [Bar],
    splits_known: bool,
    volumes: &'a ByName<f64>,
    /// What happened over night.
    night: &'a ByName<Night>,
    /// Of the day itself.
    prices: &'a [Bar],
}

impl Known<'_> {
    fn night(&self, name: &str) -> Night {
        self.night.get(name).copied().unwrap_or(Night::QUIET)
    }

    /// What a price from before the day is on the day, if nobody has traded since.
    fn next(&self, name: &str, price: f64) -> f64 {
        let night = self.night(name);
        price * night.split * night.dividend
    }
}

/// The files of a dry run.
pub struct Files<'a> {
    /// A copy of ne-data's.
    pub store: &'a Path,
    /// What the model says of the session before.
    pub scores: &'a Path,
    /// The folder with the operator's settings.
    pub settings: &'a Path,
    /// How the session before ended. Without it the book begins with cash alone.
    pub last: Option<&'a Path>,
    /// For how this day ends. Nothing may be there.
    pub out: &'a Path,
}

/// The recipe of the book.
const RECIPE: &str = "s_arm.yaml";

fn setting(folder: &Path, name: &str) -> Result<String, Fault> {
    let text = fs::read_to_string(folder.join(name));
    text.map_err(|e| Fault::Input(format!("{name} can't be read: {:?}", e.kind())))
}

/// The fund that the book is measured by.
pub fn benchmark(settings: &Path) -> Result<String, Fault> {
    Ok(settings::recipe(&setting(settings, RECIPE)?)?.benchmark)
}

/// Trades `day`. `floor` is the dollar volume a name must trade in a day to count as liquid.
pub fn dry_run(files: &Files, day: &str, floor: f64) -> Result<(), Fault> {
    let on = Date::parse(day)?;
    let last = files.last.map(|path| read(path, on.session_before()?)).transpose()?;
    let (rules, limits) = rules(files.settings)?;
    let eve = Eve::read(files.store, files.scores, files.settings, on, floor)?;
    let published = collected::newest(files.store, day)?;
    let mut prices = collected::bars(&published)?;
    prices.retain(|bar| bar.day == day);

    let known = Known {
        day: on,
        session: &eve.session,
        went: &eve.went,
        bars: &eve.bars,
        splits_known: eve.splits_known,
        volumes: &eve.volumes,
        night: &collected::over_night(&published, on)?,
        prices: &prices,
    };
    let run = Uuid::new_v4().to_string();
    // The trading code writes each order down before it goes. Here nobody needs that after the run.
    let journal = env::temp_dir().join(format!("ne-crucible-{run}"));
    let unusable = |e: io::Error| Fault::Input(format!("a folder of the run can't be used: {:?}", e.kind()));
    // Nobody else on the machine may read what the book holds and orders, also if the run dies and leaves it.
    fs::DirBuilder::new().mode(0o700).create(&journal).map_err(unusable)?;
    let done = trade(&known, last.as_ref(), &rules, &limits, &journal, run);
    let removed = fs::remove_dir_all(&journal);
    let done = done?;
    removed.map_err(unusable)?;
    let written = text(&done)?;
    model::save(files.out, &written)?;
    // The file has all of it. The log only repeats it, so nothing is lost if the run dies here.
    done.warn();
    let total = total(&done.rows);
    info!(
        day,
        run = done.run,
        planned = done.look.planned,
        orders = total.orders,
        bought = total.bought,
        sold = total.sold,
        paid_out = done.paid(),
        worth_before = done.look.worth_before,
        "traded"
    );
    Ok(())
}

/// The file of a day. `check` is a sum over the rest, so nothing in it can change or go missing unseen.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct Sealed {
    check: u64,
    done: Done,
}

fn check(done: &Done) -> Result<u64, Fault> {
    Ok(XxHash64::oneshot(0, &serde_json::to_vec(done)?))
}

/// As `read` takes it. A number that isn't one would be written as nothing.
fn text(done: &Done) -> Result<Vec<u8>, Fault> {
    let sealed = Sealed {
        check: check(done)?,
        done: done.clone(),
    };
    let text = serde_json::to_vec(&sealed)?;
    let same = journal::whole(&text).as_ref() == Some(&sealed);
    same.then_some(text)
        .ok_or_else(|| Fault::Input("how the day ended can't be written down".into()))
}

/// How `day` ended.
fn read(path: &Path, day: Date) -> Result<Done, Fault> {
    let sealed: Option<Sealed> = journal::text(path).and_then(|text| journal::whole(&text));
    let other = || {
        Fault::Input(format!(
            "the last file doesn't say how {day} ended, or somebody changed it"
        ))
    };
    let Sealed { check: sum, done } = sealed.ok_or_else(other)?;
    if done.notes.day != day || check(&done)? != sum {
        return Err(other());
    }
    Ok(done)
}

/// When the day's session ends. A few are short.
fn close(day: Date) -> Result<Time, Fault> {
    let session = day.session()?.map(|(opens, closes)| Time::try_from(closes - opens));
    let long = session.and_then(Result::ok);
    let long = long.ok_or_else(|| Fault::Input(format!("{day} has no session")))?;
    Ok(OPEN + long)
}

fn trade(
    of: &Known,
    last: Option<&Done>,
    rules: &Rules,
    limits: &Limits,
    journal: &Path,
    run_id: String,
) -> Result<Done, Fault> {
    let Prices {
        ways,
        closes,
        priced,
        traded,
    } = prices(of, last);
    let mut paid_out: ByName<f64> = ByName::new();
    // Before the session a broker turns a holding and its stop into the new shares.
    let mut opening: ByName<Held> = ByName::new();
    for (name, held) in last.into_iter().flat_map(|last| &last.held) {
        let night = of.night(name);
        // A dividend changes neither what a holding cost nor its stop.
        let price = |price: f64| price * night.split;
        let first = ways.get(name).map(|way| way.first);
        let first = first.ok_or_else(|| Fault::Input("a holding never had a price".into()))?;
        let old = held.shares as f64;
        let mut paid = old * held.price * night.paid();
        let all = old * night.shares;
        // A part of a share is paid out. If rounding made a share whole, what it lacked is paid in, so no worth comes from it.
        let whole = (all + 1e-6).floor();
        paid += (all - whole) * first;
        if paid != 0.0 {
            paid_out.insert(name.clone(), paid);
        }
        if whole > 0.0 {
            let stop = held.stop.map(|stop| Stop {
                price: price(stop.price),
                ..stop
            });
            let (shares, cost, price) = (whole as u64, price(held.cost), of.next(name, held.price));
            opening.insert(
                name.clone(),
                Held {
                    shares,
                    cost,
                    price,
                    stop,
                },
            );
        }
    }
    let shares = opening.iter().map(|(name, of)| (name.clone(), of.shares)).collect();
    let paid = opening.iter().map(|(name, of)| (name.clone(), of.cost)).collect();
    let close = close(of.day)?;
    let clock = Clock::new(OPEN, close);
    let cash = last.map_or(limits.cash, |last| last.cash) + paid_out.values().sum::<f64>();
    let mut market = Market::new(ACCOUNT, cash, shares, ways, &clock)?.with_paid(paid);
    let mut old = BTreeSet::new();
    for (name, of) in &opening {
        // Where nobody traded no stop is reached, also if a dividend put the last price under it. It stays for the next day.
        let Some(stop) = of.stop.filter(|_| traded.contains(name)) else {
            continue;
        };
        let day = stop.day.to_string();
        old.insert(day.clone());
        market.place(&Ticket {
            key: Key {
                day,
                kind: Kind::Stop(stop.number),
                name: name.clone(),
            },
            shares: of.shares,
            stop: Some(stop.price),
            sized: stop.price,
        })?;
    }
    // As on a real day the plan begins with what the broker has after the open, when some stops may have sold already.
    let account = market.account()?;
    let held = market.held()?;
    let now = market.prices(&held.keys().cloned().collect())?;
    let mut positions = ByName::new();
    for (name, shares) in held {
        let (Some(cost), Some(price)) = (price(market.paid(), &name), price(&now, &name)) else {
            return Err(Fault::Input("a holding has no cost or no price".into()));
        };
        positions.insert(name, Position { shares, cost, price });
    }
    let before = Before {
        day: of.day,
        account: &account,
        positions: &positions,
        notes: last.map(|last| &last.notes),
        session: of.session,
        bars: of.bars,
        splits_known: of.splits_known,
        volumes: of.volumes,
    };
    let morning = Morning::new(&before, rules)?;
    // As on a real day nothing is bought or sold for the book if a name that needs a price has none, because the others would
    // then get its share. The stops still protect what is held.
    let needed = morning.unpriced();
    let unpriced = needed
        .iter()
        .chain(positions.keys())
        .filter(|name| !priced.contains(*name));
    let unpriced: Vec<String> = unpriced.cloned().collect();
    let orders = if unpriced.is_empty() {
        morning.orders(&market.prices(&needed)?)?
    } else {
        Vec::new()
    };
    let planned = orders.len();
    let day = of.day.to_string();
    let mut journal = Journal::open(journal, &day)?;
    let mut set = limits.of_run(of.day, &run_id)?;
    set.floors = morning.floors();
    journal.begin(&Beginning {
        notes: morning.notes.clone(),
        orders: orders.clone(),
        settings: set.clone(),
    })?;

    // Without orders for the book the stops of the session before stay as they are.
    let unsent = if unpriced.is_empty() {
        let end = run(&mut market, &mut &clock, &mut journal, &set, orders);
        end.map_err(|broken| broken.fault)?.unsent
    } else {
        Vec::new()
    };
    // That ends with the last order. The stops can still sell until the close.
    market.rest()?;
    let mut orders = Vec::new();
    for of in market.orders()? {
        orders.push((of.ours()?, of));
    }

    let mut held = ByName::new();
    for (name, shares) in market.held()? {
        let cost = price(market.paid(), &name);
        let cost = cost.ok_or_else(|| Fault::Input("nobody knows what a holding cost".into()))?;
        let price = price(&closes, &name).ok_or_else(|| Fault::Input("a holding never had a price".into()))?;
        let mut stop = opening
            .get(&name)
            .filter(|_| !traded.contains(&name))
            .and_then(|of| of.stop);
        for (key, of) in &orders {
            if let (Some(key), Some(price)) = (key, of.stop)
                && let Kind::Stop(number) = key.kind
                && key.name == name
                && of.open
                && of.order.shares - of.filled == shares
            {
                let day = Date::parse(&key.day)?;
                stop = Some(Stop { day, number, price });
            }
        }
        held.insert(
            name,
            Held {
                shares,
                cost,
                price,
                stop,
            },
        );
    }
    let without_stop = held
        .iter()
        .filter(|(_, of)| of.stop.is_none())
        .map(|(name, _)| name.clone())
        .collect();
    // What the stops of earlier sessions sold belongs to this day too.
    let of_old = old.iter().flat_map(|day| summary::rows(day, &orders, &ByName::new()));
    let mut rows: Vec<Row> = of_old.filter(|row| row.filled > 0 || row.open).collect();
    rows.extend(summary::rows(&day, &orders, &journal.sized()?));

    // The model may know names that the store doesn't. That matters only for those that could be bought or are held.
    let ours = of.session.tickers.iter().zip(&of.session.eligible);
    let ours: BTreeSet<&String> = ours.filter(|(_, eligible)| **eligible).map(|(name, _)| name).collect();
    let unknown = morning.unknown.iter();
    let unknown = unknown.filter(|name| ours.contains(name) || positions.contains_key(*name));
    let look = Look {
        planned,
        worth_before: account.worth,
        fallback: morning.fallback,
        splits_known: of.splits_known,
        unknown: unknown.cloned().collect(),
        unpriced,
        unsent,
        lost: orders
            .iter()
            .filter(|(_, of)| !of.confirmed)
            .map(|(_, of)| of.key.clone())
            .collect(),
        without_stop,
    };
    // If as many were sold as there were in the morning, those that are left were bought on this day.
    let sold = |name: &String| {
        let of = rows.iter().filter(|of| of.name == *name && of.side == Side::Sell);
        of.map(|of| of.filled).sum::<u64>()
    };
    let mut notes = morning.notes;
    notes
        .since
        .retain(|name, _| positions.get(name).is_some_and(|of| sold(name) < of.shares));
    Ok(Done {
        run: run_id,
        notes,
        cash: market.account()?.cash,
        paid_out,
        held,
        rows,
        look,
    })
}

struct Prices {
    /// How the price of each name went. One without any on the day keeps its last one.
    ways: ByName<Way>,
    /// The last close of each, because a holding must be worth something.
    closes: ByName<f64>,
    /// Those with a close on the day itself.
    priced: BTreeSet<String>,
    /// Those with any price on the day itself.
    traded: BTreeSet<String>,
}

fn prices(of: &Known, last: Option<&Done>) -> Prices {
    // What a holding was worth at the end of the last session is newer than a price of an earlier day.
    let since = last.map(|last| last.notes.day.to_string()).unwrap_or_default();
    let held = last.into_iter().flat_map(|last| &last.held);
    let newest = held.map(|(name, held)| (name.clone(), (&*since, of.next(name, held.price))));
    let mut newest: ByName<(&str, f64)> = newest.collect();
    for bar in of.went.iter().filter(|bar| is_price(bar.close)) {
        let close = of.next(&bar.ticker, bar.close);
        let newest = newest.entry(bar.ticker.clone()).or_insert((&bar.day, close));
        if *bar.day >= *newest.0 {
            *newest = (&bar.day, close);
        }
    }
    let mut closes: ByName<f64> = newest.into_iter().map(|(name, (_, at))| (name, at)).collect();
    let still = |at: f64| Way {
        first: at,
        high: at,
        low: at,
        close: at,
    };
    let mut ways: ByName<Way> = closes.iter().map(|(name, at)| (name.clone(), still(*at))).collect();
    let (mut priced, mut traded) = (BTreeSet::new(), BTreeSet::new());
    for bar in of.prices {
        let valid = |price: f64| Some(price).filter(|price| is_price(*price));
        let (low, high, close) = (valid(bar.low), valid(bar.high), valid(bar.close));
        if low.or(high).or(close).is_none() {
            continue;
        }
        traded.insert(bar.ticker.clone());
        let Some(before) = closes.get(&bar.ticker).copied().or(close) else {
            continue;
        };
        // If the vendor lacks one of the three, it was where the price came from, as far as the others allow that.
        let floor = low.unwrap_or(before.min(high.unwrap_or(before)));
        let top = high.unwrap_or(before.max(floor));
        // Some vendors' close is a bit outside of the day.
        let low = floor.min(close.unwrap_or(floor));
        let high = top.max(close.unwrap_or(top));
        let first = before.max(low).min(high);
        let way = Way {
            first,
            high,
            low,
            close: close.unwrap_or(first),
        };
        ways.insert(bar.ticker.clone(), way);
        if let Some(close) = close {
            closes.insert(bar.ticker.clone(), close);
            priced.insert(bar.ticker.clone());
        }
    }
    Prices {
        ways,
        closes,
        priced,
        traded,
    }
}

#[cfg(test)]
pub(crate) mod tests {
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

    /// The settings of the book and of the orders.
    pub(crate) fn rules() -> Result<(Rules, Limits), Fault> {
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
        Ok((rules, limits))
    }

    fn session() -> Session {
        Session {
            tickers: ["AAA", "BBB", "CCC"].map(str::to_owned).into(),
            alpha: vec![0.3, 0.2, 0.0],
            spread: None,
            eligible: vec![true; 3],
            stance_cap: vec![1.0; 3],
        }
    }

    /// The evening before a day on which nothing splits.
    pub(crate) fn unsplit(bars: Vec<Bar>) -> Eve {
        Eve {
            session: session(),
            went: bars.clone(),
            volumes: ["AAA", "BBB", "CCC"].map(|name| (name.to_owned(), 1.0)).into(),
            bars,
            splits_known: true,
        }
    }

    /// Trades a day on which each of these names had these prices, and every other one 10 all day.
    fn traded(day: &str, last: Option<&Done>, bars: &[Bar], prices: &[(&str, [f64; 3])]) -> Result<Done, Fault> {
        traded_after(&[], true, day, last, bars, prices)
    }

    /// What happened over night, and whether the vendor announced it.
    fn traded_after(
        night: &[(&str, Night)],
        announced: bool,
        day: &str,
        last: Option<&Done>,
        bars: &[Bar],
        prices: &[(&str, [f64; 3])],
    ) -> Result<Done, Fault> {
        let (rules, limits) = rules()?;
        let names = ["AAA", "BBB", "CCC"].map(str::to_owned);
        let mut today: ByName<Bar> = names
            .iter()
            .map(|name| (name.clone(), bar(day, name, [10.0; 3])))
            .collect();
        today.extend(
            prices
                .iter()
                .map(|(name, of)| ((*name).to_owned(), bar(day, name, *of))),
        );
        let night: ByName<Night> = night.iter().map(|(name, night)| ((*name).to_owned(), *night)).collect();
        let went = bars;
        let mut bars = went.to_vec();
        for bar in bars.iter_mut().filter(|_| announced) {
            let split = night.get(&bar.ticker).map_or(1.0, |night| night.split);
            for price in [&mut bar.high, &mut bar.low, &mut bar.close] {
                *price *= split;
            }
        }
        let known = Known {
            day: Date::parse(day)?,
            session: &session(),
            went,
            bars: &bars,
            splits_known: announced,
            night: &night,
            volumes: &names.into_iter().map(|name| (name, 1.0)).collect(),
            prices: &today.into_values().collect::<Vec<_>>(),
        };
        let journal = std::env::temp_dir().join(format!("ne-crucible-{}", Uuid::new_v4()));
        fs::create_dir(&journal)?;
        let done = trade(&known, last, &rules, &limits, &journal, "run".into());
        fs::remove_dir_all(&journal)?;
        done
    }

    /// Writes a file of `day`, with a cash adjustment to vary the close.
    pub(crate) fn end(path: &Path, day: Date, cash_change: f64) -> Result<(), Fault> {
        let mut done = traded(FIRST, None, &bars(), &[("AAA", [10.2, 9.9, 10.0])])?;
        done.notes.day = day;
        done.cash += cash_change;
        model::save(path, &text(&done)?)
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
    fn a_short_day_is_traded_until_four() -> Result<(), Fault> {
        let at = |day: &str| close(Date::parse(day)?);
        assert_eq!((at("2026-12-23")?, at("2026-12-24")?), (16 * 3600, 13 * 3600));
        assert!(at("2026-12-25").is_err());
        Ok(())
    }

    #[test]
    fn a_day_forgets_what_the_one_before_it_bought_or_paid() -> Result<(), Fault> {
        let mut bars = bars();
        let first = traded(FIRST, None, &bars, &[("AAA", [10.2, 9.9, 10.0])])?;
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
        let second = traded(SECOND, Some(&first), &bars, &[("AAA", [10.0, 8.0, 9.9])])?;
        assert_eq!(second.held.keys().collect::<Vec<_>>(), ["BBB"]);
        let (now, then) = (second.held["BBB"], first.held["BBB"]);
        assert_eq!((now.shares, now.cost, now.price), (then.shares, then.cost, then.price));
        assert!(second.cash > first.cash + 50.0 * 8.0 && second.cash < first.cash + 50.0 * 9.1);
        // The day after takes what isn't in the notes as bought on this one.
        assert!(second.notes.since.contains_key("BBB") && !second.notes.since.contains_key("AAA"));

        // It is sold by its stop, and later more of it is bought.
        let mut few = first;
        few.held.insert(
            "AAA".into(),
            Held {
                shares: 10,
                cost: 10.0,
                price: 10.0,
                stop: None,
            },
        );
        few.notes.since.insert("AAA".into(), None);
        let second = traded(SECOND, Some(&few), &bars, &[("AAA", [10.0, 8.2, 9.9])])?;
        assert!(second.held.contains_key("AAA") && !second.notes.since.contains_key("AAA"));
        Ok(())
    }

    #[test]
    fn a_split_over_night_loses_shares_or_money() -> Result<(), Fault> {
        let mut bars = bars();
        let first = traded(FIRST, None, &bars, &[])?;
        assert_eq!((first.held["AAA"].shares, first.held["BBB"].shares), (50, 40));
        for name in ["AAA", "BBB", "CCC", "FUND"] {
            bars.push(bar(FIRST, name, [10.0; 3]));
        }
        let one = |shares: f64| Night {
            shares,
            split: 1.0 / shares,
            dividend: 1.0,
        };
        let split = [("AAA", one(2.0)), ("BBB", one(1.0 / 16.0))];
        let went = [("AAA", [5.0; 3]), ("BBB", [160.0; 3])];
        let second = traded_after(&split, true, SECOND, Some(&first), &bars, &went)?;
        let now = second.held["AAA"];
        assert_eq!((now.shares, now.cost, now.price), (100, 5.0, 5.0));
        assert_eq!(second.held["BBB"].shares, 2);
        // Half a share of 160.
        assert!((second.cash - first.cash - 80.0).abs() < 1e-6);

        // On a day without orders for the book the stop of 9 for 50 shares goes on too.
        let went = [("AAA", [5.0, 4.9, f64::NAN]), ("BBB", [160.0; 3])];
        let still = traded_after(&split, true, SECOND, Some(&first), &bars, &went)?.held["AAA"];
        assert_eq!((still.shares, still.stop.unwrap().price), (100, 4.5));

        // Nobody announced it, and the day has no price of it. It is worth as much as before.
        let went = [("AAA", [f64::NAN; 3]), ("BBB", [160.0; 3])];
        let still = traded_after(&split, false, SECOND, Some(&first), &bars, &went)?.held["AAA"];
        assert_eq!((still.shares, still.price, still.stop.unwrap().price), (100, 5.0, 4.5));

        // A bit less than 25 shares are 25, and the book isn't worth more for it.
        let rounded = Night {
            shares: 0.5 - 1e-9,
            split: 1.0 / (0.5 - 1e-9),
            ..Night::QUIET
        };
        let went = [("AAA", [20.0; 3]), ("BBB", [10.0; 3])];
        let less = traded_after(&[("AAA", rounded)], true, SECOND, Some(&first), &bars, &went)?;
        assert_eq!(less.held["AAA"].shares, 25);
        assert!((less.paid_out["AAA"] + 50.0 * 1e-9 * 20.0).abs() < 1e-12);

        // One pays so much that its last price is under its stop. The other becomes two companies, and the broker counts what it cost and its stop anew. Neither
        // has a price on the day, so the book is worth as much as before.
        let pays = Night {
            dividend: 0.85,
            ..Night::QUIET
        };
        let spins = Night {
            split: 0.75,
            ..Night::QUIET
        };
        let went = [("AAA", [f64::NAN; 3]), ("BBB", [f64::NAN; 3])];
        let night = [("AAA", pays), ("BBB", spins)];
        let third = traded_after(&night, true, SECOND, Some(&first), &bars, &went)?;
        assert!((third.paid_out["AAA"] - 75.0).abs() < 1e-9 && (third.paid_out["BBB"] - 100.0).abs() < 1e-9);
        assert_eq!(third.cash, first.cash + third.paid_out.values().sum::<f64>());
        // What a split, a dividend or a sale did is in what the stocks made, so together that is what the book did.
        let worth = |of: &Done| of.cash + of.held.values().map(|of| of.shares as f64 * of.price).sum::<f64>();
        for later in [&second, &third] {
            let mut stocks = later.stocks();
            for (name, of) in first.stocks() {
                stocks.entry(name).or_default().before = of.after;
            }
            let made: f64 = crate::why::made(&stocks)?.values().sum();
            assert!((made - (worth(later) - worth(&first))).abs() < 1e-6);
        }
        let of = |name: &str| {
            let of = third.held[name];
            (of.shares, of.cost, of.price, of.stop.unwrap().price)
        };
        assert_eq!((of("AAA"), of("BBB")), ((50, 10.0, 8.5, 9.0), (40, 7.5, 7.5, 6.75)));
        Ok(())
    }

    #[test]
    fn a_day_goes_on_from_another_one_or_from_a_changed_file() -> Result<(), Fault> {
        let file = env::temp_dir().join(format!("ne-crucible-{}", Uuid::new_v4()));
        let first = traded(FIRST, None, &bars(), &[])?;
        let whole = text(&first)?;
        model::save(&file, &whole)?;
        assert_eq!(read(&file, Date::parse(FIRST)?)?, first);
        assert!(read(&file, Date::parse(SECOND)?).is_err());
        let whole = String::from_utf8_lossy(&whole);
        let cash = whole.replace("\"cash\":1", "\"cash\":2");
        let bare = whole.replace("\"price\":9.0}}", "\"price\":8.0}}");
        assert!(cash != whole && bare != whole);
        for other in [cash, bare, whole[1..].into(), String::new()] {
            fs::write(&file, other)?;
            assert!(read(&file, Date::parse(FIRST)?).is_err());
        }
        fs::remove_file(&file)?;
        assert!(read(&file, Date::parse(FIRST)?).is_err());
        let broken = Done {
            cash: f64::NAN,
            ..first
        };
        assert!(text(&broken).is_err());
        Ok(())
    }

    #[test]
    fn a_fall_over_night_or_on_a_day_without_a_close_passes_a_stop() -> Result<(), Fault> {
        let mut bars = bars();
        let first = traded(FIRST, None, &bars, &[])?;
        assert!(first.held.len() == 2 && first.held.values().all(|of| of.stop.unwrap().price == 9.0));
        for name in ["AAA", "BBB", "CCC", "FUND"] {
            bars.push(bar(FIRST, name, [10.0; 3]));
        }
        // It opens under the stop of the day before and stays there, while another name without a price blocks the book.
        let went = [("AAA", [8.5; 3]), ("BBB", [9.5, 8.8, f64::NAN])];
        let second = traded(SECOND, Some(&first), &bars, &went)?;
        assert!(second.held.is_empty());
        assert_eq!(second.look.unpriced, ["BBB"]);
        let sold = |name: &str| second.rows.iter().find(|of| of.name == name && of.filled > 0).unwrap();
        assert_eq!((sold("AAA").filled, sold("AAA").average), (50, 8.5));
        // A new stop from the 9.5 at which it opens would be at 8.55, which it never reaches.
        assert!(sold("BBB").average <= 9.0);
        // Nobody could sell for more than the day's highest price.
        let low = traded(SECOND, Some(&first), &bars, &[("BBB", [8.5, 8.0, f64::NAN])])?;
        let sold = low.rows.iter().find(|of| of.name == "BBB" && of.filled > 0).unwrap();
        assert_eq!((sold.average, low.held.contains_key("BBB")), (8.5, false));
        // A holding is still worth what it was.
        let still = traded(SECOND, Some(&first), &bars, &[("BBB", [9.8, 9.5, f64::NAN])])?;
        assert_eq!(still.held["BBB"].price, 10.0);

        // With all prices there the day begins without what was sold at the open, and buys a whole new holding.
        let anew = traded(SECOND, Some(&first), &bars, &[("AAA", [8.9; 3])])?;
        assert_eq!((anew.held["AAA"].shares, anew.look.worth_before), (53, 945.0));

        // Its second stop is the open one, and stays that on two days without orders for the book.
        let mut last = anew;
        let open = last.held["BBB"].stop;
        assert_eq!(open.unwrap().number, 2);
        for (before, day) in [(SECOND, "2026-03-06"), ("2026-03-06", "2026-03-09")] {
            for name in ["AAA", "BBB", "CCC", "FUND"] {
                bars.push(bar(before, name, [if name == "AAA" { 8.9 } else { 10.0 }; 3]));
            }
            last = traded(
                day,
                Some(&last),
                &bars,
                &[("AAA", [8.9; 3]), ("BBB", [10.0, 9.5, f64::NAN])],
            )?;
            assert_eq!((last.held["BBB"].stop, last.look.without_stop.len()), (open, 0));
        }
        Ok(())
    }

    #[test]
    fn a_holding_that_is_in_no_list_of_prices_any_more_stops_the_book() -> Result<(), Fault> {
        let first = traded(FIRST, None, &bars(), &[("AAA", [10.0, 9.5, 9.5])])?;
        let mut bars = bars();
        for name in ["BBB", "CCC", "FUND"] {
            bars.push(bar(FIRST, name, [10.0; 3]));
        }
        // An old price is still there: the one of the last session counts.
        assert!(bars.iter().any(|bar| bar.ticker == "AAA" && bar.close != 9.5));
        let second = traded(SECOND, Some(&first), &bars, &[("AAA", [f64::NAN; 3])])?;
        assert_eq!((second.held["AAA"], second.held["AAA"].price), (first.held["AAA"], 9.5));
        assert_eq!(second.look.unpriced, ["AAA"]);
        assert_eq!(second.held["BBB"], first.held["BBB"]);
        Ok(())
    }

    #[test]
    fn others_get_the_share_of_a_name_without_a_price_or_a_day_with_only_a_close_is_none() -> Result<(), Fault> {
        let day = |of| traded(FIRST, None, &bars(), &[("AAA", of)]);
        let done = day([f64::NAN; 3])?;
        assert!(done.held.is_empty() && done.rows.is_empty() && done.cash == 1000.0);
        assert_eq!((done.look.planned, done.look.unpriced), (0, vec!["AAA".to_owned()]));
        let done = day([f64::NAN, f64::NAN, 9.8])?;
        assert_eq!((done.held["AAA"].price, done.held.len()), (9.8, 2));
        assert!(done.look.unpriced.is_empty());
        Ok(())
    }
}
