//! The orders of one day. Each minute it says which go now, so that buys don't spend money that isn't there.
//!
//! Orders have no limit price, so all money is counted at the last price seen. An order can still be filled dearer; what
//! that costs is taken from the buys that come after it.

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
enum State {
    Waits,
    /// Its shares, the price when it went, and what has been filled.
    Went {
        shares: u64,
        price: f64,
        filled: u64,
        filled_worth: f64,
    },
}

#[derive(Debug)]
struct Line {
    of: Waiting,
    high: Option<f64>,
    low: Option<f64>,
    last: Option<f64>,
    state: State,
}

impl Line {
    fn waits(&self) -> bool {
        matches!(self.state, State::Waits)
    }

    fn price(&self) -> f64 {
        self.last.unwrap_or(self.of.sized)
    }

    /// What the order takes of the money or of the limit for the day: what was paid for the shares that are filled, and
    /// for the others the price when it went or the last one seen. Never less than all shares at the price when it went.
    fn takes(&self) -> f64 {
        match self.state {
            State::Waits => 0.0,
            State::Went {
                shares,
                price,
                filled,
                filled_worth,
            } => (shares as f64 * price).max(filled_worth + (shares - filled) as f64 * price.max(self.price())),
        }
    }

    fn goes(&mut self, shares: u64, reason: Reason) -> Go {
        self.state = State::Went {
            shares,
            price: self.price(),
            filled: 0,
            filled_worth: 0.0,
        };
        let order = &self.of.order;
        Go {
            order: Order {
                shares,
                ..order.clone()
            },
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
            state: State::Waits,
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
            if line.waits()
                && line.of.order.side == Side::Sell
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
        let line = self.lines.iter_mut().find(|line| line.of.order.name == name);
        let Some(State::Went {
            shares,
            filled,
            filled_worth,
            ..
        }) = line.map(|line| &mut line.state)
        else {
            return Err(Fault::Input(format!("{name} was filled but had no order out")));
        };
        if more > *shares - *filled || !(at.is_finite() && at > 0.0) {
            return Err(Fault::Input(format!("a fill of {name} doesn't fit its order")));
        }
        *filled += more;
        *filled_worth += more as f64 * at;
        Ok(())
    }

    /// What buys may spend now. A sell counts once it is filled, a buy from the moment it goes.
    fn money(&self) -> f64 {
        let change = |line: &Line| match (&line.state, line.of.order.side) {
            (State::Waits, _) => 0.0,
            (State::Went { filled_worth, .. }, Side::Sell) => *filled_worth,
            (State::Went { .. }, Side::Buy) => -line.takes(),
        };
        self.lines.iter().fold(self.cash, |money, line| money + change(line))
    }

    /// What is left of the limit for the day, with room for the sells that still wait.
    fn session_left(&self) -> f64 {
        let taken = |line: &Line| match (&line.state, line.of.order.side) {
            (State::Went { .. }, _) => line.takes(),
            (State::Waits, Side::Sell) => line.of.order.shares as f64 * line.price(),
            (State::Waits, Side::Buy) => 0.0,
        };
        self.max_session - self.lines.iter().map(taken).sum::<f64>()
    }

    /// The buys that go in the minute whose sells were asked for last. Those may have been filled since.
    pub fn buys(&mut self) -> Result<Vec<Go>, Fault> {
        let asked = self.minute.take();
        let (at, prices) = asked.ok_or_else(|| Fault::Input("the sells of a minute come before its buys".into()))?;
        let sell_waits = self
            .lines
            .iter()
            .any(|line| line.waits() && line.of.order.side == Side::Sell);
        let mut go = Vec::new();
        for i in 0..self.lines.len() {
            let line = &self.lines[i];
            if !line.waits() || line.of.order.side != Side::Buy {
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
