//! Which order of a day goes next, so that buys don't spend money that isn't there.
//!
//! It remembers only the plan and the prices seen. What went, what is filled and what cash there is comes anew with each
//! question, so nothing here can differ from the broker. Orders have no limit price, so what isn't filled is counted at
//! the last price seen.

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
    /// It goes as soon as the market is open.
    pub at_once: bool,
}

/// An order that went today, or one of somebody else that is open. Not a stop.
#[derive(Clone, Debug)]
pub struct Gone {
    pub side: Side,
    pub name: String,
    /// Shares that can still be filled.
    pub open: u64,
    /// What the filled shares cost or brought.
    pub paid: f64,
    pub sized: Option<f64>,
}

/// An order that goes now. One without shares is over for today, because there is no money or room for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Go {
    pub order: Order,
    pub sized: f64,
    pub reason: Reason,
}

/// The prices of a name that the minutes brought.
#[derive(Debug)]
struct Quote {
    last: f64,
    high: f64,
    low: f64,
}

#[derive(Debug)]
pub struct TradingDay {
    timing: Timing,
    max_order: f64,
    max_session: f64,
    waits: Vec<Waiting>,
    seen: ByName<Quote>,
    /// The minute that it is, and its prices.
    now: (Time, ByName<f64>),
}

impl TradingDay {
    /// `orders` in the order of the plan, without those that went already.
    pub fn new(timing: Timing, max_order: f64, max_session: f64, orders: Vec<Waiting>) -> Result<Self, Fault> {
        if ![max_order, max_session]
            .iter()
            .all(|limit| limit.is_finite() && *limit >= 0.0)
        {
            return Err(Fault::Input("a limit for orders isn't usable".into()));
        }
        for (i, of) in orders.iter().enumerate() {
            let name = &of.order.name;
            if orders[..i].iter().any(|other| other.order.name == *name) {
                return Err(Fault::Input(format!("{name} has two orders")));
            }
            if !(of.sized.is_finite() && of.sized > 0.0) {
                return Err(Fault::Input(format!("the order of {name} has no price")));
            }
        }
        Ok(Self {
            timing,
            max_order,
            max_session,
            waits: orders,
            seen: ByName::new(),
            now: (0, ByName::new()),
        })
    }

    pub fn waiting(&self) -> impl Iterator<Item = &String> {
        self.waits.iter().map(|of| &of.order.name)
    }

    /// A new minute with its prices.
    pub fn minute(&mut self, at: Time, prices: ByName<f64>) {
        for name in prices.keys() {
            if let Some(last) = price(&prices, name) {
                let old = self.seen.get(name);
                let high = old.map_or(last, |old| old.high.max(last));
                let low = old.map_or(last, |old| old.low.min(last));
                self.seen.insert(name.clone(), Quote { last, high, low });
            }
        }
        self.now = (at, prices);
    }

    /// The next order that goes in this minute, or nothing. `cash` is what there is now, and `gone` all orders that take
    /// of it or of the limit for the day. Ask again once the order is at the broker.
    pub fn next(&mut self, cash: f64, gone: &[Gone]) -> Option<Go> {
        let sell = (0..self.waits.len()).find_map(|i| {
            let of = &self.waits[i];
            let reason = self.reason(of).filter(|_| of.order.side == Side::Sell)?;
            Some((i, of.order.shares, reason))
        });
        let (i, shares, reason) = sell.or_else(|| self.buy(cash, gone))?;
        let Waiting { mut order, sized, .. } = self.waits.remove(i);
        order.shares = shares;
        Some(Go { order, sized, reason })
    }

    fn buy(&self, cash: f64, gone: &[Gone]) -> Option<(usize, u64, Reason)> {
        // A buy that is too dear waits for the money of a sell.
        let sell_waits = self.waits.iter().any(|of| of.order.side == Side::Sell);
        let (mut money, mut room) = (cash, self.max_session);
        for of in gone {
            // Without any price nobody knows what an open order takes, so nothing is bought.
            let open = match of.open {
                0 => 0.0,
                shares => shares as f64 * self.last(&of.name).or(of.sized)?,
            };
            room -= of.paid + open;
            if of.side == Side::Buy {
                money -= open;
            }
        }
        for of in self.waits.iter().filter(|of| of.order.side == Side::Sell) {
            room -= of.order.shares as f64 * self.last(&of.order.name).unwrap_or(of.sized);
        }
        self.waits.iter().enumerate().find_map(|(i, of)| {
            let reason = self.reason(of).filter(|_| of.order.side == Side::Buy)?;
            let price = self.last(&of.order.name).unwrap_or(of.sized);
            let worth = of.order.shares as f64 * price;
            if worth > money + ROUNDING && sell_waits && !self.timing.all_go(self.now.0) {
                return None;
            }
            // A room below zero gives no shares.
            let most = (self.max_order.min(money).min(room) + ROUNDING) / price;
            Some((i, of.order.shares.min(most.floor() as u64), reason))
        })
    }

    fn last(&self, name: &str) -> Option<f64> {
        self.seen.get(name).map(|quote| quote.last)
    }

    fn reason(&self, of: &Waiting) -> Option<Reason> {
        let (at, prices) = &self.now;
        if of.at_once && self.timing.is_open(*at) {
            return Some(Reason::AtOnce);
        }
        let quote = self.seen.get(&of.order.name);
        // Without a price in this minute an old one mustn't make the order go.
        let seen = Seen {
            last: price(prices, &of.order.name),
            high: quote.map(|quote| quote.high),
            low: quote.map(|quote| quote.low),
            support: of.support,
        };
        self.timing.reason(of.order.side, *at, of.sized, &seen)
    }
}
