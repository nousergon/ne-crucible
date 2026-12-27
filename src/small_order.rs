//! One small order on a day whose book asks for none, so that each trading day has at least one.

use std::collections::BTreeSet;

use serde::Deserialize;

use crate::orders::{ByName, Inputs, Plan, Refused, SHARE_ROUNDING, Side, known, larger_first, limits, plan};

const DUST: f64 = 1e-6;

/// What the portfolio left out, and what a buy must respect. All but the last three are weights.
#[derive(Clone, Debug, Deserialize)]
pub struct LeftOut {
    /// New names it wanted but put off, with the weight it wants for them.
    pub put_off: ByName<f64>,
    /// Changes of names held that were too small. Above 0 is a buy.
    pub inside_band: ByName<f64>,
    pub cash: f64,
    /// So much cash must stay.
    pub cash_kept: f64,
    /// The most one name may weigh.
    pub largest: f64,
    pub eligible: BTreeSet<String>,
    pub forecasts: ByName<f64>,
    /// 1, or less after a fall.
    pub buy_multiplier: f64,
    /// The band counts as at least this much money, because small orders cost more in fees than they are worth. A step
    /// or a room that is smaller still is taken as it is.
    pub band_least: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Small {
    /// The plan has an order already.
    NotNeeded,
    /// Nothing that was left out makes a whole share within the limits.
    Nothing,
    /// The plan with its one order.
    Taken(Plan),
}

/// The largest step that was left out and may be taken after all, at the size of the band.
pub fn small_order(of: &Inputs, left: &LeftOut) -> Result<Small, Refused> {
    if !plan(of)?.orders.is_empty() {
        return Ok(Small::NotNeeded);
    }
    limits(&[
        ("cash_kept", left.cash_kept),
        ("largest", left.largest),
        ("buy_multiplier", left.buy_multiplier),
        ("band_least", left.band_least),
    ])?;
    known("cash", left.cash)?;
    if left.buy_multiplier > 1.0 {
        return Err(Refused::NotUsable("buy_multiplier"));
    }
    let mut steps: Vec<(&String, f64)> = left
        .put_off
        .iter()
        .chain(&left.inside_band)
        .map(|(n, s)| (n, *s))
        .collect();
    steps.sort_by(|a, b| larger_first(a.1.abs(), b.1.abs(), SHARE_ROUNDING).then(a.0.cmp(b.0)));
    for (name, step) in steps {
        known("a step", step)?;
        let weight = of.weights.get(name).copied().unwrap_or(0.0);
        let size = step.abs().min(of.band.max(left.band_least / of.money));
        let (side, size) = if step < 0.0 {
            (Side::Sell, size.min(weight))
        } else if left.eligible.contains(name)
            && !of.forced.contains(name)
            && left.forecasts.get(name).is_some_and(|forecast| *forecast >= 0.0)
        {
            let room = left.buy_multiplier * (left.largest - weight);
            (Side::Buy, size.min(room).min(left.cash - left.cash_kept))
        } else {
            continue;
        };
        if size <= DUST {
            continue;
        }
        let mut changed = of.clone();
        let weight = if side == Side::Buy {
            weight + size
        } else {
            weight - size
        };
        changed.weights.insert(name.clone(), weight);
        changed.unbanded.insert(name.clone());
        // A step that the plan refuses, such as one of a name without a price, is passed over like any other.
        let Ok(changed) = plan(&changed) else { continue };
        let most = size * of.money * (1.0 + DUST);
        let fits = |shares: u64| of.prices.get(name).is_some_and(|price| shares as f64 * price <= most);
        if let [order] = changed.orders.as_slice()
            && order.name == *name
            && order.side == side
            && fits(order.shares)
        {
            return Ok(Small::Taken(changed));
        }
    }
    Ok(Small::Nothing)
}
