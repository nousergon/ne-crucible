//! The feature cross-section of one trading day, from the daily price panel and the day's company inputs.
//!
//! A window that reaches past a name's own history gives no value, never a filled one. Every window ends on its
//! row's own day, so a feature never looks ahead. Shifts and windows count a name's own rows, not calendar days.

use std::collections::BTreeMap;

use crate::{Fault, calendar::SESSIONS_PER_YEAR as YEAR, company};

const BETA: usize = 60;
const RESIDUAL_WINDOW: usize = 252;
const RESIDUAL_SKIP: usize = 21;
const RESIDUAL_CUMULATED: usize = RESIDUAL_WINDOW - RESIDUAL_SKIP;
const RESIDUAL_VOL: usize = 20;
const MOMENTUM_CHANGE: usize = 21;
const SMA_SHORT: usize = 50;
const SMA_LONG: usize = 200;
const RSI: usize = 14;
const MOMENTUM_SHORT: usize = 5;
const ATR: usize = 14;
const VOL_SHORT: usize = 10;
const VOL_LONG: usize = 60;
const RETURN_120D: usize = 120;
/// Guards the division of the residual momentum by its volatility.
const EPS: f64 = 1e-8;
/// Fewer funds moving than this is noise: the accumulation is 0.
const MOVING_FUNDS: f64 = 3.0;

/// Dollars traded in a day, over the last 20 days. It limits how much of a name may trade.
pub const VOLUME: &str = "dollar_volume_20d_raw";

/// How each stock moved in a session, in logarithms, with splits and dividends taken out.
pub const MOVED: &str = "return_1d_log_return";

