//! Turns the day's weights into whole shares to sell and buy. It only decides; sending is another part.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub type ByName<T> = BTreeMap<String, T>;

/// Decimal prices and shares of them have no exact form in the computer. What misses a limit, a whole share or a cent
/// by less than this has reached it.
pub(crate) const ROUNDING: f64 = 1e-6;
/// The same for a share of a price, which is far smaller than a price.
pub(crate) const SHARE_ROUNDING: f64 = 1e-9;
/// A stop nearer to the price than this is a mistake: it would sell on any day.
pub(crate) const NEAREST_STOP: f64 = 1e-3;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Order {
    pub name: String,
    pub side: Side,
    pub shares: u64,
}

/// All that a plan depends on. Money, prices and limits are in the same currency.
#[derive(Clone, Debug, Deserialize)]
pub struct Inputs {
    /// What the weights are shares of.
    pub money: f64,
    /// The book. A name that is missing here isn't in it.
    pub weights: ByName<f64>,
    /// Whole shares.
    pub held: ByName<u64>,
    /// One price for each name, for the whole plan.
    pub prices: ByName<f64>,
    /// Names that an earlier order of ours bought. They may be sold when the book drops them.
    pub ours: BTreeSet<String>,
    /// Names whose weight the book leaves as it is. They keep their shares, whatever rounding makes of the weight.
    pub kept: BTreeSet<String>,
    /// A change of a holding that is worth less isn't worth an order.
    pub band: f64,
    /// So much cash must stay, as a share of the money.
    pub cash_kept: f64,
    pub max_order: f64,
    pub max_session: f64,
    /// Hard risk sells them whole.
    pub forced: BTreeSet<String>,
    pub no_buys: bool,
    /// The closing prices of the day the book was made from.
    pub closes: ByName<f64>,
    /// The prices of this moment for the gap stop, if they aren't those of the plan.
    pub live: Option<ByName<f64>>,
    /// A name that fell by this share since the close is sold whole.
    pub gap: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// Gap stop, forced, other sells, buys; each by name.
    pub orders: Vec<Order>,
    /// So many of the first orders don't wait for a good moment.
    pub at_once: usize,
    /// What the band left out. Each of them could go alone.
    pub small: Vec<Order>,
}

/// Why there is no plan at all, and what it is about.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Refused {
    #[error("unknown holding: {0}")]
    UnknownHolding(String),
    #[error("over a limit: {0}")]
    OverALimit(String),
    #[error("no price: {0}")]
    NoPrice(String),
    #[error("buys a forced name: {0}")]
    BuysAForcedName(String),
    /// Otherwise a missing amount of money would read as an order to sell all.
    #[error("not a usable number: {0}")]
    NotUsable(&'static str),
}

/// Whether something can cost this.
pub(crate) fn is_price(of: f64) -> bool {
    of.is_finite() && of > 0.0
}

pub fn price(of: &ByName<f64>, name: &str) -> Option<f64> {
    of.get(name).copied().filter(|price| is_price(*price))
}

/// How many whole shares the money pays for. The rounding is one of money: a share that costs a cent too much isn't paid.
pub(crate) fn shares(money: f64, price: f64) -> u64 {
    ((money + ROUNDING) / price).floor() as u64
}

/// Whether a share of a price is as large as the limit for it.
pub(crate) fn reaches(share: f64, limit: f64) -> bool {
    share >= limit - SHARE_ROUNDING
}

/// Sizes with their name and one more number, the largest size first. Sizes that differ only by rounding are equal, and
/// go by name.
pub(crate) fn largest_first(sizes: &mut [(f64, &String, f64)], rounding: f64) {
    sizes.sort_by(|a, b| b.0.total_cmp(&a.0));
    for equal in sizes.chunk_by_mut(|a, b| a.0 - b.0 <= rounding) {
        equal.sort_by_key(|(_, name, _)| *name);
    }
}

