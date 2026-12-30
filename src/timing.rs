//! Says for one order whether now is a good moment, and why.

use serde::{Deserialize, Serialize};

use crate::{
    Fault,
    orders::{Side, is_price, reaches},
};

/// Seconds since midnight in New York.
pub type Time = u32;

/// Seconds in a minute.
pub const MINUTE: Time = 60;

/// When the exchange opens, in seconds since midnight in New York.
pub const OPEN: Time = 9 * 3600 + 30 * 60;

/// The close that the settings' times are for.
pub const USUAL_CLOSE: Time = 16 * 3600;

#[derive(Clone, Debug, Deserialize)]
pub struct Moments {
    /// From here on a price near the one at which the order was sized is good enough.
    pub near_price_from: Time,
    /// From here on every order goes.
    pub all_from: Time,
    /// The rest are shares of a price.
    pub from_high: f64,
    pub above_support: f64,
    pub from_low: f64,
    pub near_price: f64,
}

/// The settings on a day with its own open and close.
#[derive(Clone, Debug)]
pub struct Timing {
    set: Moments,
    open: Time,
    close: Time,
}

/// What is known of the day so far.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
pub struct Seen {
    pub last: Option<f64>,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub support: Option<f64>,
}

/// Which rule let an order go. Its text is what the log says.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// It was never meant to wait.
    #[serde(rename = "at once")]
    AtOnce,
    #[serde(rename = "fell from high")]
    FellFromHigh,
    #[serde(rename = "rose from low")]
    RoseFromLow,
    #[serde(rename = "near support")]
    NearSupport,
    Time,
    #[serde(rename = "near price")]
    NearPrice,
}

impl Timing {
    pub fn new(mut set: Moments, open: Time, close: Time) -> Result<Self, Fault> {
        let shares = [set.from_high, set.above_support, set.from_low, set.near_price];
        if !shares.iter().all(|share| (0.0..=1.0).contains(share)) {
            return Err(Fault::Input("a share of a price must be from 0 to 1".into()));
        }
        // On a short day they come earlier by as much as the close does.
        let earlier = USUAL_CLOSE.saturating_sub(close);
        set.near_price_from = set.near_price_from.saturating_sub(earlier);
        set.all_from = set.all_from.saturating_sub(earlier);
        if !(open < set.near_price_from && set.near_price_from < set.all_from && set.all_from < close) {
            return Err(Fault::Input("the times of the orders don't fit into the day".into()));
        }
        Ok(Self { set, open, close })
    }

    /// Whether every order goes now, whatever its price, if the market is open.
    pub(crate) fn all_go(&self, at: Time) -> bool {
        at >= self.set.all_from
    }

    pub(crate) fn is_open(&self, at: Time) -> bool {
        (self.open..self.close).contains(&at)
    }

    /// Why the order goes now, or nothing if it waits. `sized` is the price at which its shares were counted.
    pub fn reason(&self, side: Side, at: Time, sized: f64, seen: &Seen) -> Option<Reason> {
        if !self.is_open(at) {
            return None;
        }
        let set = &self.set;
        let known = |price: Option<f64>| price.filter(|price| is_price(*price));
        let (last, high, low, support) = (known(seen.last), known(seen.high), known(seen.low), known(seen.support));
        if let Some(last) = last {
            match side {
                Side::Buy => {
                    if high.is_some_and(|high| reaches((high - last) / high, set.from_high)) {
                        return Some(Reason::FellFromHigh);
                    }
                    let near = |support: f64| {
                        low.is_none_or(|low| reaches(low / support, 1.0))
                            && reaches(last / support, 1.0)
                            && reaches(-(last - support) / support, -set.above_support)
                    };
                    if support.is_some_and(near) {
                        return Some(Reason::NearSupport);
                    }
                }
                Side::Sell => {
                    if low.is_some_and(|low| reaches((last - low) / low, set.from_low)) {
                        return Some(Reason::RoseFromLow);
                    }
                }
            }
        }
        if self.all_go(at) {
            return Some(Reason::Time);
        }
        let moved = (last? - known(Some(sized))?) / sized;
        let near = match side {
            Side::Buy => reaches(-moved, -set.near_price),
            Side::Sell => reaches(moved, -set.near_price),
        };
        (at >= set.near_price_from && near).then_some(Reason::NearPrice)
    }
}
