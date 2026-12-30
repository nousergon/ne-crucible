//! The day's inputs to the portfolio: the model's alphas, the cut's eligibility and each name's stance cap.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::{
    company,
    features::{Bar, Features},
    model::Scores,
};

/// The share of a full position each stance may hold. The order also breaks ties between stances. These and the
/// classifier below are the defaults the public engine already publishes (nousergon/crucible, crucible/stance.py,
/// from the public nousergon/crucible-predictor model/stance_classifier.py); nothing here is private.
const STANCES: [(&str, f64); 4] = [("momentum", 1.0), ("value", 0.7), ("quality", 0.8), ("catalyst", 0.6)];

/// What the portfolio is handed for one day, one entry per name the model scored, in ticker order.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub tickers: Vec<String>,
    pub alpha: Vec<f64>,
    /// The spread of each alpha's error, where the model gives one.
    pub spread: Option<Vec<f64>>,
    pub eligible: Vec<bool>,
    pub stance_cap: Vec<f64>,
}

fn sigmoid(x: f64) -> f64 {
    let z = (-x.abs()).exp();
    if x >= 0.0 { 1.0 / (1.0 + z) } else { z / (1.0 + z) }
}

/// A value, or `default` when it is missing or zero.
fn or_default(value: f64, default: f64) -> f64 {
    if value.is_finite() && value != 0.0 {
        value
    } else {
        default
    }
}

/// The stance whose score is highest. There is no earnings date or trailing earnings, so the catalyst
/// score is always zero and earnings count as neutral.
fn stance(momentum_20d: f64, ma_distance: f64, vol_20d: f64, debt_to_equity: f64) -> f64 {
    let momentum_20d = if momentum_20d.is_finite() { momentum_20d } else { 0.0 };
    let ma_distance = or_default(ma_distance, 1.0);
    let vol_20d = or_default(vol_20d, 0.20);
    let debt_to_equity = or_default(debt_to_equity, 0.5);
    let debt_quality = sigmoid((1.5 - debt_to_equity) * 2.0);
    let earnings_quality = sigmoid(0.0);
    let scores = [
        sigmoid(momentum_20d / 0.05) + ((ma_distance - 1.0) * 2.0).clamp(0.0, 0.2),
        sigmoid(-momentum_20d / 0.05) * ((debt_quality + earnings_quality) / 2.0) * 2.0,
        (sigmoid((0.30 - vol_20d) / 0.30) + debt_quality) / 2.0 * 1.5,
        0.0,
    ];
    let mut best = 0;
    for (i, score) in scores.iter().enumerate() {
        if *score > scores[best] {
            best = i;
        }
    }
    STANCES[best].1
}

/// Each scored name's stance cap. A name with a debt ratio gets a stance from it alone; a name that also
/// closed on `day` gets one from its last 50 closes too. A name with neither keeps a full cap.
fn stance_caps(tickers: &[String], bars: &[Bar], features: &Features, day: &str) -> Vec<f64> {
    let wanted: BTreeSet<&str> = tickers.iter().map(String::as_str).collect();
    let debt: BTreeMap<&str, f64> = features
        .columns
        .get(company::DEBT_TO_EQUITY)
        .map(|ratios| {
            features
                .tickers
                .iter()
                .zip(ratios)
                .filter(|(t, _)| wanted.contains(t.as_str()))
                .map(|(t, r)| (t.as_str(), 2.0 * r))
                .collect()
        })
        .unwrap_or_default();
    let mut caps: BTreeMap<&str, f64> = debt
        .iter()
        .filter(|(_, r)| r.is_finite())
        .map(|(t, r)| (*t, stance(0.0, 1.0, 0.20, *r)))
        .collect();
    let mut rows: Vec<&Bar> = bars
        .iter()
        .filter(|b| wanted.contains(b.ticker.as_str()) && b.day.as_str() <= day)
        .collect();
    rows.sort_by(|a, b| a.day.cmp(&b.day));
    let mut closes: BTreeMap<&str, VecDeque<f64>> = BTreeMap::new();
    let mut today = BTreeSet::new();
    for bar in rows {
        let history = closes.entry(bar.ticker.as_str()).or_default();
        let close = match history.back() {
            Some(last) if !bar.close.is_finite() => *last,
            _ => bar.close,
        };
        if history.len() == 50 {
            history.pop_front();
        }
        history.push_back(close);
        if bar.day == day {
            today.insert(bar.ticker.as_str());
        }
    }
    for ticker in today {
        let close: Vec<f64> = closes[ticker].iter().copied().collect();
        let latest = close[close.len() - 1];
        if !latest.is_finite() {
            continue;
        }
        let (mut momentum, mut vol) = (f64::NAN, f64::NAN);
        if close.len() >= 21 && close[close.len() - 21..].iter().all(|p| *p > 0.0) {
            let recent = &close[close.len() - 21..];
            momentum = latest / recent[0] - 1.0;
            let daily: Vec<f64> = recent.windows(2).map(|w| w[1] / w[0] - 1.0).collect();
            let mean = daily.iter().sum::<f64>() / daily.len() as f64;
            let variance = daily.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (daily.len() - 1) as f64;
            vol = variance.sqrt() * 252.0_f64.sqrt();
        }
        let ma50 = if close.len() == 50 {
            close.iter().sum::<f64>() / 50.0
        } else {
            f64::NAN
        };
        // The old feature hands over the fractional distance although the score centres its bonus on 1.
        let distance = if ma50 > 0.0 { (latest - ma50) / ma50 } else { f64::NAN };
        let ratio = debt.get(ticker).copied().unwrap_or(f64::NAN);
        caps.insert(ticker, stance(momentum, distance, vol, ratio));
    }
    tickers
        .iter()
        .map(|t| caps.get(t.as_str()).copied().unwrap_or(1.0))
        .collect()
}

/// The session for `day`: every name the model scored, its alpha as scored, whether the cut kept it,
/// and its stance cap.
pub fn build(scores: &Scores, members: &[String], bars: &[Bar], features: &Features, day: &str) -> Session {
    let tickers: Vec<String> = scores.alpha.keys().cloned().collect();
    let kept: BTreeSet<&String> = members.iter().collect();
    Session {
        alpha: tickers.iter().map(|t| scores.alpha[t]).collect(),
        spread: scores.spread.as_ref().map(|s| tickers.iter().map(|t| s[t]).collect()),
        eligible: tickers.iter().map(|t| kept.contains(t)).collect(),
        stance_cap: stance_caps(&tickers, bars, features, day),
        tickers,
    }
}
