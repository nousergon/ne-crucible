//! Reads a recorded day of the engine this replaces (what it was given, and the book it made) and compares.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::{self, File},
    path::{Component, Path},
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
struct Files {
    #[serde(rename = "book_day")]
    _book_day: String,
    #[serde(rename = "session_day")]
    _session_day: String,
    files: BTreeMap<String, String>,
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

/// Checks each hashed file in a day folder against its `files.json` before a step reads it.
pub fn check(folder: &Path) -> Result<(), Fault> {
    let file = folder.join("files.json");
    let manifest: Files = match fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(Fault::Input("files.json is missing".into()));
        }
        Err(error) => return Err(error.into()),
    };
    for (name, value) in &manifest.files {
        if !is_file_name(name) {
            return Err(Fault::Input("files.json has an invalid file name".into()));
        }
        let Some(expected) = recorded_hash(value) else {
            continue;
        };
        let bytes = match fs::read(folder.join(name)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Fault::Input(format!("{name} is missing")));
            }
            Err(error) => return Err(error.into()),
        };
        if !sha256_hex(&bytes).eq_ignore_ascii_case(expected) {
            return Err(Fault::Input(format!("{name} does not match files.json")));
        }
    }
    Ok(())
}

/// Whether a manifest key is one file name in the day folder, not a path.
fn is_file_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        parts.next(),
        Some(Component::Normal(part)) if part == OsStr::new(name) && parts.next().is_none()
    )
}

/// The hash in a `files.json` value, when it names one instead of a version.
fn recorded_hash(value: &str) -> Option<&str> {
    const PREFIX: &str = "sha256:";
    let mut rest = value;
    while let Some(at) = rest.find(PREFIX) {
        rest = &rest[at + PREFIX.len()..];
        if let Some(hash) = rest.get(..64)
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Some(hash);
        }
    }
    None
}

fn sha256_hex(data: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for byte in sha256(data) {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let (chunks, remainder) = data.as_chunks::<64>();
    for chunk in chunks {
        compress(&mut state, chunk);
    }
    let mut block = [0u8; 64];
    block[..remainder.len()].copy_from_slice(remainder);
    block[remainder.len()] = 0x80;
    if remainder.len() >= 56 {
        compress(&mut state, &block);
        block = [0u8; 64];
    }
    let bits = (data.len() as u64).wrapping_mul(8);
    block[56..64].copy_from_slice(&bits.to_be_bytes());
    compress(&mut state, &block);
    let mut out = [0u8; 32];
    for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *chunk = word.to_be_bytes();
    }
    out
}

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    const ROUND: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut words = [0u32; 64];
    for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_be_bytes(*bytes);
    }
    for i in 16..64 {
        let s0 = words[i - 15].rotate_right(7) ^ words[i - 15].rotate_right(18) ^ (words[i - 15] >> 3);
        let s1 = words[i - 2].rotate_right(17) ^ words[i - 2].rotate_right(19) ^ (words[i - 2] >> 10);
        words[i] = words[i - 16]
            .wrapping_add(s0)
            .wrapping_add(words[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for (&word, &constant) in words.iter().zip(&ROUND) {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(constant)
            .wrapping_add(word);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    let add = [a, b, c, d, e, f, g, h];
    for (word, extra) in state.iter_mut().zip(add) {
        *word = word.wrapping_add(extra);
    }
}

/// Text columns and number columns, row by row. A missing text is empty, a missing number NaN.
/// One table row: its text cells, then its number cells.
type Cells = (Vec<String>, Vec<f64>);

fn rows(file: &Path, texts: &[&str], numbers: &[&str]) -> Result<Vec<Cells>, Fault> {
    let wrong = |what: &str| Fault::Input(format!("{} has no usable {what}", file.display()));
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(file)?)?;
    let wanted = texts.iter().chain(numbers).copied();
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
    let mut bars = Vec::new();
    for (words, values) in rows(
        &folder.join("input_panel.parquet"),
        &["trading_day", "ticker"],
        &["high_raw", "low_raw", "close_raw", "volume_raw"],
    )? {
        let ([on, ticker], [high, low, close, volume]) = (
            <[String; 2]>::try_from(words).map_err(|_| Fault::Input("two text columns".into()))?,
            <[f64; 4]>::try_from(values).map_err(|_| Fault::Input("four number columns".into()))?,
        );
        if !departed.contains(&ticker) {
            bars.push(Bar {
                day: on,
                ticker,
                high,
                low,
                close,
                volume,
            });
        }
    }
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
    use std::path::PathBuf;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ne-crucible-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest(dir: &Path, files: &str) {
        let text = format!(r#"{{"book_day":"2026-01-02","session_day":"2026-01-02","files":{files}}}"#);
        fs::write(dir.join("files.json"), text).unwrap();
    }

    #[test]
    fn a_file_that_matches_its_listed_hash() {
        let dir = folder("hash-match");
        fs::write(dir.join("a.json"), "{}").unwrap();
        manifest(
            &dir,
            r#"{"a.json":"sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"}"#,
        );
        assert!(check(&dir).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_changed_by_one_byte() {
        let dir = folder("hash-differs");
        fs::write(dir.join("a.json"), "{]").unwrap();
        manifest(
            &dir,
            r#"{"a.json":"sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"}"#,
        );
        let error = check(&dir).unwrap_err().to_string();
        assert!(error.contains("a.json"), "{error}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_versioned_file_is_not_checked() {
        let dir = folder("versioned");
        fs::write(dir.join("a.json"), "anything").unwrap();
        manifest(&dir, r#"{"a.json":"version 7 of 2026-01-02"}"#);
        assert!(check(&dir).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_manifest_missing_its_days_is_refused() {
        let dir = folder("no-days");
        fs::write(dir.join("files.json"), r#"{"files":{}}"#).unwrap();
        assert!(check(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_manifest_name_that_leaves_the_folder_is_refused() {
        let root = folder("path-escape");
        let day = root.join("day");
        fs::create_dir(&day).unwrap();
        fs::write(root.join("outside.json"), "{}").unwrap();
        manifest(
            &day,
            r#"{"../outside.json":"sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"}"#,
        );
        let error = check(&day).unwrap_err().to_string();
        assert!(!error.contains("outside.json"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_hash_after_an_earlier_sha256_label_is_checked() {
        let dir = folder("later-hash");
        fs::write(dir.join("a.json"), "{]").unwrap();
        manifest(
            &dir,
            r#"{"a.json":"source sha256:nothex sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a"}"#,
        );
        let error = check(&dir).unwrap_err().to_string();
        assert!(error.contains("a.json"), "{error}");
        fs::remove_dir_all(dir).unwrap();
    }
}
