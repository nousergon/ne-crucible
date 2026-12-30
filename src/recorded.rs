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
    Fault, company,
    features::{Bar, Company, Features, Funds, VOLUME},
    lineup::{Known, Lineup, lineup},
    orders::shares,
    portfolio::{Book, Stock},
    settings::{self, Recipe, Settings},
};

const CASH: &str = "cash";
const FILES_JSON: &str = "files.json";
const SHA256_PREFIX: &str = "sha256:";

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

/// Checks every file `files.json` names with a SHA-256 against the day folder.
pub fn check_files(folder: &Path) -> Result<(), Fault> {
    #[derive(Deserialize)]
    struct Manifest {
        #[serde(rename = "book_day")]
        _book_day: String,
        #[serde(rename = "session_day")]
        _session_day: String,
        files: BTreeMap<String, String>,
    }
    let bytes = match fs::read(folder.join(FILES_JSON)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Fault::Input("files.json is missing".into()));
        }
        Err(error) => return Err(Fault::File(error)),
    };
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    for (name, source) in manifest.files {
        if !plain_file_name(&name) {
            return Err(Fault::Input("files.json has a file name outside the folder".into()));
        }
        let Some(expected) = sha256_in(&source) else {
            continue;
        };
        let bytes = match fs::read(folder.join(&name)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Fault::Input(format!("{name} is missing")));
            }
            Err(error) => return Err(Fault::File(error)),
        };
        if sha256_hex(&bytes)? != expected {
            return Err(Fault::Input(format!("{name} does not match files.json")));
        }
    }
    Ok(())
}

/// Whether `name` is one component directly inside the day folder.
fn plain_file_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none()
}

/// The SHA-256 digest in a `files.json` value, if it names one.
fn sha256_in(value: &str) -> Option<String> {
    for (at, _) in value.match_indices(SHA256_PREFIX) {
        let rest = &value[at + SHA256_PREFIX.len()..];
        let Some(digest) = rest.get(..64) else {
            continue;
        };
        if digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            && rest.as_bytes().get(64).is_none_or(|byte| !byte.is_ascii_hexdigit())
        {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

/// SHA-256 from the system's `sha256sum` rather than a local implementation; the `sha2` crate is not available here.
fn sha256_hex(bytes: &[u8]) -> Result<String, Fault> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Fault::Input("sha256sum is not available".into()))?;
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| Fault::Input("sha256sum has no input".into()))?;
    input.write_all(bytes)?;
    drop(input);
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(Fault::Input("sha256sum failed".into()));
    }
    let digest = String::from_utf8_lossy(&output.stdout);
    let digest = digest.split_whitespace().next().unwrap_or_default();
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Fault::Input("sha256sum gave no digest".into()));
    }
    Ok(digest.to_ascii_lowercase())
}

/// Text columns and number columns, row by row. A missing text is empty, a missing number NaN.
/// One table row: its text cells, then its number cells.
pub(crate) type Cells = (Vec<String>, Vec<f64>);

pub(crate) fn rows(file: &Path, texts: &[&str], numbers: &[&str]) -> Result<Vec<Cells>, Fault> {
    // Days, times and yes or no are read as numbers too.
    let right = |name: &str, kind: &DataType| {
        texts.contains(&name) || kind.is_numeric() || kind.is_temporal() || *kind == DataType::Boolean
    };
    rows_of(File::open(file)?, texts, numbers, right).map_err(|fault| match fault {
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
    let small = held > 0 && wanted > 0 && (wanted - held).abs() as f64 * price < band;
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

    const A_JSON_SHA256: &str = "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a";

    fn temp_folder() -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("ne-crucible-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        folder
    }

    fn manifest(files: &str) -> String {
        format!(r#"{{"book_day":"2026-01-02","session_day":"2026-01-02","files":{files}}}"#)
    }

    fn write_manifest(folder: &Path, files: &str) {
        fs::write(folder.join(FILES_JSON), manifest(files)).unwrap();
    }

    #[test]
    fn a_listed_hash_that_matches_passes() {
        let folder = temp_folder();
        fs::write(folder.join("a.json"), "{}").unwrap();
        write_manifest(&folder, &format!(r#"{{"a.json":"{SHA256_PREFIX}{A_JSON_SHA256}"}}"#));
        assert!(check_files(&folder).is_ok());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_changed_file_does_not_match_its_listed_hash() {
        let folder = temp_folder();
        fs::write(folder.join("a.json"), "{]}").unwrap();
        write_manifest(&folder, &format!(r#"{{"a.json":"{SHA256_PREFIX}{A_JSON_SHA256}"}}"#));
        let fault = check_files(&folder).unwrap_err().to_string();
        fs::remove_dir_all(folder).unwrap();
        assert_eq!(fault, "a.json does not match files.json");
    }

    #[test]
    fn a_missing_listed_file_is_named() {
        let folder = temp_folder();
        write_manifest(&folder, &format!(r#"{{"a.json":"{SHA256_PREFIX}{A_JSON_SHA256}"}}"#));
        let fault = check_files(&folder).unwrap_err().to_string();
        fs::remove_dir_all(folder).unwrap();
        assert_eq!(fault, "a.json is missing");
    }

    #[test]
    fn a_valid_hash_after_an_earlier_sha256_word_is_checked() {
        let folder = temp_folder();
        fs::write(folder.join("a.json"), "{]}").unwrap();
        write_manifest(
            &folder,
            &format!(r#"{{"a.json":"source sha256:not-a-hash {SHA256_PREFIX}{A_JSON_SHA256}"}}"#),
        );
        let fault = check_files(&folder).unwrap_err().to_string();
        fs::remove_dir_all(folder).unwrap();
        assert_eq!(fault, "a.json does not match files.json");
    }

    #[test]
    fn a_file_name_outside_the_folder_is_refused() {
        let folder = temp_folder();
        write_manifest(&folder, &format!(r#"{{"../a.json":"{SHA256_PREFIX}{A_JSON_SHA256}"}}"#));
        let fault = check_files(&folder).unwrap_err().to_string();
        fs::remove_dir_all(folder).unwrap();
        assert_eq!(fault, "files.json has a file name outside the folder");
    }

    #[test]
    fn a_manifest_without_its_days_is_refused() {
        let folder = temp_folder();
        fs::write(folder.join(FILES_JSON), r#"{"files":{}}"#).unwrap();
        assert!(check_files(&folder).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_version_value_is_not_checked() {
        let folder = temp_folder();
        write_manifest(&folder, r#"{"a.json":"version 7 of 2026-01-01"}"#);
        assert!(check_files(&folder).is_ok());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_folder_without_files_json_fails() {
        let folder = temp_folder();
        let fault = check_files(&folder).unwrap_err().to_string();
        fs::remove_dir_all(folder).unwrap();
        assert_eq!(fault, "files.json is missing");
    }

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
}