/// One row of the daily price panel.
#[derive(Clone, Debug)]
pub struct Bar {
    pub day: String,
    pub ticker: String,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

/// What the day's company inputs give one name. A value that isn't known is NaN.
#[derive(Clone, Debug, Default)]
pub struct Company {
    pub sector: Option<String>,
    /// The other inputs read as they are, by the names in `company::ALL`.
    pub values: BTreeMap<&'static str, f64>,
    pub funds: Funds,
}

/// What is known of the funds that hold a name.
#[derive(Clone, Copy, Debug)]
pub enum Funds {
    /// How many funds raised and cut their holding last quarter. A count that isn't known is NaN.
    Counts { increasing: f64, decreasing: f64 },
    /// The accumulation itself, already netted, as a recorded features file carries it. It is then an input,
    /// and nothing about it is checked.
    Accumulation(f64),
}

impl Default for Funds {
    fn default() -> Self {
        Funds::Counts {
            increasing: NAN,
            decreasing: NAN,
        }
    }
}

/// The accumulation: the net of funds raising and cutting a holding, or 0 when too few funds moved to mean anything.
fn accumulation(funds: Funds) -> f64 {
    let Funds::Counts { increasing, decreasing } = funds else {
        let Funds::Accumulation(given) = funds else { return NAN };
        return given;
    };
    let known = |x: f64| if x.is_nan() { 0.0 } else { x };
    let net = increasing - decreasing;
    if net.is_nan() {
        NAN
    } else if known(increasing) + known(decreasing) >= MOVING_FUNDS {
        net
    } else {
        0.0
    }
}

/// The day's features: one row per name traded that day, sorted by ticker; one column per feature.
pub struct Features {
    pub day: String,
    pub tickers: Vec<String>,
    pub columns: BTreeMap<&'static str, Vec<f64>>,
}

impl Features {
    /// The dollars traded in a day of each name.
    pub fn volumes(&self) -> Result<BTreeMap<String, f64>, Fault> {
        let of = self.columns.get(VOLUME);
        let of = of.filter(|column| column.len() == self.tickers.len());
        let of = of.ok_or_else(|| Fault::Input(format!("the built features have no {VOLUME} for every name")))?;
        Ok(self.tickers.iter().cloned().zip(of.iter().copied()).collect())
    }
}

/// The pillars, as weighted within-sector percentiles of their components. `true` ranks low as better.
/// One pillar component: its column, its weight, and whether a higher value is better.
pub type Component = (&'static str, f64, bool);

pub const PILLARS: [(&str, &[Component]); 7] = [
    (
        "quality_pillar_pct",
        &[
            (company::RETURN_ON_EQUITY, 0.30, false),
            (company::DEBT_TO_EQUITY, 0.25, true),
            (company::GROSS_MARGIN, 0.25, false),
            (company::CURRENT_RATIO, 0.20, false),
        ],
    ),
    (
        "value_pillar_pct",
        &[
            (company::PRICE_TO_EARNINGS, 0.40, true),
            (company::PRICE_TO_BOOK, 0.30, true),
            (company::FREE_CASH_YIELD, 0.30, false),
        ],
    ),
    (
        "momentum_pillar_pct",
        &[
            ("momentum_20d_log_return", 0.30, false),
            ("return_60d_log_return", 0.25, false),
            ("return_120d_log_return", 0.20, false),
            ("dist_from_52w_high_ratio", 0.15, false),
            ("momentum_5d_log_return", 0.10, false),
        ],
    ),
    (
        "growth_pillar_pct",
        &[
            (company::REVENUE_GROWTH, 0.30, false),
            (company::EARNINGS_GROWTH, 0.30, false),
            ("sustainable_growth_rate_ratio", 0.25, false),
            (company::INVESTMENT_GROWTH, 0.15, false),
        ],
    ),
    (
        "stewardship_pillar_pct",
        &[
            (company::PAYOUT, 0.35, true),
            (company::INVESTMENT_GROWTH, 0.35, false),
            ("institutional_accumulation_raw", 0.30, false),
        ],
    ),
    (
        "defensiveness_pillar_pct",
        &[
            ("volatility_20d_ratio", 0.50, true),
            ("vol_ratio_10_60_ratio", 0.30, true),
            ("atr_14_ratio", 0.20, true),
        ],
    ),
    (
        "momentum_12_1_pillar_pct",
        &[
            ("mom_12_1_log_return", 0.40, false),
            ("return_120d_log_return", 0.25, false),
            ("dist_from_52w_high_ratio", 0.20, false),
            ("return_60d_log_return", 0.15, false),
        ],
    ),
];

const NAN: f64 = f64::NAN;

fn shift(of: &[f64], by: usize) -> Vec<f64> {
    (0..of.len()).map(|i| if i >= by { of[i - by] } else { NAN }).collect()
}

fn diff(of: &[f64], by: usize) -> Vec<f64> {
    (0..of.len())
        .map(|i| if i >= by { of[i] - of[i - by] } else { NAN })
        .collect()
}

/// A full window of `size` rows ending at each row, or NaN when it is short or holds a NaN.
fn rolling(of: &[f64], size: usize, f: impl Fn(&[f64]) -> f64) -> Vec<f64> {
    (0..of.len())
        .map(|i| {
            if i + 1 < size {
                return NAN;
            }
            let window = &of[i + 1 - size..=i];
            if window.iter().any(|x| x.is_nan()) {
                NAN
            } else {
                f(window)
            }
        })
        .collect()
}

pub(crate) fn mean(of: &[f64]) -> f64 {
    of.iter().sum::<f64>() / of.len() as f64
}

/// Standard deviation with `ddof` degrees of freedom taken off.
pub(crate) fn std(of: &[f64], ddof: usize) -> f64 {
    if of.len() <= ddof {
        return NAN;
    }
    let m = mean(of);
    (of.iter().map(|x| (x - m).powi(2)).sum::<f64>() / (of.len() - ddof) as f64).sqrt()
}

/// pandas' `ewm(alpha, min_periods, adjust=False)`: a gap ages the old weight, and needs `least` observations.
fn ewm(of: &[f64], alpha: f64, least: usize) -> Vec<f64> {
    let mut out = Vec::with_capacity(of.len());
    let Some(&first) = of.first() else {
        return out;
    };
    let (mut weighted, mut old, mut seen) = (first, 1.0, usize::from(!first.is_nan()));
    out.push(if seen >= least { weighted } else { NAN });
    for &x in &of[1..] {
        let observed = !x.is_nan();
        seen += usize::from(observed);
        if !weighted.is_nan() {
            old *= 1.0 - alpha;
            if observed {
                if weighted != x {
                    weighted = (old * weighted + alpha * x) / (old + alpha);
                }
                old = 1.0;
            }
        } else if observed {
            weighted = x;
        }
        out.push(if seen >= least { weighted } else { NAN });
    }
    out
}

/// Wilder's relative strength, 0 to 1. A window without a loss has none.
fn rsi(close: &[f64]) -> Vec<f64> {
    let delta = diff(close, 1);
    let gain: Vec<f64> = delta
        .iter()
        .map(|d| if d.is_nan() { NAN } else { d.max(0.0) })
        .collect();
    let loss: Vec<f64> = delta
        .iter()
        .map(|d| if d.is_nan() { NAN } else { (-d).max(0.0) })
        .collect();
    let alpha = 1.0 / RSI as f64;
    let (gain, loss) = (ewm(&gain, alpha, RSI), ewm(&loss, alpha, RSI));
    gain.iter()
        .zip(&loss)
        .map(|(g, l)| {
            let l = if *l == 0.0 { NAN } else { *l };
            (100.0 - 100.0 / (1.0 + g / l)) / 100.0
        })
        .collect()
}

/// The percentile rank of each value among the values present, ties sharing their average rank; NaN stays NaN.
fn percentile(of: &[f64]) -> Vec<f64> {
    let mut present: Vec<(usize, f64)> = of.iter().copied().enumerate().filter(|(_, x)| !x.is_nan()).collect();
    present.sort_by(|a, b| a.1.total_cmp(&b.1));
    let count = present.len() as f64;
    let mut out = vec![NAN; of.len()];
    let mut start = 0;
    while start < present.len() {
        let mut end = start;
        while end + 1 < present.len() && present[end + 1].1 == present[start].1 {
            end += 1;
        }
        let rank = (start + end) as f64 / 2.0 + 1.0;
        for &(i, _) in &present[start..=end] {
            out[i] = rank / count;
        }
        start = end + 1;
    }
    out
}

/// A percentile over a whole column, or nothing when fewer than two values are present.
fn rank01(of: &[f64]) -> Vec<f64> {
    if of.iter().filter(|x| !x.is_nan()).count() < 2 {
        return vec![NAN; of.len()];
    }
    percentile(of)
}

/// The z-score among the rows `among`; the other rows, and a column without spread, get nothing.
fn zscore(of: &[f64], among: &[bool]) -> Vec<f64> {
    let present: Vec<f64> = of
        .iter()
        .zip(among)
        .filter(|(x, a)| **a && !x.is_nan())
        .map(|(x, _)| *x)
        .collect();
    let (m, s) = (mean(&present), std(&present, 0));
    of.iter()
        .zip(among)
        .map(|(x, a)| {
            if *a && s != 0.0 && !s.is_nan() {
                (x - m) / s
            } else {
                NAN
            }
        })
        .collect()
}

/// The full series of the price features of one name, row by row.
struct Series {
    columns: BTreeMap<&'static str, Vec<f64>>,
}

fn price_series(bars: &[&Bar]) -> Series {
    let close: Vec<f64> = bars.iter().map(|b| b.close).collect();
    let log: Vec<f64> = close.iter().map(|c| if *c > 0.0 { c.ln() } else { NAN }).collect();
    let r = diff(&log, 1);
    let mut columns = BTreeMap::new();
    let sma = |size: usize| {
        let average = rolling(&close, size, mean);
        close.iter().zip(average).map(|(c, a)| c / a).collect::<Vec<f64>>()
    };
    let prior = shift(&close, 1);
    let range: Vec<f64> = bars
        .iter()
        .zip(&prior)
        .map(|(b, p)| {
            let parts = [b.high - b.low, (b.high - p).abs(), (b.low - p).abs()];
            if parts.iter().any(|x| x.is_nan()) {
                NAN
            } else {
                parts.iter().copied().fold(f64::MIN, f64::max)
            }
        })
        .collect();
    let atr = rolling(&range, ATR, mean);
    let short = rolling(&r, VOL_SHORT, |w| std(w, 1));
    let long = rolling(&r, VOL_LONG, |w| std(w, 1));
    let high = rolling(&close, YEAR, |w| w.iter().copied().fold(f64::MIN, f64::max));
    let low = rolling(&close, YEAR, |w| w.iter().copied().fold(f64::MAX, f64::min));
    let distance = |to: &[f64]| {
        close
            .iter()
            .zip(to)
            .map(|(c, x)| if *x > 0.0 { c / x - 1.0 } else { NAN })
            .collect::<Vec<_>>()
    };
    let notional: Vec<f64> = bars.iter().map(|b| b.close * b.volume).collect();
    let recent = rolling(&r, MOMENTUM_CHANGE, |w| w.iter().sum());

    columns.insert("close_raw", close.clone());
    columns.insert("momentum_20d_log_return", diff(&log, 20));
    columns.insert("return_60d_log_return", diff(&log, 60));
    columns.insert(
        "mom_12_1_log_return",
        shift(&log, 21)
            .iter()
            .zip(shift(&log, 252))
            .map(|(a, b)| a - b)
            .collect(),
    );
    columns.insert("volatility_20d_ratio", rolling(&r, 20, |w| std(w, 0)));
    columns.insert("close_to_sma50_ratio", sma(SMA_SHORT));
    columns.insert("close_to_sma200_ratio", sma(SMA_LONG));
    columns.insert("rsi_14_ratio", rsi(&close));
    columns.insert("momentum_5d_log_return", diff(&log, MOMENTUM_SHORT));
    columns.insert("return_120d_log_return", diff(&log, RETURN_120D));
    columns.insert("atr_14_ratio", atr.iter().zip(&close).map(|(a, c)| a / c).collect());
    columns.insert(
        "vol_ratio_10_60_ratio",
        short
            .iter()
            .zip(&long)
            .map(|(s, l)| if *l > 0.0 { s / l } else { NAN })
            .collect(),
    );
    columns.insert("dist_from_52w_high_ratio", distance(&high));
    columns.insert("dist_from_52w_low_ratio", distance(&low));
    columns.insert(VOLUME, rolling(&notional, 20, mean));
    columns.insert(
        "momentum_change_21d_log_return",
        recent
            .iter()
            .zip(shift(&recent, MOMENTUM_CHANGE))
            .map(|(a, b)| a - b)
            .collect(),
    );
    columns.insert(MOVED, r);
    Series { columns }
}

/// Beta to the market over the last rows before each row, and what is left of the return without it.
fn residual(series: &mut Series, market: &[f64]) {
    let r = &series.columns[MOVED];
    let product: Vec<f64> = r.iter().zip(market).map(|(a, b)| a * b).collect();
    let square: Vec<f64> = market.iter().map(|m| m * m).collect();
    let (mr, mm) = (rolling(r, BETA, mean), rolling(market, BETA, mean));
    let (mp, ms) = (rolling(&product, BETA, mean), rolling(&square, BETA, mean));
    let beta: Vec<f64> = (0..r.len())
        .map(|i| {
            let variance = ms[i] - mm[i] * mm[i];
            if variance > 0.0 {
                (mp[i] - mr[i] * mm[i]) / variance
            } else {
                NAN
            }
        })
        .collect();
    let beta = shift(&beta, 1);
    let left: Vec<f64> = (0..r.len()).map(|i| r[i] - beta[i] * market[i]).collect();
    let vol = rolling(&left, RESIDUAL_VOL, |w| std(w, 0));
    let cumulated = shift(&rolling(&left, RESIDUAL_CUMULATED, |w| w.iter().sum()), RESIDUAL_SKIP);
    let momentum = cumulated
        .iter()
        .zip(&vol)
        .map(|(c, v)| c / (v * (RESIDUAL_CUMULATED as f64).sqrt() + EPS))
        .collect();
    series.columns.insert("market_return_1d_log_return", market.to_vec());
    series.columns.insert("beta_60d_raw", beta);
    series.columns.insert("residual_return_1d_log_return", left);
    series.columns.insert("residual_vol_20d_ratio", vol);
    series.columns.insert("residual_momentum_252d_skip21d_ratio", momentum);
}

/// The within-sector percentile, 0 to 100. A row without a sector or a value has none.
fn sector_percentile(of: &[f64], sectors: &[Option<String>], invert: bool) -> Vec<f64> {
    let mut out = vec![NAN; of.len()];
    let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, sector) in sectors.iter().enumerate() {
        if let Some(sector) = sector {
            groups.entry(sector).or_default().push(i);
        }
    }
    for rows in groups.values() {
        let values: Vec<f64> = rows.iter().map(|i| of[*i]).collect();
        for (i, rank) in rows.iter().zip(percentile(&values)) {
            out[*i] = if invert { 100.0 - rank * 100.0 } else { rank * 100.0 };
        }
    }
    out
}

/// Builds the features of `day`. `liquidity_floor` is the dollar volume a liquid name trades in a day.
pub fn build(
    bars: &[Bar],
    day: &str,
    companies: &BTreeMap<String, Company>,
    liquidity_floor: f64,
) -> Result<Features, Fault> {
    if liquidity_floor.is_nan() || liquidity_floor <= 0.0 {
        return Err(Fault::Input("the liquidity floor must be above zero".into()));
    }
    let mut by_name: BTreeMap<&str, Vec<&Bar>> = BTreeMap::new();
    for bar in bars.iter().filter(|b| b.day.as_str() <= day) {
        by_name.entry(&bar.ticker).or_default().push(bar);
    }
    for rows in by_name.values_mut() {
        rows.sort_by(|a, b| a.day.cmp(&b.day));
    }
    let mut series: BTreeMap<&str, Series> = by_name.iter().map(|(t, rows)| (*t, price_series(rows))).collect();

    // The market: the plain mean of every name's return that day.
    let mut sums: BTreeMap<&str, (f64, usize)> = BTreeMap::new();
    for (ticker, rows) in &by_name {
        for (bar, r) in rows.iter().zip(&series[ticker].columns[MOVED]) {
            let sum = sums.entry(&bar.day).or_insert((0.0, 0));
            if !r.is_nan() {
                sum.0 += r;
                sum.1 += 1;
            }
        }
    }
    for (ticker, rows) in &by_name {
        let market: Vec<f64> = rows
            .iter()
            .map(|bar| match sums[bar.day.as_str()] {
                (_, 0) => NAN,
                (sum, n) => sum / n as f64,
            })
            .collect();
        if let Some(s) = series.get_mut(ticker) {
            residual(s, &market);
        }
    }

    // The cross-section: the last row of each name that traded on the day.
    let traded: Vec<&str> = by_name
        .iter()
        .filter(|(_, rows)| rows.last().is_some_and(|b| b.day == day))
        .map(|(t, _)| *t)
        .collect();
    if traded.is_empty() {
        return Err(Fault::Input(format!("the panel has no rows on {day}")));
    }
    let mut columns: BTreeMap<&'static str, Vec<f64>> = BTreeMap::new();
    for ticker in &traded {
        for (name, values) in &series[ticker].columns {
            columns
                .entry(name)
                .or_default()
                .push(values.last().copied().unwrap_or(NAN));
        }
    }
    let liquidity: Vec<f64> = columns[VOLUME]
        .iter()
        .map(|d| {
            if d.is_nan() {
                NAN
            } else {
                f64::from(u8::from(*d >= liquidity_floor))
            }
        })
        .collect();
    let liquid: Vec<bool> = liquidity.iter().map(|l| *l == 1.0).collect();
    columns.insert("liquidity_pass_raw", liquidity);
    for (from, to) in [
        ("momentum_20d_log_return", "momentum_20d_zscore"),
        ("return_60d_log_return", "return_60d_zscore"),
        ("mom_12_1_log_return", "mom_12_1_zscore"),
        (
            "residual_momentum_252d_skip21d_ratio",
            "residual_momentum_252d_skip21d_zscore",
        ),
        ("momentum_change_21d_log_return", "momentum_change_21d_zscore"),
    ] {
        let z = zscore(&columns[from], &liquid);
        columns.insert(to, z);
    }
    let parts = [
        "rsi_14_ratio",
        "close_to_sma50_ratio",
        "close_to_sma200_ratio",
        "momentum_20d_log_return",
    ];
    let ranks: Vec<Vec<f64>> = parts.iter().map(|p| rank01(&columns[p])).collect();
    columns.insert(
        "tech_score_ratio",
        (0..traded.len())
            .map(|i| ranks.iter().map(|r| r[i]).sum::<f64>() / 4.0)
            .collect(),
    );

    let company = |t: &str| companies.get(t);
    for name in company::ALL {
        let values = traded
            .iter()
            .map(|t| company(t).and_then(|c| c.values.get(name).copied()).unwrap_or(NAN))
            .collect();
        columns.insert(name, values);
    }
    let sgr = columns[company::RETURN_ON_EQUITY]
        .iter()
        .zip(&columns[company::PAYOUT])
        .map(|(r, p)| r * (1.0 - p))
        .collect();
    columns.insert("sustainable_growth_rate_ratio", sgr);
    let accumulation = traded
        .iter()
        .map(|t| company(t).map_or(NAN, |c| accumulation(c.funds)))
        .collect();
    columns.insert("institutional_accumulation_raw", accumulation);

    let sectors: Vec<Option<String>> = traded
        .iter()
        .map(|t| company(t).and_then(|c| c.sector.clone()))
        .collect();
    let population: Vec<usize> = (0..traded.len()).filter(|i| sectors[*i].is_some()).collect();
    for (pillar, parts) in PILLARS {
        let dead = population.is_empty()
            || parts
                .iter()
                .any(|(column, _, _)| population.iter().filter(|i| !columns[column][**i].is_nan()).count() < 2);
        if dead {
            columns.insert(pillar, vec![NAN; traded.len()]);
            continue;
        }
        let mut top = vec![0.0; traded.len()];
        let mut bottom = vec![0.0; traded.len()];
        for (column, weight, invert) in parts {
            for (i, rank) in sector_percentile(&columns[column], &sectors, *invert)
                .iter()
                .enumerate()
            {
                if !rank.is_nan() {
                    top[i] += rank * weight;
                    bottom[i] += weight;
                }
            }
        }
        columns.insert(
            pillar,
            top.iter()
                .zip(&bottom)
                .map(|(t, b)| if *b > 0.0 { t / b } else { NAN })
                .collect(),
        );
    }
    Ok(Features {
        day: day.to_owned(),
        tickers: traded.iter().map(|t| (*t).to_owned()).collect(),
        columns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fund_move_too_small_to_count() {
        // Fewer than three funds moving is noise and counts as no accumulation; from three on, the net counts.
        let counts = |increasing, decreasing| accumulation(Funds::Counts { increasing, decreasing });
        assert_eq!(counts(2.0, 0.0), 0.0);
        assert_eq!(counts(3.0, 0.0), 3.0);
        assert_eq!(counts(1.0, 4.0), -3.0);
        assert!(counts(NAN, NAN).is_nan());
    }

    #[test]
    fn a_gap_in_the_rsi_average_that_counts_as_a_value() {
        // pandas ages the old weight across a gap; a gap is not a zero.
        let out = ewm(&[1.0, NAN, 3.0], 0.5, 1);
        let old = 0.5 * 0.5;
        assert!(
            (out[2] - (old * 1.0 + 0.5 * 3.0) / (old + 0.5)).abs() < 1e-15,
            "{out:?}"
        );
        assert_eq!(out[1], 1.0);
    }

    #[test]
    fn ties_that_do_not_share_their_rank() {
        let got = percentile(&[3.0, 1.0, 3.0, NAN]);
        assert_eq!(got[..3], [2.5 / 3.0, 1.0 / 3.0, 2.5 / 3.0]);
        assert!(got[3].is_nan());
    }

    #[test]
    fn a_window_with_a_hole_that_still_gives_a_value() {
        assert!(rolling(&[1.0, NAN, 3.0], 2, mean).iter().all(|x| x.is_nan()));
    }
}
