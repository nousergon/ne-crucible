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
use parquet::{
    arrow::{ProjectionMask, arrow_reader::ParquetRecordBatchReaderBuilder},
    file::reader::ChunkReader,
};
use serde::{Deserialize, de::DeserializeOwned};

use crate::{
    Fault,
    calendar::Date,
    company,
    features::{Bar, Company, Features, Funds, VOLUME},
    lineup::{Known, Lineup, lineup},
    opening::{Notes, Position},
    orders::{ByName, shares, too_small},
    portfolio::{Book, Stock},
    settings::{self, Recipe, Settings},
};

const CASH: &str = "cash";

#[derive(Deserialize)]
struct Session {
    tickers: Vec<String>,
    alpha_hat: Vec<f64>,
    alpha_uncertainty: Option<Vec<f64>>,
    eligibility: Vec<bool>,
    stance_caps: Vec<f64>,
}

impl From<Session> for crate::session::Session {
    fn from(of: Session) -> Self {
        Self {
            tickers: of.tickers,
            alpha: of.alpha_hat,
            spread: of.alpha_uncertainty,
            eligible: of.eligibility,
            stance_cap: of.stance_caps,
        }
    }
}

#[derive(Deserialize)]
struct HardRisk {
    buy_multiplier: f64,
    forced: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RecordedBook {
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
    /// The oldest days have neither of these.
    #[serde(default)]
    aim_adjustment: Option<Adjusted>,
    #[serde(default)]
    rebalance_band: Option<Band>,
}

#[derive(Deserialize)]
struct Adjusted {
    entries_deferred: Vec<String>,
}

#[derive(Deserialize)]
struct Band {
    held: Vec<Kept>,
}

#[derive(Deserialize)]
struct Kept {
    ticker: String,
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
    /// Names with a step that was too small for a trade, if the day says.
    left_out: Option<BTreeSet<String>>,
}

fn json<T: DeserializeOwned>(file: &Path) -> Result<T, Fault> {
    Ok(serde_json::from_slice(&fs::read(file)?)?)
}

/// Text columns and number columns, row by row. A missing text is empty, a missing number NaN.
/// One table row: its text cells, then its number cells.
pub(crate) type Cells = (Vec<String>, Vec<f64>);

pub(crate) fn rows(file: &Path, texts: &[&str], numbers: &[&str]) -> Result<Vec<Cells>, Fault> {
    rows_with(file, texts, numbers, |_, _| true)
}

/// Only the rows that `keep` says yes to. It sees each of them before a text is made of its cells, because in a large table
/// that takes most of the time.
pub(crate) fn rows_with(
    file: &Path,
    texts: &[&str],
    numbers: &[&str],
    keep: impl FnMut(&[&str], &[f64]) -> bool,
) -> Result<Vec<Cells>, Fault> {
    // Days, times and yes or no are read as numbers too.
    let right = |name: &str, kind: &DataType| {
        texts.contains(&name) || kind.is_numeric() || kind.is_temporal() || *kind == DataType::Boolean
    };
    cells(File::open(file)?, texts, numbers, right, keep).map_err(|fault| match fault {
        Fault::Input(what) => Fault::Input(format!("{} {what}", file.display())),
        fault => fault,
    })
}

/// The same for a table that needs no file. Each column must be of a kind that is `right` for it, because a cast
/// makes a text of any kind, and of a text that is no number a gap.
pub(crate) fn rows_of<T: ChunkReader + 'static>(
    table: T,
    texts: &[&str],
    numbers: &[&str],
    right: impl Fn(&str, &DataType) -> bool,
) -> Result<Vec<Cells>, Fault> {
    cells(table, texts, numbers, right, |_, _| true)
}