/// Limits and settings: missing numbers and those below 0 would lift a limit in silence.
pub(crate) fn limits(numbers: &[(&'static str, f64)]) -> Result<(), Refused> {
    let bad = |(_, n): &&(&'static str, f64)| !n.is_finite() || *n < 0.0;
    numbers
        .iter()
        .find(bad)
        .map_or(Ok(()), |(what, _)| Err(Refused::NotUsable(what)))
}

/// An amount that may be below 0, but must be known.
pub(crate) fn known(what: &'static str, amount: f64) -> Result<(), Refused> {
    amount.is_finite().then_some(()).ok_or(Refused::NotUsable(what))
}

/// Each weight is usable, and together they are at most the whole book.
fn fit(weights: &ByName<f64>) -> Result<(), Refused> {
    if let Some((name, _)) = weights.iter().find(|(_, weight)| weight.is_nan() || **weight < 0.0) {
        return Err(Refused::OverALimit(format!("the weight of {name}")));
    }
    if weights.values().sum::<f64>() > 1.0 + ROUNDING {
        return Err(Refused::OverALimit("all weights together".into()));
    }
    Ok(())
}

/// E25: a change of a holding that the book goes on with. What comes or goes whole always has an order.
pub fn too_small(wanted: u64, held: u64, price: f64, band: f64) -> bool {
    held > 0 && wanted > 0 && (wanted.abs_diff(held) as f64) * price < band - ROUNDING
}

pub fn plan(of: &Inputs) -> Result<Plan, Refused> {
    limits(&[
        ("money", of.money),
        ("band", of.band),
        ("cash_kept", of.cash_kept),
        ("max_order", of.max_order),
        ("max_session", of.max_session),
        ("gap", of.gap),
    ])?;
    // No money would sell everything.
    if of.money == 0.0 {
        return Err(Refused::NotUsable("money"));
    }
    // An order cut at the largest one could be under the band then.
    if of.band > of.max_order {
        return Err(Refused::NotUsable("band"));
    }
    if of.gap < NEAREST_STOP {
        return Err(Refused::NotUsable("gap"));
    }
    let held = |name: &str| of.held.get(name).copied().unwrap_or(0);
    let known = |name: &String| of.weights.contains_key(name) || of.ours.contains(name);
    if let Some(name) = of.held.keys().find(|name| held(name) > 0 && !known(name)) {
        return Err(Refused::UnknownHolding(name.clone()));
    }
    fit(&of.weights)?;

    let fell = |name: &String| {
        let close = price(&of.closes, name)?;
        let live = price(of.live.as_ref().unwrap_or(&of.prices), name)?;
        Some((close - live) / close)
    };
    let holdings = of.held.keys().filter(|name| held(name) > 0);
    let (gapped, others): (Vec<&String>, Vec<&String>) =
        holdings.partition(|name| fell(name).is_some_and(|fell| reaches(fell, of.gap)));
    let whole = |name: &String| Order {
        name: name.clone(),
        side: Side::Sell,
        shares: held(name),
    };
    let forced = others.into_iter().filter(|name| of.forced.contains(*name));
    let mut orders: Vec<Order> = gapped.iter().copied().chain(forced).map(whole).collect();
    let at_once = orders.len();

    let (mut buys, mut small) = (Vec::new(), Vec::new());
    let names: BTreeSet<&String> = of.weights.keys().chain(of.held.keys()).collect();
    for name in names {
        let (weight, held) = (of.weights.get(name).copied().unwrap_or(0.0), held(name));
        if (weight == 0.0 && held == 0) || gapped.contains(&name) {
            continue;
        }
        let price = price(&of.prices, name).ok_or_else(|| Refused::NoPrice(name.clone()))?;
        if of.kept.contains(name) {
            continue;
        }
        let wanted = shares(weight * of.money, price);
        let step = wanted.abs_diff(held);
        let most = shares(of.max_order, price);
        let (count, buy) = (step.min(most), wanted > held);
        let forced = of.forced.contains(name);
        if count > 0 && buy && forced {
            return Err(Refused::BuysAForcedName(name.clone()));
        }
        // A forced name is on the list already.
        if count == 0 || forced || (buy && of.no_buys) {
            continue;
        }
        let (side, list) = if buy {
            (Side::Buy, &mut buys)
        } else {
            (Side::Sell, &mut orders)
        };
        let list = if too_small(wanted, held, price, of.band) {
            &mut small
        } else {
            list
        };
        list.push(Order {
            name: name.clone(),
            side,
            shares: count,
        });
    }
    let worth = |name: &String, shares: u64| shares as f64 * price(&of.prices, name).unwrap_or(0.0);
    let all = |orders: &[Order]| orders.iter().map(|of| worth(&of.name, of.shares)).sum::<f64>();
    // What a sale leaves behind, because it was cut at the largest order or left out, takes the place of buys, so that the cash that
    // must stay never pays for them. The book itself may keep less than that. A name whose weight the book leaves as it is counts with that.
    let sold = |name: &String| {
        orders
            .iter()
            .filter(|of| of.name == *name)
            .map(|of| of.shares)
            .sum::<u64>()
    };
    let stays = of.held.keys().map(|name| match of.weights.get(name) {
        Some(weight) if of.kept.contains(name) => weight * of.money,
        _ => worth(name, held(name) - sold(name)),
    });
    let mut room = of.weights.values().sum::<f64>().max(1.0 - of.cash_kept) * of.money - stays.sum::<f64>()
        + ROUNDING * of.held.len() as f64;
    buys.retain_mut(|buy| {
        let (held, price) = (held(&buy.name), worth(&buy.name, 1));
        let most = shares(room, price);
        // What is left of it may be under the band now. Then its money is there for the next one.
        let goes = buy.shares <= most || (most > 0 && !too_small(held + most, held, price, of.band));
        buy.shares = buy.shares.min(most);
        if goes {
            room -= worth(&buy.name, buy.shares);
        }
        goes
    });
    // Only what will go counts against the limit for the day.
    if all(&orders[at_once..]) + all(&buys) > of.max_session + ROUNDING {
        return Err(Refused::OverALimit("all orders together".into()));
    }
    // Each goes whole or not at all.
    small.retain(|order| {
        let cost = worth(&order.name, order.shares);
        cost <= of.max_session + ROUNDING && (order.side == Side::Sell || cost <= room + ROUNDING)
    });
    orders.append(&mut buys);
    Ok(Plan { orders, at_once, small })
}

/// What to buy with the money that came free when the gap stop sold a name during the day.
#[derive(Clone, Debug, Deserialize)]
pub struct Again {
    pub money: f64,
    /// Solved again, without the names that were sold.
    pub weights: ByName<f64>,
    pub held: ByName<u64>,
    pub prices: ByName<f64>,
    /// So much may be spent.
    pub free: f64,
    pub band: f64,
    pub max_order: f64,
    /// Names that must not be bought.
    pub not: BTreeSet<String>,
}

/// The names furthest below their weight first. It never sells.
pub fn buy_again(of: &Again) -> Result<Vec<Order>, Refused> {
    limits(&[("money", of.money), ("band", of.band), ("max_order", of.max_order)])?;
    known("free", of.free)?;
    fit(&of.weights)?;
    let below = of.weights.iter().filter_map(|(name, weight)| {
        let price = price(&of.prices, name).filter(|_| !of.not.contains(name))?;
        let gap = weight * of.money - of.held.get(name).copied().unwrap_or(0) as f64 * price;
        (gap > of.band * of.money + ROUNDING).then_some((gap, name, price))
    });
    let mut gaps: Vec<(f64, &String, f64)> = below.collect();
    largest_first(&mut gaps, ROUNDING);
    let mut left = of.free;
    let mut orders = Vec::new();
    for (gap, name, price) in gaps {
        let count = shares(gap.min(left).min(of.max_order), price);
        if count > 0 {
            left -= count as f64 * price;
            orders.push(Order {
                name: name.clone(),
                side: Side::Buy,
                shares: count,
            });
        }
    }
    Ok(orders)
}
