//! Reads a recorded day of the engine this replaces (what it was given, and the book it made) and compares.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::Path,
};

use arrow::{
    array::{Array, AsArray},
    compute::cast,
    datatypes::{DataType, Float64Type},
};
use parquet::arrow::{ProjectionMask, arrow_reader::ParquetRecordBatchReaderBuilder};
use serde::{Deserialize, de::DeserializeOwned};

use crate::{
    Fault,
    features::{Bar, COMPANY_COLUMNS, Company, Features, Funds},
    portfolio::Stock,
    settings::{self, Recipe, Settings},
};

const CASH: &str = "cash";
/// The covariance looks at so many days.
const DAYS: usize = 260;

#[derive(Deserialize)]
struct Session {
    tickers: Vec<String>,
    alpha_hat: Vec<f64>,
    alpha_uncertainty: Option<Vec<f64>>,
    eligibility: Vec<bool>,
    stance_caps: Vec<f64>,
}

#[derive(Deserialize)]
struct HardRisk {
    buy_multiplier: f64,
    forced: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Book {
    portfolio_notional_usd: f64,
    rows: Vec<Row>,
    optimizer: Optimizer,
}

#[derive(Deserialize)]
struct Optimizer {
    solved: Solved,
}

#[derive(Deserialize)]
struct Solved {
    churn_controls: Churn,
}

#[derive(Deserialize)]
struct Churn {
    protected: Vec<Age>,
    released: Vec<Age>,
}

#[derive(Deserialize)]
struct Age {
    ticker: String,
    held_sessions: Option<u32>,
}

/// One name in the recorded book.
#[derive(Deserialize)]
pub struct Row {
    pub ticker: String,
    action: String,
    pub alpha_rank: Option<usize>,
    pub target_weight: f64,
    pub trade_shares: Option<i64>,
    pub previous_shares: Option<i64>,
    previous_weight: f64,
    #[serde(rename = "share_price_usd")]
    pub price: Option<f64>,
    held_sessions: Option<u32>,
}

pub struct Record {
    pub names: Vec<String>,
    pub stocks: Vec<Stock>,
    /// The returns of each name on the last days.
    pub returns: Vec<Vec<f64>>,
    pub settings: Settings,
    pub recipe: Recipe,
    pub notional: f64,
    pub buying: f64,
    pub rows: Vec<Row>,
}

fn json<T: DeserializeOwned>(file: &Path) -> Result<T, Fault> {
    Ok(serde_json::from_slice(&fs::read(file)?)?)
}

/// Text columns and number columns, row by row. A missing text is empty, a missing number NaN.
/// One table row: its text cells, then its number cells.
type Cells = (Vec<String>, Vec<f64>);

pub(crate) fn rows(file: &Path, texts: &[&str], numbers: &[&str]) -> Result<Vec<Cells>, Fault> {
    let wrong = |what: &str| Fault::Input(format!("{} has no unambiguous usable {what}", file.display()));
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(file)?)?;
    let wanted = texts.iter().chain(numbers).copied();
    for name in wanted.clone() {
        if reader
            .schema()
            .fields()
            .iter()
            .filter(|field| field.name() == name)
            .count()
            != 1
        {
            return Err(wrong(name));
        }
    }
    let columns = ProjectionMask::columns(reader.parquet_schema(), wanted);
    let mut rows = Vec::new();
    for batch in reader.with_projection(columns).build()? {
        let batch = batch?;
        let column = |name: &str, kind: &DataType| -> Result<_, Fault> {
            Ok(cast(batch.column_by_name(name).ok_or_else(|| wrong(name))?, kind)?)
        };
        let words = texts
            .iter()
            .map(|name| column(name, &DataType::Utf8))
            .collect::<Result<Vec<_>, _>>()?;
        let values = numbers
            .iter()
            .map(|name| column(name, &DataType::Float64))
            .collect::<Result<Vec<_>, _>>()?;
        for row in 0..batch.num_rows() {
            let words = words
                .iter()
                .map(|word| {
                    let word = word.as_string::<i32>();
                    if word.is_valid(row) {
                        word.value(row).to_owned()
                    } else {
                        String::new()
                    }
                })
                .collect();
            let values = values
                .iter()
                .map(|value| {
                    let value = value.as_primitive::<Float64Type>();
                    if value.is_valid(row) {
                        value.value(row)
                    } else {
                        f64::NAN
                    }
                })
                .collect();
            rows.push((words, values));
        }
    }
    Ok(rows)
}

