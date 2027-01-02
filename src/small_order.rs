//! One small order on a day whose book asks for none, so that each trading day has at least one.

use std::collections::BTreeSet;

use serde::Deserialize;

use crate::orders::{ByName, Inputs, Plan, Refused, SHARE_ROUNDING, Side, known, largest_first, limits, plan, price};

const DUST: f64 = 1e-6;

/// What the portfolio left out, and what a buy must respect. All but the last four are weights.
#[derive(Clone, Debug, Deserialize)]
pub struct LeftOut {
    /// Changes that were too small, from what is held to what the book would hold with them. Above 0 is a buy.
    pub steps: ByName<f64>,
    pub cash: f64,
    /// So much cash must stay.
    pub cash_kept: f64,
    /// The most one name may weigh.
    pub largest: f64,
    pub eligible: BTreeSet<String>,
    pub forecasts: ByName<f64>,
    /// 1, or less after a fall.
    pub buy_multiplier: f64,
    /// The book left out changes that are smaller. A share of the money.
    pub band: f64,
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
        ("band", left.band),
        ("band_least", left.band_least),
    ])?;
    known("cash", left.cash)?;
    if left.buy_multiplier > 1.0 {
        return Err(Refused::NotUsable("buy_multiplier"));
    }
    let steps = left.steps.iter();
    let mut steps: Vec<(f64, &String, f64)> = steps.map(|(name, step)| (step.abs(), name, *step)).collect();
    largest_first(&mut steps, SHARE_ROUNDING);
    for (_, name, step) in steps {
        known("a step", step)?;
        // The book's weight isn't what is held if it left out a change after the weight was set.
        let held = of
            .held
            .get(name)
            .copied()
            .filter(|held| *held > 0)
            .zip(price(&of.prices, name));
        let weight = match held {
            Some((held, price)) => held as f64 * price / of.money,
            None => of.weights.get(name).copied().unwrap_or(0.0),
        };
        let size = step.abs().min(left.band.max(left.band_least / of.money));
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
        changed.kept.remove(name);
        // A step that the plan refuses, such as one of a name without a price, is passed over like any other.
        let Ok(changed) = plan(&changed) else { continue };
        if let [order] = changed.orders.as_slice()
            && order.name == *name
            && order.side == side
        {
            return Ok(Small::Taken(changed));
        }
    }
    Ok(Small::Nothing)
}
