//! The orders of one day. Each minute it says which go now, so that buys don't spend money that isn't there.
//!
//! Orders have no limit price, so all money is counted at the last price seen. An order can still be filled dearer; what
//! that costs is taken from the buys that come after it. What an order takes of the cash and of the limit for the day is
//! answered in one place, `Line::takes`, whether it waits, went or is filled.

use std::collections::BTreeSet;

use crate::{
    Fault,
    orders::{ByName, Order, ROUNDING, Side, price},
    timing::{Reason, Seen, Time, Timing},
};

/// An order that waits for a good moment.
#[derive(Clone, Debug)]
pub struct Waiting {
    pub order: Order,
    /// The price at which its shares were counted.
    pub sized: f64,
    /// A price that has held before. Only buys look at it.
    pub support: Option<f64>,
}

/// An order that goes now. One without shares is over for today, because there is no money or room for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Go {
    pub order: Order,
    pub reason: Reason,
}

#[derive(Debug)]
struct Line {
    of: Waiting,
    high: Option<f64>,
    low: Option<f64>,
    last: Option<f64>,
    /// The price when it went. Until then it waits.
    went: Option<f64>,
    filled: u64,
    /// What the filled shares cost or brought.
    paid: f64,
}

impl Line {
    fn price(&self) -> f64 {
        self.last.unwrap_or(self.of.sized)
    }

    fn sells(&self) -> bool {
        self.of.order.side == Side::Sell
    }

    /// The money that all its shares are worth: what was paid for those that are filled, and for the others the last
    /// price seen, or the one when it went if that was higher. A cheaper fill gives nothing back.
    fn takes(&self) -> f64 {
        let (shares, went) = (self.of.order.shares, self.went.unwrap_or(0.0));
        let open = (shares - self.filled) as f64 * self.price().max(went);
        (self.paid + open).max(shares as f64 * went)
    }

    fn goes(&mut self, shares: u64, reason: Reason) -> Go {
        self.went = Some(self.price());
        self.of.order.shares = shares;
        Go {
            order: self.of.order.clone(),
            reason,
        }
    }
}

#[derive(Debug)]
pub struct TradingDay {
    timing: Timing,
    cash: f64,
    max_order: f64,
    max_session: f64,
    lines: Vec<Line>,
    /// The minute whose sells were asked for and whose buys were not.
    minute: Option<(Time, ByName<f64>)>,
}

impl TradingDay {
    /// `cash` may be below 0: then nothing is bought until sells have paid for it. `orders` in the order of the plan, without those that go at once.
    pub fn new(
        timing: Timing,
        cash: f64,
        max_order: f64,
        max_session: f64,
        orders: Vec<Waiting>,
    ) -> Result<Self, Fault> {
        let limits = [max_order, max_session];
        if !cash.is_finite() || !limits.iter().all(|limit| limit.is_finite() && *limit >= 0.0) {
            return Err(Fault::Input("the cash or a limit for orders isn't usable".into()));
        }
        let mut names = BTreeSet::new();
        for Waiting { order, sized, .. } in &orders {
            if !names.insert(&order.name) {
                return Err(Fault::Input(format!("{} has two orders", order.name)));
            }
            if !(sized.is_finite() && *sized > 0.0) {
                return Err(Fault::Input(format!("the order of {} has no price", order.name)));
            }
        }
        let line = |of| Line {
            of,
            high: None,
            low: None,
            last: None,
            went: None,
            filled: 0,
            paid: 0.0,
        };
        Ok(Self {
            timing,
            cash,
            max_order,
            max_session,
            lines: orders.into_iter().map(line).collect(),
            minute: None,
        })
    }

    fn reason(&self, line: &Line, at: Time, prices: &ByName<f64>) -> Option<Reason> {
        // Without a price in this minute an old one mustn't make the order go.
        let seen = Seen {
            last: price(prices, &line.of.order.name),
            high: line.high,
            low: line.low,
            support: line.of.support,
        };
        self.timing.reason(line.of.order.side, at, line.of.sized, &seen)
    }

    /// A new minute with its prices: the sells that go now, whole.
    pub fn sells(&mut self, at: Time, prices: ByName<f64>) -> Vec<Go> {
        for line in &mut self.lines {
            if let Some(price) = price(&prices, &line.of.order.name) {
                line.high = Some(line.high.map_or(price, |high| high.max(price)));
                line.low = Some(line.low.map_or(price, |low| low.min(price)));
                line.last = Some(price);
            }
        }
        let mut go = Vec::new();
        for i in 0..self.lines.len() {
            let line = &self.lines[i];
            if line.went.is_none()
                && line.sells()
                && let Some(reason) = self.reason(line, at, &prices)
            {
                let line = &mut self.lines[i];
                go.push(line.goes(line.of.order.shares, reason));
            }
        }
        self.minute = Some((at, prices));
        go
    }

    /// The broker filled so many shares more of an order that went.
    pub fn fill(&mut self, name: &str, more: u64, at: f64) -> Result<(), Fault> {
        let gone = |line: &&mut Line| line.of.order.name == name && line.went.is_some();
        let Some(line) = self.lines.iter_mut().find(gone) else {
            return Err(Fault::Input(format!("{name} was filled but had no order out")));
        };
        if more > line.of.order.shares - line.filled || !(at.is_finite() && at > 0.0) {
            return Err(Fault::Input(format!("a fill of {name} doesn't fit its order")));
        }
        line.filled += more;
        line.paid += more as f64 * at;
        Ok(())
    }

    /// What buys may spend now. A sell counts once it is filled, a buy from the moment it goes.
    fn money(&self) -> f64 {
        let gone = self.lines.iter().filter(|line| line.went.is_some());
        gone.fold(self.cash, |money, line| {
            money + if line.sells() { line.paid } else { -line.takes() }
        })
    }

    /// What is left of the limit for the day. A sell keeps its room from the start, a buy from the moment it goes.
    fn session_left(&self) -> f64 {
        let taken = self.lines.iter().filter(|line| line.sells() || line.went.is_some());
        self.max_session - taken.map(Line::takes).sum::<f64>()
    }

    /// The buys that go in the minute whose sells were asked for last. Those may have been filled since.
    pub fn buys(&mut self) -> Result<Vec<Go>, Fault> {
        let asked = self.minute.take();
        let (at, prices) = asked.ok_or_else(|| Fault::Input("the sells of a minute come before its buys".into()))?;
        let sell_waits = self.lines.iter().any(|line| line.sells() && line.went.is_none());
        let mut go = Vec::new();
        for i in 0..self.lines.len() {
            let line = &self.lines[i];
            if line.sells() || line.went.is_some() {
                continue;
            }
            let Some(reason) = self.reason(line, at, &prices) else {
                continue;
            };
            let (shares, price, money) = (line.of.order.shares, line.price(), self.money());
            let worth = shares as f64 * price;
            if worth > money + ROUNDING && sell_waits && !self.timing.all_go(at) {
                continue;
            }
            let room = self.max_order.min(money).min(self.session_left());
            // A room below zero gives no shares.
            let shares = shares.min(((room + ROUNDING) / price).floor() as u64);
            go.push(self.lines[i].goes(shares, reason));
        }
        Ok(go)
    }
}
