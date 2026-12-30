//! The orders at the broker that sell a holding if its price falls far: which to cancel and which to place.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use crate::{
    Fault,
    orders::{ByName, NEAREST_STOP, ROUNDING, is_price, price},
};

/// A stop that is open at the broker.
#[derive(Clone, Debug, Deserialize)]
pub struct Stop {
    pub id: String,
    pub name: String,
    /// The day it was placed.
    pub day: String,
    pub shares: u64,
    /// Its end was asked for already. It protects nothing, and needn't be asked again.
    #[serde(default)]
    pub ending: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Holdings {
    pub day: String,
    /// How far under the price a stop is, as a share of it.
    pub below: f64,
    pub held: ByName<u64>,
    pub prices: ByName<f64>,
    /// Shares that other open orders sell.
    pub other_sells: ByName<u64>,
    pub stops: Vec<Stop>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Place {
    pub name: String,
    pub shares: u64,
    pub price: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Changes {
    /// Stops that could sell shares twice: a second one, or one for more shares than there are to sell.
    pub cancel: Vec<String>,
    /// Harmless old stops, each for a name in `place`. They only have to make way for the new one.
    pub replace: Vec<String>,
    /// To be placed when the name has no other stop any more.
    pub place: Vec<Place>,
    /// Held without the stop that it should have, because there is no price for one. A harmless old one stays. This must
    /// be reported.
    pub without: Vec<String>,
}

/// One stop for each holding, of today and for the shares that nothing else sells.
pub fn stops(of: &Holdings) -> Result<Changes, Fault> {
    if !(NEAREST_STOP..1.0).contains(&of.below) {
        return Err(Fault::Input("a stop must be well under the price and above 0".into()));
    }
    let ids: BTreeSet<&String> = of.stops.iter().map(|stop| &stop.id).collect();
    if ids.len() != of.stops.len() {
        return Err(Fault::Input(
            "two open stops have one id, so neither can be ended alone".into(),
        ));
    }
    let mut open: BTreeMap<&String, Vec<&Stop>> = BTreeMap::new();
    for stop in of.stops.iter().filter(|stop| !stop.ending) {
        open.entry(&stop.name).or_default().push(stop);
    }
    let names: BTreeSet<&String> = of.held.keys().chain(open.keys().copied()).collect();
    let mut changes = Changes::default();
    for name in names {
        let shares_of = |from: &ByName<u64>| from.get(name).copied().unwrap_or(0);
        let shares = shares_of(&of.held).saturating_sub(shares_of(&of.other_sells));
        let open = open.get(name).map_or(&[][..], Vec::as_slice);
        let right = |stop: &Stop| stop.day == of.day && stop.shares == shares;
        let harmless = open.iter().filter(|stop| shares > 0 && stop.shares <= shares);
        // The id decides at last, so that the next look, with the stops in another order, keeps the same one.
        let kept = harmless
            .max_by_key(|stop| (right(stop), stop.shares, &stop.id))
            .copied();
        let others = open.iter().filter(|stop| kept.is_none_or(|kept| kept.id != stop.id));
        changes.cancel.extend(others.map(|stop| stop.id.clone()));
        if shares == 0 || kept.is_some_and(right) {
            continue;
        }
        // Down to the cent, so that it is never nearer to the price than it should be.
        let at = price(&of.prices, name).map(|price| (price * (1.0 - of.below) * 100.0 + ROUNDING).floor() / 100.0);
        let Some(price) = at.filter(|at| is_price(*at)) else {
            changes.without.push(name.clone());
            continue;
        };
        changes.place.push(Place {
            name: name.clone(),
            shares,
            price,
        });
        changes.replace.extend(kept.map(|stop| stop.id.clone()));
    }
    Ok(changes)
}
