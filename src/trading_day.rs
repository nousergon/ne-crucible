//! The orders of one day. Each minute it says which go now, so that buys don't spend money that isn't there.
//!
//! Orders have no limit price, so all money is counted at the last price seen. An order can still be filled dearer; what
//! that costs is taken from the buys that come after it. What an order takes of the cash and of the limit for the day is
//! answered in one place, `Line::takes`, whether it waits, went or is filled.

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
    /// price seen, or the one when it went if that was higher.
    fn takes(&self) -> f64 {
        let open = (self.of.order.shares - self.filled) as f64;
        self.paid + open * self.price().max(self.went.unwrap_or(0.0))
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
    /// `cash` is what there was before today's first order, also when an earlier run sent some: what those cost or
    /// brought is told by `sent` and `fill`. It may be below 0: then nothing is bought until sells have paid for it.
    /// `orders` in the order of the plan, without those that go at once, which `sent` adds.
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
        let mut day = Self {
            timing,
            cash,
            max_order,
            max_session,
            lines: Vec::new(),
            minute: None,
        };
        for order in orders {
            day.add(order, None)?;
        }
        Ok(day)
    }

    /// An order that is at the broker already, because it didn't wait or an earlier run sent it. All its shares, and
    /// then each of its fills of today with `fill`, so that the limit for the day knows them too.
    pub fn sent(&mut self, order: Order, price: f64) -> Result<(), Fault> {
        let order = Waiting {
            order,
            sized: price,
            support: None,
        };
        self.add(order, Some(price))
    }

    fn add(&mut self, of: Waiting, went: Option<f64>) -> Result<(), Fault> {
        let name = &of.order.name;
        if self.lines.iter().any(|line| line.of.order.name == *name) {
            return Err(Fault::Input(format!("{name} has two orders")));
        }
        if !(of.sized.is_finite() && of.sized > 0.0) {
            return Err(Fault::Input(format!("the order of {name} has no price")));
        }
        // The minute that has begun may have a price for it already.
        let last = self.minute.as_ref().and_then(|(_, prices)| price(prices, name));
        self.lines.push(Line {
            of,
            high: last,
            low: last,
            last,
            went,
            filled: 0,
            paid: 0.0,
        });
        Ok(())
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

    fn gone(&mut self, name: &str) -> Result<&mut Line, Fault> {
        let gone = |line: &&mut Line| line.of.order.name == name && line.went.is_some();
        let line = self.lines.iter_mut().find(gone);
        line.ok_or_else(|| Fault::Input(format!("the broker names an order of {name}, but none went")))
    }

    /// The broker filled so many shares more of an order that went.
    pub fn fill(&mut self, name: &str, more: u64, at: f64) -> Result<(), Fault> {
        let line = self.gone(name)?;
        if more > line.of.order.shares - line.filled || !(at.is_finite() && at > 0.0) {
            return Err(Fault::Input(format!("a fill of {name} doesn't fit its order")));
        }
        line.filled += more;
        line.paid += more as f64 * at;
        Ok(())
    }

    /// The broker refused the order or ended it early, and all its fills are told. What isn't filled needs no money and
    /// no room any more.
    pub fn ended(&mut self, name: &str) -> Result<(), Fault> {
        let line = self.gone(name)?;
        line.of.order.shares = line.filled;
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