/// Text columns and one number column, the rows that have the number.
fn table(file: &Path, texts: &[&str], number: &str) -> Result<Vec<(Vec<String>, f64)>, Fault> {
    let rows = rows(file, texts, &[number])?;
    Ok(rows
        .into_iter()
        .filter_map(|(words, values)| Some((words, values.first().copied().filter(|v| !v.is_nan())?)))
        .collect())
}

/// A name without a price on a day has a return of 0 there, and the whole change on its next day.
fn returns(file: &Path, day: &str, names: &[String]) -> Result<Vec<Vec<f64>>, Fault> {
    let mut prices: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
    let mut days = BTreeSet::new();
    for (words, close) in table(file, &["trading_day", "ticker"], "close_raw")? {
        let [on, ticker] = <[String; 2]>::try_from(words).map_err(|_| Fault::Input("two columns".into()))?;
        if on.as_str() <= day {
            days.insert(on.clone());
            prices.entry(ticker).or_default().insert(on, close);
        }
    }
    let last = days.iter().skip(days.len().saturating_sub(DAYS));
    let last: Vec<&String> = last.collect();
    let of = |name: &String| {
        let Some(prices) = prices.get(name) else {
            return vec![0.0; last.len()];
        };
        let change = |on: &&String| {
            let before = prices.range::<String, _>(..*on).next_back();
            before
                .zip(prices.get(*on))
                .map_or(0.0, |((_, before), now)| now / before - 1.0)
        };
        last.iter().map(change).collect()
    };
    Ok(names.iter().map(of).collect())
}

pub fn read(folder: &Path) -> Result<Record, Fault> {
    assemble(folder, json(&folder.join("input_session_inputs.json"))?, None)
}

/// A recorded day with the session and the features built here in place of the recorded ones: the book's
/// other inputs (the book held, prices, hard-risk decision, settings) are the recorded ones.
pub fn read_built(folder: &Path, built: &crate::session::Session, features: &Features) -> Result<Record, Fault> {
    let volume = features
        .columns
        .get(VOLUME)
        .filter(|column| column.len() == features.tickers.len())
        .ok_or_else(|| Fault::Input(format!("the built features have no {VOLUME} for every name")))?;
    let volumes = features.tickers.iter().cloned().zip(volume.iter().copied()).collect();
    assemble(
        folder,
        Session {
            tickers: built.tickers.clone(),
            alpha_hat: built.alpha.clone(),
            alpha_uncertainty: built.spread.clone(),
            eligibility: built.eligible.clone(),
            stance_caps: built.stance_cap.clone(),
        },
        Some(volumes),
    )
}

/// The feature that limits how much of a name may trade in a day.
const VOLUME: &str = "dollar_volume_20d_raw";

