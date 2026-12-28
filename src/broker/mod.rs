//! What a trading day needs of a broker, and nothing else. Whoever trades through it never sees which broker it is.

pub mod pretend;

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
        let mut parts = text.strip_prefix(OURS)?.strip_prefix('/')?.split('/');
        let (day, name) = (parts.next()?, parts.next()?);
        let kind = match (parts.next()?, parts.next()) {
            ("buy", None) => Kind::Buy,
            ("sell", None) => Kind::Sell,
            ("stop", Some(number)) => Kind::Stop(number.parse().ok()?),
            _ => return None,
        };
        let key = Self {
            day: day.to_owned(),
            name: name.to_owned(),
            kind,
        };
        // A second way to write the same key would let one order go twice.
        (key.text() == text).then_some(key)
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
        match self.key.kind {
            Kind::Buy => Side::Buy,
            Kind::Sell | Kind::Stop(_) => Side::Sell,
        }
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

/// Every answer is about this moment. An answer that isn't whole is a fault, never a shorter list.
pub trait Broker {
    fn account(&mut self) -> Result<Account, Fault>;
    /// Whole shares. A name sold short or a part of a share is a fault.
    fn held(&mut self) -> Result<ByName<u64>, Fault>;
    /// The last prices. A name without one is missing.
    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault>;
    /// All orders that are open, and all that ended today, also those of others.
    fn orders(&mut self) -> Result<Vec<Known>, Fault>;
    /// Returns once the broker has the order. After a fault nobody knows whether it has: ask for `orders`.
    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault>;
    /// Asks for the end of an order. `orders` says when it has ended, and it can still be filled until then.
    fn cancel(&mut self, key: &Key) -> Result<(), Fault>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_order_of_somebody_else_is_taken_for_ours() {
        let ours = Key {
            day: "2026-03-06".into(),
            name: "BRK.B".into(),
            kind: Kind::Stop(2),
        };
        assert_eq!(Key::read(&ours.text()), Some(ours));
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
