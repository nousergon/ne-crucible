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

/// Text columns, then number columns, row by row.
fn table(file: &Path, texts: &[&str], number: &str) -> Result<Vec<(Vec<String>, f64)>, Fault> {
    let wrong = |what: &str| Fault::Input(format!("{} has no usable {what}", file.display()));
    let reader = ParquetRecordBatchReaderBuilder::try_new(File::open(file)?)?;
    let wanted = texts.iter().chain([&number]).copied();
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
        let numbers = column(number, &DataType::Float64)?;
        let numbers = numbers.as_primitive::<Float64Type>();
        for row in (0..batch.num_rows()).filter(|row| numbers.is_valid(*row) && !numbers.value(*row).is_nan()) {
            let words = words
                .iter()
                .map(|word| word.as_string::<i32>().value(row).to_owned())
                .collect();
            rows.push((words, numbers.value(row)));
        }
    }
    Ok(rows)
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
    let session: Session = json(&folder.join("input_session_inputs.json"))?;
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

    let mut volumes = BTreeMap::new();
    for (words, volume) in table(
        &folder.join("input_features.parquet"),
        &["ticker"],
        "dollar_volume_20d_raw",
    )? {
        volumes.extend(words.into_iter().map(|ticker| (ticker, volume)));
    }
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
        let ours = match row.price {
            Some(price) => trade(weight, row.previous_shares.unwrap_or(0), price, record),
            // Cash and the benchmark have no price, and nobody trades them. Another name without one wasn't wanted.
            None if weight == 0.0 || sentinels.contains(&row.ticker) => 0,
            None => i64::MAX,
        };
        let theirs = row.trade_shares.unwrap_or(0);
        comparison.orders += usize::from(theirs != 0);
        let off = ours.saturating_sub(theirs).abs();
        comparison.most_shares_off = comparison.most_shares_off.max(off);
        if off > 1 || (ours == 0) != (theirs == 0) {
            comparison.differences.push(format!("{name} {ours} not {theirs}"));
        }
    }
    comparison
}
