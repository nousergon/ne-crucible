//! One small order on a day whose book asks for none, so that each trading day has at least one.

use std::collections::BTreeSet;

use serde::Deserialize;

use crate::orders::{
    ByName, Inputs, Order, Plan, ROUNDING, Refused, SHARE_ROUNDING, Side, known, largest_first, limits, plan,
};

const DUST: f64 = 1e-6;

/// What the portfolio left out, and what a buy must respect. All but the last four are weights.
#[derive(Clone, Debug, Deserialize)]
pub struct LeftOut {
    /// Changes that were too small, as in `Book::left_out`. Above 0 is a buy.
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

/// The largest step that the book left out and may be taken after all, at the size of the band. Without one it is the largest
/// order that the plan left out, as it is.
pub fn small_order(of: &Inputs, left: &LeftOut) -> Result<Small, Refused> {
    let quiet = plan(of)?;
    if !quiet.orders.is_empty() {
        return Ok(Small::NotNeeded);
    }
    let alone = |order| {
        Small::Taken(Plan {
            orders: vec![order],
            at_once: 0,
            small: Vec::new(),
        })
    };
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
        let weight = of.weights.get(name).copied().unwrap_or(0.0);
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
        let Ok(mut changed) = plan(&changed) else { continue };
        // The band doesn't hold back this one.
        changed.small.retain(|order| order.name == *name);
        changed.orders.append(&mut changed.small);
        let most = size * of.money * (1.0 + DUST);
        let fits = |shares: u64| of.prices.get(name).is_some_and(|price| shares as f64 * price <= most);
        if let [order] = changed.orders.as_slice()
            && order.name == *name
            && order.side == side
            && fits(order.shares)
        {
            return Ok(alone(order.clone()));
        }
    }
    let worth = |order: &Order| order.shares as f64 * of.prices.get(&order.name).copied().unwrap_or(0.0);
    let mut small: Vec<(f64, &String, f64)> = quiet.small.iter().map(|of| (worth(of), &of.name, 0.0)).collect();
    largest_first(&mut small, ROUNDING);
    let largest = small
        .first()
        .and_then(|(_, name, _)| quiet.small.iter().find(|of| of.name == **name));
    Ok(largest.cloned().map_or(Small::Nothing, alone))
}