/// A recorded day around a session. The day's volumes are the recorded features' unless given.
fn assemble(folder: &Path, session: Session, volumes: Option<BTreeMap<String, f64>>) -> Result<Record, Fault> {
    let names = session.tickers.len();
    let lengths = [
        session.alpha_hat.len(),
        session.eligibility.len(),
        session.stance_caps.len(),
        session.alpha_uncertainty.as_ref().map_or(names, Vec::len),
    ];
    if lengths.iter().any(|length| *length != names) {
        return Err(Fault::Input(format!(
            "the session's lists don't all have {names} names"
        )));
    }
    let risk: HardRisk = json(&folder.join("input_hard_risk.json"))?;
    let book: Book = json(&folder.join("result_order_book.json"))?;
    let settings = settings::settings(&fs::read_to_string(folder.join("input_s_params.yaml"))?)?;
    let recipe = settings::recipe(&fs::read_to_string(folder.join("input_s_arm.yaml"))?)?;
    let day = folder.file_name().and_then(|name| name.to_str()).unwrap_or_default();

    // Every name that has an alpha or is held, by its ticker. Then the benchmark, and cash.
    let cash = book
        .rows
        .iter()
        .find(|row| row.action == CASH)
        .map(|row| row.ticker.clone());
    let cash = cash.ok_or_else(|| Fault::Input("the recorded book has no cash".into()))?;
    let held: BTreeMap<&str, f64> = book
        .rows
        .iter()
        .map(|row| (row.ticker.as_str(), row.previous_weight))
        .collect();
    let is_held = |name: &str| held.get(name).is_some_and(|weight| *weight > 0.0);
    let own = held.keys().copied().filter(|name| is_held(name));
    let own = own.chain(session.tickers.iter().map(String::as_str));
    let own: BTreeSet<&str> = own.filter(|name| *name != cash && *name != recipe.benchmark).collect();
    let mut names: Vec<String> = own.into_iter().map(str::to_owned).collect();
    names.extend([recipe.benchmark.clone(), cash]);

    let volumes = match volumes {
        Some(volumes) => volumes,
        None => {
            let mut volumes = BTreeMap::new();
            for (words, volume) in table(&folder.join("input_features.parquet"), &["ticker"], VOLUME)? {
                volumes.extend(words.into_iter().map(|ticker| (ticker, volume)));
            }
            volumes
        }
    };
    let churn = &book.optimizer.solved.churn_controls;
    let mut ages: BTreeMap<&str, u32> = churn
        .protected
        .iter()
        .chain(&churn.released)
        .filter_map(|age| Some((age.ticker.as_str(), age.held_sessions?)))
        .collect();
    let since = book
        .rows
        .iter()
        .filter_map(|row| Some((row.ticker.as_str(), row.held_sessions?.checked_sub(1)?)));
    ages.extend(since.filter(|(_, age)| *age > 0));

    let position: BTreeMap<&str, usize> = session
        .tickers
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_str(), i))
        .collect();
    let stocks = names.len() - 2;
    let given = |i: usize| position.get(names[i].as_str()).copied().filter(|_| i < stocks);
    // The model names a return. The book wants how much better a name is than the others.
    let alphas: Vec<f64> = (0..names.len())
        .filter_map(given)
        .map(|at| session.alpha_hat[at])
        .collect();
    let mean = alphas.iter().sum::<f64>() / alphas.len().max(1) as f64;
    let stock = |(i, name): (usize, &String)| {
        let at = given(i);
        let age = ages.get(name.as_str()).copied().or(settings.min_hold_days).unwrap_or(1);
        Stock {
            alpha: at.map_or(0.0, |at| session.alpha_hat[at] - mean),
            doubt: at.and_then(|at| session.alpha_uncertainty.as_ref()?.get(at).copied()),
            eligible: at.map_or(i >= stocks, |at| session.eligibility[at]),
            most: at.map_or(if i >= stocks { 1.0 } else { 0.0 }, |at| session.stance_caps[at]),
            held: held.get(name.as_str()).copied().unwrap_or_default(),
            age: age.max(1),
            exit: risk.forced.contains_key(name),
            volume: volumes.get(name).copied(),
        }
    };
    Ok(Record {
        stocks: names.iter().enumerate().map(stock).collect(),
        returns: returns(&folder.join("input_panel.parquet"), day, &names)?,
        names,
        settings,
        recipe,
        notional: book.portfolio_notional_usd,
        buying: risk.buy_multiplier,
        rows: book.rows,
    })
}

/// How a day built here compares with the recorded book.
pub struct Comparison {
    /// Orders in the recorded book.
    pub orders: usize,
    /// The most shares any order is off by.
    pub most_shares_off: i64,
    pub largest_weight_difference: f64,
    /// Every order more than one share off, and every rank that differs.
    pub differences: Vec<String>,
}

impl Comparison {
    /// The pass rule: every order within one share, the same names traded, and every rank the same.
    pub fn same(&self) -> bool {
        self.differences.is_empty() && self.largest_weight_difference.is_finite()
    }
}

