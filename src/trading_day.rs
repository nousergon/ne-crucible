//! Which order of a day goes next, so that buys don't spend money that isn't there.
//!
//! It remembers only the plan and the prices seen. What went, what is filled and what cash there is comes anew with each
//! question, so nothing here can differ from the broker. Orders have no limit price, so what isn't filled is counted at
//! the last price seen.

use serde::{Deserialize, Serialize};

use crate::{
    Fault,
    orders::{ByName, Order, ROUNDING, Side, is_price, price, shares},
    timing::{Reason, Seen, Time, Timing},
};

/// An order that waits for a good moment.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Waiting {
    pub order: Order,
    /// The price at which its shares were counted.
    pub sized: f64,
    /// A price that has held before. Only buys look at it.
    pub support: Option<f64>,
    /// It goes as soon as the market is open.
    pub at_once: bool,
}

/// What an order takes of the money or of the limit for the day.
#[derive(Clone, Debug)]
pub struct Gone {
    pub side: Side,
    pub name: String,
    /// Shares that can still be filled. For a stop of ours it is 0, because most stops never go. What one sold is in
    /// `paid`, like that of any sell.
    pub open: u64,
    /// What its filled shares cost or brought. Only of our own, because the limit is for those.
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
                return Err(Fault::Input("a name has two orders".into()));
            }
            if !is_price(of.sized) {
                return Err(Fault::Input("an order has no price".into()));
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

    /// What is held and has come down to its floor is sold whole now, whatever the plan had for it. Near the close every order
    /// goes, and then the stop is enough. Its floor goes with that, so a sale that can't be sent isn't tried for ever.
    pub fn fallen(&mut self, held: &ByName<u64>, floors: &mut ByName<f64>) {
        floors.retain(|name, floor| {
            let last = price(&self.now.1, name).filter(|last| last <= floor && !self.late());
            let shares = held.get(name).copied().unwrap_or(0);
            let (Some(sized), 1..) = (last, shares) else {
                return true;
            };
            self.waits.retain(|of| of.order.name != *name);
            let (name, side) = (name.clone(), Side::Sell);
            let fell = Waiting {
                order: Order { name, side, shares },
                sized,
                support: None,
                at_once: true,
            };
            self.waits.insert(0, fell);
            false
        });
    }

    pub fn late(&self) -> bool {
        self.timing.all_go(self.now.0)
    }

    /// The next order that goes in this minute, or nothing. `cash` is what there is now, and `gone` all orders that take
    /// of it or of the limit for the day. Ask again once the order is at the broker.
    ///
    /// The plan keeps the limits at its own prices. If prices rose since, a buy gets fewer shares. A sell counts for the
    /// limit of the day, but never gets smaller itself: it only lowers what can be lost.
    pub fn next(&mut self, cash: f64, gone: &[Gone]) -> Result<Option<Go>, Fault> {
        // Compared with such a number, each limit would hold.
        let usable = |of: &Gone| of.paid.is_finite() && of.paid >= 0.0 && of.sized.is_none_or(is_price);
        if !cash.is_finite() || !gone.iter().all(usable) {
            return Err(Fault::Input("the cash or what an order took of it isn't usable".into()));
        }
        let mut waits = self.waits.iter().enumerate();
        let sell = waits.find_map(|(i, of)| {
            let reason = self.reason(of).filter(|_| of.order.side == Side::Sell)?;
            Some((i, of.order.shares, reason))
        });
        let Some((i, shares, reason)) = sell.or_else(|| self.buy(cash, gone)) else {
            return Ok(None);
        };
        let Waiting { mut order, sized, .. } = self.waits.remove(i);
        order.shares = shares;
        Ok(Some(Go { order, sized, reason }))
    }

    fn buy(&self, cash: f64, gone: &[Gone]) -> Option<(usize, u64, Reason)> {
        // Without any price nobody knows what an open order takes, so nothing is bought.
        let (mut money, mut room) = (cash, self.max_session);
        for of in gone {
            let open = match of.open {
                0 => 0.0,
                shares => shares as f64 * self.last(&of.name).or(of.sized)?,
            };
            room -= of.paid + open;
            if of.side == Side::Buy {
                money -= open;
            }
        }
        // The room that a sell needs isn't for a buy.
        let worth = |of: &Waiting| of.order.shares as f64 * self.price(of);
        let sells = || self.waits.iter().filter(|of| of.order.side == Side::Sell);
        room -= sells().map(worth).sum::<f64>();
        let sell_waits = sells().next().is_some();
        self.waits.iter().enumerate().find_map(|(i, of)| {
            let reason = self.reason(of).filter(|_| of.order.side == Side::Buy)?;
            // A buy that is too dear waits for the money of a sell, if it may wait at all.
            let may_wait = !of.at_once && !self.late();
            if may_wait && sell_waits && worth(of) > money + ROUNDING {
                return None;
            }
            // Below zero it gives no shares.
            let most = shares(self.max_order.min(money).min(room), self.price(of));
            Some((i, of.order.shares.min(most), reason))
        })
    }

    fn price(&self, of: &Waiting) -> f64 {
        self.last(&of.order.name).unwrap_or(of.sized)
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
