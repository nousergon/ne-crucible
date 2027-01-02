//! What a trading day needs of a broker, and nothing else. Whoever trades through it never sees which broker it is.

pub mod clock;
/// Reads the operator's halt file for the clock of a real day.
pub mod halt;
pub mod ib;
pub mod journal;
pub mod ledger;
pub mod logged;
pub mod look;
pub mod market;
pub mod pretend;
pub mod protect;
pub mod quoted;
pub mod run;
pub mod summary;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    Fault,
    orders::{ByName, Order, Side, is_price},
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
    pub fn side(self) -> Side {
        match self {
            Kind::Buy => Side::Buy,
            Kind::Sell | Kind::Stop(_) => Side::Sell,
        }
    }

    pub fn is_stop(self) -> bool {
        matches!(self, Kind::Stop(_))
    }
}

/// The name of an order of ours, which the broker keeps with it. The same order always has the same one, so after a
/// restart it says which orders went already.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "String", into = "String")]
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
        (key.text() == text && !name.is_empty()).then_some(key)
    }
}

impl TryFrom<String> for Key {
    type Error = Fault;

    fn try_from(text: String) -> Result<Self, Fault> {
        Self::read(&text).ok_or_else(|| Fault::Input("this is no key of ours".into()))
    }
}

impl From<Key> for String {
    fn from(key: Key) -> Self {
        key.text()
    }
}

/// An order on its way to the broker. Without `stop` it goes at whatever the market pays.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Ticket {
    pub key: Key,
    pub shares: u64,
    pub stop: Option<f64>,
    /// The price that its shares were counted with.
    pub sized: f64,
}

impl Ticket {
    pub fn check(&self) -> Result<(), Fault> {
        let stop = self.stop.is_some() == self.key.kind.is_stop() && self.stop.is_none_or(is_price);
        let key = Key::read(&self.key.text()).as_ref() == Some(&self.key);
        if !key || self.shares == 0 || !stop || !is_price(self.sized) {
            return Err(Fault::Input("this is no whole order".into()));
        }
        Ok(())
    }
}

/// An order that the broker knows.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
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
    /// False if only we know of it: it may have gone or not, and a person must look.
    pub confirmed: bool,
    /// Whether its end was asked for. While it is open it can still be filled.
    pub ending: bool,
}

impl Known {
    /// Our key, or `None` for an order of somebody else. An order that can't be as the broker says is a fault, and so is
    /// one of ours that is filled and of which nobody knows what it cost.
    pub fn ours(&self) -> Result<Option<Key>, Fault> {
        if self.filled > self.order.shares {
            return Err(Fault::Input("an order has more filled than ordered".into()));
        }
        let Some(key) = Key::read(&self.key) else {
            return Ok(None);
        };
        let kind = key.kind;
        if key.name != self.order.name || kind.side() != self.order.side || kind.is_stop() != self.stop.is_some() {
            return Err(Fault::Input("a key of ours doesn't match its order".into()));
        }
        if self.filled > 0 && !is_price(self.average) {
            return Err(Fault::Input(
                "a filled order of ours has no usable average price".into(),
            ));
        }
        Ok(Some(key))
    }
}

/// Orders that the broker knows, each with its key if it is ours.
pub type Orders = Vec<(Option<Key>, Known)>;

/// Every answer is about this moment. An answer that isn't whole is a fault, never a shorter list.
pub trait Broker {
    fn account(&mut self) -> Result<Account, Fault>;
    /// Whole shares, after each fill that `orders` shows. If the broker is slower to change the holding than the order,
    /// this waits. A name sold short or a part of a share is a fault.
    fn held(&mut self) -> Result<ByName<u64>, Fault>;
    /// The last prices. A name without one is missing.
    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault>;
    /// All orders that are open, and all that ended today, also those of others.
    fn orders(&mut self) -> Result<Vec<Known>, Fault>;
    /// Returns once the broker has the order. After a fault nobody knows whether it has: ask for `orders`.
    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault>;
    /// Asks for the end of an order. Returns once `orders` shows it as `ending` or ended. It can still be filled until it
    /// has ended.
    /// If it has ended already, nothing happens.
    fn cancel(&mut self, key: &Key) -> Result<(), Fault>;
}

/// All orders and what `ask` answers, both of one moment: the orders are the same before and after it. Without this a
/// fill between two questions would count twice or not at all.
pub fn settled<T>(
    broker: &mut dyn Broker,
    mut ask: impl FnMut(&mut dyn Broker) -> Result<T, Fault>,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<(Orders, T), Fault> {
    let read = |broker: &mut dyn Broker| -> Result<Orders, Fault> {
        let orders = broker.orders()?.into_iter();
        orders.map(|of| Ok((of.ours()?, of))).collect()
    };
    let mut before = read(broker)?;
    for _ in 0..=tries {
        let answer = ask(broker)?;
        let after = read(broker)?;
        if before.len() == after.len() && after.iter().all(|of| before.contains(of)) {
            return Ok((after, answer));
        }
        before = after;
        pause();
    }
    Err(Fault::Rule("the orders don't stay the same long enough".into()))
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