/// The eligible names in the order of their alphas, the best first; equal alphas by ticker.
fn ranks(record: &Record) -> BTreeMap<&str, usize> {
    let stocks = record.names.iter().zip(&record.stocks).take(record.names.len() - 2);
    let mut eligible: Vec<_> = stocks.filter(|(_, stock)| stock.eligible).collect();
    eligible.sort_by(|a, b| b.1.alpha.total_cmp(&a.1.alpha).then_with(|| a.0.cmp(b.0)));
    eligible
        .iter()
        .enumerate()
        .map(|(i, (name, _))| (name.as_str(), i + 1))
        .collect()
}

/// Whole shares to buy or sell (T18, T36). A change of a name that stays, smaller than the band, isn't sent (E25).
fn trade(weight: f64, held: i64, price: f64, record: &Record) -> i64 {
    let wanted = (weight * record.notional / price + 1e-6).floor() as i64;
    let band = record.settings.rebalance_band_pct.unwrap_or(0.0) * record.notional;
    let small = held > 0 && wanted > 0 && (wanted - held).abs() as f64 * price < band;
    if small { 0 } else { wanted - held }
}

/// Compares the weights built for a recorded day, in the order of `record.names`, with its recorded book.
pub fn compare(record: &Record, built: &[f64]) -> Comparison {
    let weights: BTreeMap<&str, f64> = record
        .names
        .iter()
        .map(String::as_str)
        .zip(built.iter().copied())
        .collect();
    let ranks = ranks(record);
    let sentinels = &record.names[record.names.len() - 2..];
    let mut comparison = Comparison {
        orders: 0,
        most_shares_off: 0,
        largest_weight_difference: 0.0,
        differences: Vec::new(),
    };
    if record.rows.len() != record.names.len() {
        comparison.differences.push(format!(
            "{} names here, {} recorded",
            record.names.len(),
            record.rows.len()
        ));
    }
    for row in &record.rows {
        let name = row.ticker.as_str();
        let weight = weights.get(name).copied().unwrap_or(f64::NAN);
        comparison.largest_weight_difference = comparison
            .largest_weight_difference
            .max((weight - row.target_weight).abs());
        if ranks.get(name).copied() != row.alpha_rank {
            comparison
                .differences
                .push(format!("{name} rank {:?} not {:?}", ranks.get(name), row.alpha_rank));
        }
        let theirs = row.trade_shares.unwrap_or(0);
        let ours = match row.price {
            Some(price) => trade(weight, row.previous_shares.unwrap_or(0), price, record),
            // Cash and the benchmark have no price, and nobody trades them. Another name without one wasn't wanted.
            None if weight == 0.0 || sentinels.contains(&row.ticker) => 0,
            None => {
                comparison.orders += usize::from(theirs != 0);
                comparison
                    .differences
                    .push(format!("{name} wanted at {weight:.4} but recorded with no price"));
                continue;
            }
        };
        comparison.orders += usize::from(theirs != 0);
        let off = ours.saturating_sub(theirs).abs();
        comparison.most_shares_off = comparison.most_shares_off.max(off);
        if off > 1 || (ours == 0) != (theirs == 0) {
            comparison.differences.push(format!("{name} {ours} not {theirs}"));
        }
    }
    comparison
}

/// A recorded day's feature inputs: its price panel and its company inputs, the latter read back from the
/// recorded features (they pass through unchanged), and the recorded features to compare with.
pub struct FeatureDay {
    pub day: String,
    pub bars: Vec<Bar>,
    pub companies: BTreeMap<String, Company>,
    pub recorded: BTreeMap<String, BTreeMap<String, f64>>,
}

/// Price panel rows, with one extra numeric column if requested.
pub(crate) fn panel_rows(file: &Path, extra: Option<&str>) -> Result<Vec<(Bar, Option<f64>)>, Fault> {
    let mut numbers = vec!["high_raw", "low_raw", "close_raw", "volume_raw"];
    numbers.extend(extra);
    rows(file, &["trading_day", "ticker"], &numbers)?
        .into_iter()
        .map(|(words, mut values)| {
            let extra = extra.and_then(|_| values.pop());
            let [day, ticker] = <[String; 2]>::try_from(words).map_err(|_| Fault::Input("two text columns".into()))?;
            let [high, low, close, volume] =
                <[f64; 4]>::try_from(values).map_err(|_| Fault::Input("four price columns".into()))?;
            Ok((
                Bar {
                    day,
                    ticker,
                    high,
                    low,
                    close,
                    volume,
                },
                extra,
            ))
        })
        .collect()
}

