//! What a trading day needs of a broker, and nothing else. Whoever trades through it never sees which broker it is.

pub mod ib;
pub mod pretend;
pub mod protect;
pub mod summary;

use std::collections::BTreeSet;

use crate::{
    Fault,
    orders::{ByName, Order, Side},
};

/// The account at the other end, so that nobody trades in the wrong one.
#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub id: String,
    pub cash: f64,
    /// Cash and holdings together, as the broker counts them.
    pub worth: f64,
}

/// What an order is for. A name has at most one of each kind open, and only a stop is placed again on the same day.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Buy,
    Sell,
    /// Sells once the price has fallen to it. The number tells the stops of one name and day apart.
    Stop(u32),
}

impl Kind {
    fn side(self) -> Side {
        match self {
            Kind::Buy => Side::Buy,
            Kind::Sell | Kind::Stop(_) => Side::Sell,
        }
    }
}

/// The name of an order of ours, which the broker keeps with it. The same order always has the same one, so after a
/// restart it says which orders went already.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Key {
    /// Such as 2026-03-06.
    pub day: String,
    pub name: String,
    pub kind: Kind,
}

const OURS: &str = "ne-crucible";

impl Key {
    pub fn of(day: &str, order: &Order) -> Self {
        Self {
            day: day.to_owned(),
            name: order.name.clone(),
            kind: match order.side {
                Side::Buy => Kind::Buy,
                Side::Sell => Kind::Sell,
            },
        }
    }

    pub fn text(&self) -> String {
        let (day, name) = (&self.day, &self.name);
        match self.kind {
            Kind::Buy => format!("{OURS}/{day}/{name}/buy"),
            Kind::Sell => format!("{OURS}/{day}/{name}/sell"),
            Kind::Stop(number) => format!("{OURS}/{day}/{name}/stop/{number}"),
        }
    }

    /// `None` for an order of somebody else.
    pub fn read(text: &str) -> Option<Self> {
        let (day, rest) = text.strip_prefix(OURS)?.strip_prefix('/')?.split_once('/')?;
        // From the end, because a name may have a slash of its own.
        let (rest, last) = rest.rsplit_once('/')?;
        let (name, kind) = match last {
            "buy" => (rest, Kind::Buy),
            "sell" => (rest, Kind::Sell),
            number => (rest.strip_suffix("/stop")?, Kind::Stop(number.parse().ok()?)),
        };
        let key = Self {
            day: day.to_owned(),
            name: name.to_owned(),
            kind,
        };
        // A second way to write the same key would let one order go twice.
        (key.text() == text).then_some(key)
    }

    fn matches(&self, known: &Known) -> bool {
        self.name == known.order.name
            && self.kind.side() == known.order.side
            && matches!(self.kind, Kind::Stop(_)) == known.stop.is_some()
    }
}

/// An order on its way to the broker. Without `stop` it goes at whatever the market pays.
#[derive(Clone, Debug, PartialEq)]
pub struct Ticket {
    pub key: Key,
    pub shares: u64,
    pub stop: Option<f64>,
}

impl Ticket {
    pub fn side(&self) -> Side {
        self.key.kind.side()
    }
}

/// An order that the broker knows.
#[derive(Clone, Debug, PartialEq)]
pub struct Known {
    /// As the broker keeps it. `Key::read` says whether it is ours.
    pub key: String,
    pub order: Order,
    pub stop: Option<f64>,
    pub filled: u64,
    /// The mean price of the filled shares. 0 while there are none.
    pub average: f64,
    /// Whether it can still be filled. One that isn't open and not whole was refused or ended early.
    pub open: bool,
}

/// Every answer is about this moment. An answer that isn't whole is a fault, never a shorter list. The broker can
/// fill orders between any two calls.
pub trait Broker {
    fn account(&mut self) -> Result<Account, Fault>;
    /// Whole shares. A name sold short or a part of a share is a fault.
    fn held(&mut self) -> Result<ByName<u64>, Fault>;
    /// The last prices. A name without one is missing.
    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault>;
    /// All orders that are open, and all that ended today, also those of others. Fills are reflected in the holdings
    /// and in the remaining shares of open orders; neither answer may use a stale view.
    fn orders(&mut self) -> Result<Vec<Known>, Fault>;
    /// The highest stop number of ours for each name on `day`, including refused and ended orders, even after
    /// they leave `orders`. A broker that can't answer for that day must return a fault.
    fn stop_numbers(&mut self, day: &str) -> Result<ByName<u32>, Fault>;
    /// Places the order under its key. The broker must atomically refuse a key it has already accepted, before
    /// placing anything, so two runs cannot both place one order. Returns once the broker has the order. After any
    /// other fault nobody knows whether it has: ask for `orders`.
    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault>;
    /// Asks for the end of an order. `orders` says when it has ended, and it can still be filled until then.
    fn cancel(&mut self, key: &Key) -> Result<(), Fault>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_order_of_ours_is_taken_for_somebody_elses_or_the_other_way_round() {
        for name in ["ABC", "BRK/B", "A/stop/2"] {
            for kind in [Kind::Buy, Kind::Sell, Kind::Stop(2)] {
                let (day, name) = ("2026-03-06".into(), name.into());
                let ours = Key { day, name, kind };
                assert_eq!(Key::read(&ours.text()), Some(ours));
            }
        }
        for theirs in [
            "",
            "2026-03-06/ABC/buy",
            "ne-crucible2/2026-03-06/ABC/buy",
            "ne-crucible/2026-03-06/ABC",
            "ne-crucible/2026-03-06/ABC/buy/1",
            "ne-crucible/2026-03-06/ABC/stop",
            "ne-crucible/2026-03-06/ABC/stop/02",
            "ne-crucible/2026-03-06/ABC/stop/2/3",
        ] {
            assert_eq!(Key::read(theirs), None, "{theirs}");
        }
    }
}