fn cells<T: ChunkReader + 'static>(
    table: T,
    texts: &[&str],
    numbers: &[&str],
    right: impl Fn(&str, &DataType) -> bool,
    mut keep: impl FnMut(&[&str], &[f64]) -> bool,
) -> Result<Vec<Cells>, Fault> {
    let wrong = |what: &str| Fault::Input(format!("has no unambiguous usable {what}"));
    let reader = ParquetRecordBatchReaderBuilder::try_new(table)?;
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
    for name in wanted.clone() {
        if !right(name, reader.schema().field_with_name(name)?.data_type()) {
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
        let words: Vec<_> = words.iter().map(|word| word.as_string::<i32>()).collect();
        let values: Vec<_> = values.iter().map(|value| value.as_primitive::<Float64Type>()).collect();
        let (mut texts, mut numbers) = (Vec::new(), Vec::new());
        for row in 0..batch.num_rows() {
            texts.clear();
            texts.extend(words.iter().map(|of| if of.is_valid(row) { of.value(row) } else { "" }));
            numbers.clear();
            numbers.extend(
                values
                    .iter()
                    .map(|of| if of.is_valid(row) { of.value(row) } else { f64::NAN }),
            );
            if keep(&texts, &numbers) {
                rows.push((texts.iter().map(|text| (*text).to_owned()).collect(), numbers.clone()));
            }
        }
    }
    Ok(rows)
}

pub fn read(folder: &Path) -> Result<Record, Fault> {
    let session: Session = json(&folder.join("input_session_inputs.json"))?;
    let mut volumes = BTreeMap::new();
    for (words, volume) in rows(&folder.join("input_features.parquet"), &["ticker"], &[VOLUME])? {
        let volume = volume.first().copied().filter(|volume| !volume.is_nan());
        volumes.extend(words.into_iter().zip(volume));
    }
    assemble(folder, &session.into(), &volumes)
}

/// A recorded day with the session and the features built here in place of the recorded ones: the book's
/// other inputs (the book held, prices, hard-risk decision, settings) are the recorded ones.
pub fn read_built(folder: &Path, built: &crate::session::Session, features: &Features) -> Result<Record, Fault> {
    assemble(folder, built, &features.volumes()?)
}

/// A recorded day around a session and the day's volumes.
fn assemble(
    folder: &Path,
    session: &crate::session::Session,
    volumes: &BTreeMap<String, f64>,
) -> Result<Record, Fault> {
    let risk: HardRisk = json(&folder.join("input_hard_risk.json"))?;
    let book: RecordedBook = json(&folder.join("result_order_book.json"))?;
    let settings = settings::settings(&fs::read_to_string(folder.join("input_s_params.yaml"))?)?;
    let recipe = settings::recipe(&fs::read_to_string(folder.join("input_s_arm.yaml"))?)?;
    let cash = book.rows.iter().find(|row| row.action == CASH).map(|row| &row.ticker);
    let cash = cash.ok_or_else(|| Fault::Input("the recorded book has no cash".into()))?;
    let held = book.rows.iter().map(|row| (row.ticker.clone(), row.previous_weight));
    let solved = book.optimizer.solved;
    let left_out = match (solved.aim_adjustment, solved.rebalance_band) {
        (Some(adjusted), Some(band)) => {
            let kept = band.held.into_iter().map(|of| of.ticker);
            Some(kept.chain(adjusted.entries_deferred).collect())
        }
        (None, None) => None,
        _ => {
            return Err(Fault::Input(
                "the recorded book says only a part of what it left out".into(),
            ));
        }
    };
    let churn = &solved.churn_controls;
    let mut ages: BTreeMap<String, u32> = churn
        .protected
        .iter()
        .chain(&churn.released)
        .filter_map(|age| Some((age.ticker.clone(), age.held_sessions?)))
        .collect();
    let since = book
        .rows
        .iter()
        .filter_map(|row| Some((row.ticker.clone(), row.held_sessions?.checked_sub(1)?)));
    ages.extend(since.filter(|(_, age)| *age > 0));
    let bars = panel_rows(&folder.join("input_panel.parquet"), None)?;
    let known = Known {
        day: folder.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
        session,
        held: &held.collect(),
        ages: &ages,
        min_hold: settings.min_hold_days,
        forced: &risk.forced.into_keys().collect(),
        volumes,
        bars: &bars.into_iter().map(|(bar, _)| bar).collect::<Vec<_>>(),
        benchmark: &recipe.benchmark,
        cash,
    };
    let Lineup { names, stocks, returns } = lineup(&known)?;
    Ok(Record {
        names,
        stocks,
        returns,
        settings,
        recipe,
        notional: book.portfolio_notional_usd,
        buying: risk.buy_multiplier,
        rows: book.rows,
        left_out,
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
    let wanted = shares(weight * record.notional, price) as i64;
    let band = record.settings.rebalance_band_pct.unwrap_or(0.0) * record.notional;
    let small = u64::try_from(held).is_ok_and(|held| too_small(wanted as u64, held, price, band));
    if small { 0 } else { wanted - held }
}

/// Compares the book built for a recorded day, in the order of `record.names`, with its recorded one.
pub fn compare(record: &Record, built: &Book) -> Comparison {
    let weights: BTreeMap<&str, f64> = record
        .names
        .iter()
        .map(String::as_str)
        .zip(built.weights.iter().copied())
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
    if let Some(theirs) = &record.left_out {
        let steps = record.names.iter().zip(&built.left_out);
        let ours: BTreeSet<&String> = steps.filter(|(_, step)| **step != 0.0).map(|(name, _)| name).collect();
        for name in ours.symmetric_difference(&theirs.iter().collect()) {
            comparison.differences.push(format!("{name} left out only by one"));
        }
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
                values: company::ALL.iter().map(|n| (*n, pick(n))).collect(),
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
    crate::model::columns().filter(|c| *c != crate::model::SECTOR).collect()
}

/// How each feature built here compares with the recorded one: the largest difference, relative to the value
/// where it is above 1, and the names where only one side has a value.
/// The recorded accumulation column. A replay reads it as an input, because the records keep no fund counts.
const ACCUMULATION: &str = "institutional_accumulation_raw";

/// The columns a replay of recorded days reads as inputs. They come back unchanged, so they prove nothing and
/// are not compared.
pub fn replay_inputs() -> Vec<&'static str> {
    company::ALL.iter().copied().chain([ACCUMULATION]).collect()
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
        #[serde(flatten)]
        session: Session,
        stance_caps_source: String,
        trading_day: String,
    }
    let r: Recorded = json(&folder.join("input_session_inputs.json"))?;
    let scores = crate::model::read_scores(&folder.join("input_predictions.json"), &r.trading_day)?;
    let stances = !r.stance_caps_source.starts_with("uniform");
    Ok((scores, r.session.into(), stances))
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

/// What the record says of the account before a session, beside the rest of the book.
#[derive(Deserialize)]
struct Morning {
    trading_day: String,
    session_date: String,
    rows: Vec<Opened>,
}

#[derive(Deserialize)]
struct Opened {
    ticker: String,
    previous_shares: Option<i64>,
    avg_cost_usd: Option<f64>,
    share_price_usd: Option<f64>,
    held_sessions: Option<u32>,
}

/// What the engine this replaces had before the session of `day`, `before` being the one before it: cash, holdings at the
/// prices of that moment, and the notes that go with them. `folder` has three of its records: the order book that it made
/// for the session, the hard-risk decision of the same morning, and that of an earlier one.
pub fn opening(folder: &Path, before: Date, day: Date) -> Result<(f64, ByName<Position>, Notes), Fault> {
    let wrong = |what: &str| Fault::Input(format!("the recorded morning {what}"));
    let book: Morning = json(&folder.join("order_book.json"))?;
    let risk: RiskRecord = json(&folder.join("hard_risk.json"))?;
    let last: RiskRecord = json(&folder.join("previous_hard_risk.json"))?;
    let known = before.to_string();
    if book.session_date != day.to_string() || book.trading_day != known || risk.trading_day != known {
        return Err(wrong("is of another session"));
    }
    if Date::parse(&last.trading_day)? >= before || risk.carried_from.as_ref() != Some(&last.trading_day) {
        return Err(wrong("doesn't carry on from the earlier decision given"));
    }
    let (mut positions, mut since, mut worth) = (ByName::new(), BTreeMap::new(), 0.0);
    for of in book.rows {
        let Some(shares) = of.previous_shares.filter(|shares| *shares != 0) else {
            continue;
        };
        let shares = u64::try_from(shares).map_err(|_| wrong("has a name sold short"))?;
        let priced = of.avg_cost_usd.zip(of.share_price_usd);
        let (cost, price) = priced.ok_or_else(|| wrong("has a holding without a cost or a price"))?;
        worth += shares as f64 * price;
        // It counts the session itself too. One that the session before bought isn't in its notes.
        let bought = match of.held_sessions {
            Some(0 | 1) => return Err(wrong("has a holding of before the session that it says came with it")),
            Some(sessions) => Some(earlier(day, sessions - 1)?),
            None => None,
        };
        if bought != Some(before) {
            since.insert(of.ticker.clone(), bought);
        }
        if positions.insert(of.ticker, Position { shares, cost, price }).is_some() {
            return Err(wrong("names a holding twice"));
        }
    }
    // The decision lists what was held by itself. A holding that the book leaves out would count as cash.
    if !positions.keys().eq(risk.loss_from_cost.keys()) {
        return Err(wrong("has other holdings in its book than in its hard-risk decision"));
    }
    let notes = Notes {
        day: before,
        peak: last.peak_nav_usd,
        lockouts: last.lockouts,
        since,
    };
    Ok((risk.nav_usd - worth, positions, notes))
}

/// The day so many sessions before `day`.
fn earlier(day: Date, sessions: u32) -> Result<Date, Fault> {
    let mut on = day;
    for _ in 0..sessions {
        on = on.session_before()?;
    }
    Ok(on)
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
    use std::sync::Arc;

    use arrow::{
        array::{ArrayRef, DictionaryArray, Float64Array, RecordBatch, StringArray},
        datatypes::Int32Type,
    };
    use parquet::arrow::ArrowWriter;

    use super::*;

    #[test]
    fn a_text_where_a_number_belongs_passes_for_a_gap() {
        let file = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let texts = ["1.5", "none"];
        let columns: [(ArrayRef, bool); 3] = [
            (Arc::new(Float64Array::from(vec![Some(1.5), None])), true),
            (Arc::new(StringArray::from_iter_values(texts)), false),
            (
                Arc::new(texts.into_iter().collect::<DictionaryArray<Int32Type>>()),
                false,
            ),
        ];
        for (column, right) in columns {
            let table = RecordBatch::try_from_iter([("price", column)]).unwrap();
            let mut writer = ArrowWriter::try_new(File::create(&file).unwrap(), table.schema(), None).unwrap();
            writer.write(&table).unwrap();
            writer.close().unwrap();
            assert_eq!(rows(&file, &[], &["price"]).is_ok(), right);
        }
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_recorded_morning_of_another_day_or_with_other_ages_opens_the_day() {
        let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&folder).unwrap();
        let risk = |day: &str, from: &str, held: &[&str], worth: f64| {
            let losses: BTreeMap<_, _> = held.iter().map(|name| (*name, 0.0)).collect();
            serde_json::json!({"trading_day": day, "loss_from_cost": losses, "nav_usd": worth, "peak_nav_usd": 2000.0,
                "forced": {}, "new_exits": {}, "drawdown": null, "buy_multiplier": 1.0, "circuit_breaker": false,
                "lockouts": {"OUT": {"exit_day": "2026-03-02", "reason": "", "through": "2026-03-04"}}, "carried_from": from})
        };
        let row = |name: &str, shares: Option<i64>, sessions: Option<u32>| {
            serde_json::json!({"ticker": name, "previous_shares": shares, "avg_cost_usd": 8.0, "share_price_usd": 10.0,
                "held_sessions": sessions})
        };
        let write = |name: &str, what: serde_json::Value| fs::write(folder.join(name), what.to_string()).unwrap();
        let book = |rows: Vec<serde_json::Value>| serde_json::json!({"trading_day": "2026-03-03", "session_date": "2026-03-04", "rows": rows});
        let held = ["LAST", "OLD", "UNKNOWN"];
        write("hard_risk.json", risk("2026-03-03", "2026-03-02", &held, 1500.0));
        write("previous_hard_risk.json", risk("2026-03-02", "2026-02-27", &[], 9.0));
        let rows = vec![
            row("LAST", Some(20), Some(2)),
            row("OLD", Some(30), Some(4)),
            row("UNKNOWN", Some(50), None),
            row("NEVER", Some(0), None),
            row("FUND", None, None),
        ];
        write("order_book.json", book(rows));
        let (before, day) = (Date::parse("2026-03-03").unwrap(), Date::parse("2026-03-04").unwrap());
        let (cash, positions, notes) = opening(&folder, before, day).unwrap();
        assert_eq!((cash, positions.len(), positions["OLD"].cost), (500.0, 3, 8.0));
        assert!((notes.peak, notes.lockouts.len()) == (2000.0, 1));
        // The session before bought LAST, so its notes don't have it. Three sessions ago was the Friday.
        let friday = Some(Date::parse("2026-02-27").unwrap());
        assert_eq!(
            notes.since,
            [("OLD".to_owned(), friday), ("UNKNOWN".to_owned(), None)].into()
        );

        assert!(opening(&folder, day, day.next()).is_err());
        // Another earlier decision than the one carried on from, and one that isn't earlier.
        for (from, last) in [("2026-03-02", "2026-02-27"), ("2026-03-03", "2026-03-03")] {
            write("hard_risk.json", risk("2026-03-03", from, &held, 1500.0));
            write("previous_hard_risk.json", risk(last, "2026-02-26", &[], 9.0));
            assert!(opening(&folder, before, day).is_err());
        }
        write("hard_risk.json", risk("2026-03-03", "2026-03-02", &["A"], 1500.0));
        write("previous_hard_risk.json", risk("2026-03-02", "2026-02-27", &[], 9.0));
        for (rows, right) in [
            (vec![row("A", Some(1), None)], true),
            (vec![row("A", Some(-1), None)], false),
            (vec![row("A", Some(1), Some(1))], false),
            (vec![row("A", None, None)], false),
            (vec![], false),
        ] {
            write("order_book.json", book(rows));
            assert_eq!(opening(&folder, before, day).is_ok(), right);
        }
        fs::remove_dir_all(folder).unwrap();
    }
}