pub fn read_features(folder: &Path) -> Result<FeatureDay, Fault> {
    let day = folder
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();
    // The features are built over the declared universe and its extras, never over the names that left it,
    // whose history the panel also carries.
    #[derive(Deserialize)]
    struct Coverage {
        departed_tickers: Vec<String>,
    }
    let coverage: Coverage = json(&folder.join("input_coverage.json"))?;
    let departed: BTreeSet<String> = coverage.departed_tickers.into_iter().collect();
    let bars = panel_rows(&folder.join("input_panel.parquet"), None)?
        .into_iter()
        .map(|(bar, _)| bar)
        .filter(|bar| !departed.contains(&bar.ticker))
        .collect();
    let file = folder.join("input_features.parquet");
    let names: Vec<&str> = recorded_columns();
    let mut companies = BTreeMap::new();
    let mut recorded = BTreeMap::new();
    for (words, values) in rows(&file, &["ticker", "sector_raw"], &names)? {
        let [ticker, sector] = <[String; 2]>::try_from(words).map_err(|_| Fault::Input("two text columns".into()))?;
        let row: BTreeMap<String, f64> = names.iter().map(|n| (*n).to_owned()).zip(values).collect();
        let pick = |n: &str| row.get(n).copied().unwrap_or(f64::NAN);
        companies.insert(
            ticker.clone(),
            Company {
                sector: (!sector.is_empty()).then_some(sector),
                values: COMPANY_COLUMNS.iter().map(|n| ((*n).to_owned(), pick(n))).collect(),
                // The recorded file carries the accumulation, not the fund counts behind it.
                funds: Funds::Accumulation(pick(ACCUMULATION)),
            },
        );
        recorded.insert(ticker, row);
    }
    Ok(FeatureDay {
        day,
        bars,
        companies,
        recorded,
    })
}

/// Every number column of a recorded features file.
fn recorded_columns() -> Vec<&'static str> {
    crate::model::COLUMNS
        .into_iter()
        .filter(|c| *c != crate::model::SECTOR)
        .collect()
}

/// How each feature built here compares with the recorded one: the largest difference, relative to the value
/// where it is above 1, and the names where only one side has a value.
/// The recorded accumulation column. A replay reads it as an input, because the records keep no fund counts.
const ACCUMULATION: &str = "institutional_accumulation_raw";

/// The columns a replay of recorded days reads as inputs. They come back unchanged, so they prove nothing and
/// are not compared.
pub fn replay_inputs() -> Vec<&'static str> {
    COMPANY_COLUMNS.iter().copied().chain([ACCUMULATION]).collect()
}

pub fn compare_features(
    built: &Features,
    recorded: &BTreeMap<String, BTreeMap<String, f64>>,
) -> Vec<(String, f64, usize)> {
    let mut out = Vec::new();
    if built.tickers.len() != recorded.len() {
        out.push((
            format!("{} names here, {} recorded", built.tickers.len(), recorded.len()),
            f64::INFINITY,
            0,
        ));
    }
    let inputs = replay_inputs();
    for name in recorded_columns().into_iter().filter(|name| !inputs.contains(name)) {
        let Some(ours) = built.columns.get(name) else {
            out.push((format!("{name} not built"), f64::INFINITY, 0));
            continue;
        };
        let (mut largest, mut one_sided) = (0.0_f64, 0);
        for (ticker, value) in built.tickers.iter().zip(ours) {
            let theirs = recorded
                .get(ticker)
                .and_then(|row| row.get(name))
                .copied()
                .unwrap_or(f64::NAN);
            match (value.is_nan(), theirs.is_nan()) {
                (true, true) => {}
                (false, false) => largest = largest.max((value - theirs).abs() / theirs.abs().max(1.0)),
                _ => one_sided += 1,
            }
        }
        out.push((name.to_owned(), largest, one_sided));
    }
    out
}

/// How many of the recorded values of a company input are also near the ones built here.
pub struct Near {
    name: &'static str,
    near: usize,
    recorded: usize,
    only_here: usize,
}

/// Two values this near rank a stock the same or next to it.
const NEAR: f64 = 0.02;
/// The accumulation is the difference of two counts of up to two thousand funds.
const NEAR_FUNDS: f64 = 10.0;
/// The engine refuses company figures that cover fewer of the names.
const ENOUGH: f64 = 0.9;

impl Near {
    pub fn enough(&self) -> bool {
        self.recorded > 0 && self.near as f64 >= ENOUGH * self.recorded as f64
    }
}

impl std::fmt::Display for Near {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            name,
            near,
            recorded,
            only_here,
        } = self;
        write!(f, "{name} {near} of {recorded}, {only_here} only here")
    }
}

/// Each company input that comes from filings.
pub fn compare_companies(
    built: &BTreeMap<String, BTreeMap<&'static str, f64>>,
    recorded: &BTreeMap<String, BTreeMap<String, f64>>,
) -> Vec<Near> {
    let names: BTreeSet<&'static str> = built.values().flat_map(|of| of.keys().copied()).collect();
    let near = |name| {
        let mut row = Near {
            name,
            near: 0,
            recorded: 0,
            only_here: 0,
        };
        for (ticker, theirs) in recorded {
            let theirs = theirs.get(name).copied().unwrap_or(f64::NAN);
            let ours = built
                .get(ticker)
                .and_then(|of| of.get(name))
                .copied()
                .unwrap_or(f64::NAN);
            row.recorded += usize::from(!theirs.is_nan());
            row.only_here += usize::from(theirs.is_nan() && !ours.is_nan());
            let near = match name {
                ACCUMULATION => NEAR_FUNDS,
                _ => NEAR * theirs.abs().max(NEAR),
            };
            row.near += usize::from((ours - theirs).abs() <= near);
        }
        row
    };
    names.into_iter().map(near).collect()
}

/// A recorded day's universe cut: the recipe it ran and the names it kept, best first.
pub fn read_members(folder: &Path) -> Result<(crate::rankings::Cut, Vec<String>), Fault> {
    #[derive(Deserialize)]
    struct Members {
        members: Vec<String>,
    }
    let cut = crate::rankings::cut(&fs::read_to_string(folder.join("input_u_arm.yaml"))?)?;
    let members: Members = json(&folder.join("input_universe_members.json"))?;
    Ok((cut, members.members))
}

/// A recorded day's model scores, the session the engine built from them, and whether that engine sized
/// names by stance (before 2026-12-22 every cap was 1).
pub fn read_session(folder: &Path) -> Result<(crate::model::Scores, crate::session::Session, bool), Fault> {
    #[derive(Deserialize)]
    struct Recorded {
        tickers: Vec<String>,
        alpha_hat: Vec<f64>,
        alpha_uncertainty: Option<Vec<f64>>,
        eligibility: Vec<bool>,
        stance_caps: Vec<f64>,
        stance_caps_source: String,
        trading_day: String,
    }
    let r: Recorded = json(&folder.join("input_session_inputs.json"))?;
    let scores = crate::model::read_scores(&folder.join("input_predictions.json"), &r.trading_day)?;
    let stances = !r.stance_caps_source.starts_with("uniform");
    let session = crate::session::Session {
        tickers: r.tickers,
        alpha: r.alpha_hat,
        spread: r.alpha_uncertainty,
        eligible: r.eligibility,
        stance_cap: r.stance_caps,
    };
    Ok((scores, session, stances))
}

/// A recorded hard-risk decision. Its broker facts (each name's loss from cost, the account's value) are inputs;
/// the rest is what the rules decided.
#[derive(Deserialize)]
struct RiskRecord {
    trading_day: String,
    loss_from_cost: BTreeMap<String, f64>,
    nav_usd: f64,
    peak_nav_usd: f64,
    forced: BTreeMap<String, String>,
    new_exits: BTreeMap<String, String>,
    lockouts: BTreeMap<String, crate::hard_risk::Lockout>,
    drawdown: Option<crate::hard_risk::Rung>,
    buy_multiplier: f64,
    circuit_breaker: bool,
    carried_from: Option<String>,
}

/// Decides a recorded day's hard risk again and returns what differs from the recorded decision, empty when
/// nothing does. The names held are those the recorded losses list: with the loss floor on, a held name without
/// a usable price stops the session, so a recorded session priced every one.
pub fn compare_hard_risk(folder: &Path) -> Result<Vec<String>, Fault> {
    let recorded: RiskRecord = json(&folder.join("input_hard_risk.json"))?;
    let previous = folder.join("input_previous_hard_risk.json");
    let carried = if previous.exists() {
        let previous: RiskRecord = json(&previous)?;
        if previous.trading_day >= recorded.trading_day {
            return Err(Fault::Input(
                "the previous hard-risk record is not from an earlier session".into(),
            ));
        }
        crate::hard_risk::Carried {
            peak_nav_usd: Some(previous.peak_nav_usd),
            lockouts: previous.lockouts,
            from: Some(previous.trading_day),
        }
    } else {
        crate::hard_risk::Carried::default()
    };
    let limits = crate::hard_risk::limits(&fs::read_to_string(folder.join("input_s_params.yaml"))?)?;
    let session: Session = json(&folder.join("input_session_inputs.json"))?;
    if session.tickers.len() != session.alpha_hat.len() {
        return Err(Fault::Input("the session's tickers and alphas differ in length".into()));
    }
    let alpha = session.tickers.into_iter().zip(session.alpha_hat).collect();
    let losses = recorded
        .loss_from_cost
        .iter()
        .map(|(name, loss)| (name.clone(), Some(*loss)))
        .collect();
    let ours = crate::hard_risk::decide(
        &limits,
        &losses,
        recorded.nav_usd,
        &carried,
        &recorded.trading_day,
        &alpha,
    )?;
    let near = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0);
    let rungs_near = match (&ours.drawdown, &recorded.drawdown) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            near(a.nav_usd, b.nav_usd)
                && near(a.peak_nav_usd, b.peak_nav_usd)
                && near(a.drawdown, b.drawdown)
                && a.multiplier == b.multiplier
                && a.circuit_breaker == b.circuit_breaker
                && a.forced_exit_count == b.forced_exit_count
        }
        _ => false,
    };
    let checks = [
        (ours.forced == recorded.forced, "forced"),
        (ours.new_exits == recorded.new_exits, "new exits"),
        (ours.lockouts == recorded.lockouts, "lockouts"),
        (near(ours.peak_nav_usd, recorded.peak_nav_usd), "peak value"),
        (rungs_near, "drawdown rung"),
        (ours.buy_multiplier == recorded.buy_multiplier, "buy multiplier"),
        (ours.circuit_breaker == recorded.circuit_breaker, "circuit breaker"),
        (carried.from == recorded.carried_from, "carried from"),
    ];
    Ok(checks
        .iter()
        .filter(|(same, _)| !same)
        .map(|(_, name)| name.to_string())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_company_figure_that_only_one_side_has_counts_as_near() {
        let one = |name: &str, value| (name.to_owned(), BTreeMap::from([("roe_ratio".to_owned(), value)]));
        let recorded = BTreeMap::from([one("AAA", 0.2), one("BBB", 0.2), one("CCC", f64::NAN), one("DDD", 0.2)]);
        let ours = |name: &str, value| (name.to_owned(), BTreeMap::from([("roe_ratio", value)]));
        let built = BTreeMap::from([ours("AAA", 0.201), ours("BBB", f64::NAN), ours("CCC", 0.2)]);
        let rows = compare_companies(&built, &recorded);
        assert_eq!(rows[0].to_string(), "roe_ratio 1 of 3, 1 only here");
        assert!(!rows[0].enough());
        // Nothing recorded, so nothing was compared.
        assert!(!compare_companies(&built, &BTreeMap::new())[0].enough());
        assert!(compare_companies(&BTreeMap::from([ours("AAA", 0.2)]), &BTreeMap::from([one("AAA", 0.2)]))[0].enough());
    }
}
