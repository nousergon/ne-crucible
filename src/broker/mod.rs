//! What a trading day needs of a broker, and nothing else. Whoever trades through it never sees which broker it is.

pub mod ib;
pub mod journal;
pub mod pretend;
pub mod protect;
pub mod run;
pub mod summary;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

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
        (key.text() == text).then_some(key)
    }
}

impl TryFrom<String> for Key {
    type Error = Fault;

    fn try_from(text: String) -> Result<Self, Fault> {
        Self::read(&text).ok_or_else(|| Fault::Input(format!("{text} is no key of ours")))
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
        let usable = |price: f64| price.is_finite() && price > 0.0;
        let stop = self.stop.is_some() == self.key.kind.is_stop() && self.stop.is_none_or(usable);
        if self.shares == 0 || !stop || !usable(self.sized) {
            return Err(Fault::Input(format!("{} is no whole order", self.key.text())));
        }
        Ok(())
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

impl Known {
    /// Our key, or `None` for an order of somebody else. An order that can't be as the broker says is a fault.
    pub fn ours(&self) -> Result<Option<Key>, Fault> {
        if self.filled > self.order.shares {
            return Err(Fault::Input(format!("{} has more filled than ordered", self.key)));
        }
        let Some(key) = Key::read(&self.key) else {
            return Ok(None);
        };
        let kind = key.kind;
        if key.name != self.order.name || kind.side() != self.order.side || kind.is_stop() != self.stop.is_some() {
            return Err(Fault::Input(format!("{} doesn't match its order", self.key)));
        }
        Ok(Some(key))
    }
}

/// Every answer is about this moment. An answer that isn't whole is a fault, never a shorter list. The cash and the
/// holdings have every fill that `orders` shows.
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
    /// If it has ended already, nothing happens.
    fn cancel(&mut self, key: &Key) -> Result<(), Fault>;
}

/// What there is at the broker at one moment.
#[derive(Clone, Debug)]
pub struct Moment {
    pub cash: f64,
    pub held: ByName<u64>,
    /// All orders, sorted by their keys. The key is read if the order is ours.
    pub orders: Vec<(Option<Key>, Known)>,
}

/// Asks until the orders are the same before and after the other questions. Without this a fill between two questions
/// would count twice or not at all.
pub fn moment(broker: &mut dyn Broker, pause: &mut dyn FnMut(), tries: usize) -> Result<Moment, Fault> {
    let mut before = orders(broker)?;
    for _ in 0..=tries {
        let (cash, held) = (broker.account()?.cash, broker.held()?);
        let after = orders(broker)?;
        if before != after {
            before = after;
            pause();
            continue;
        }
        if !cash.is_finite() {
            return Err(Fault::Input("the broker doesn't know the cash".into()));
        }
        return Ok(Moment {
            cash,
            held,
            orders: after,
        });
    }
    Err(Fault::Rule("the orders don't stay the same long enough".into()))
}

fn orders(broker: &mut dyn Broker) -> Result<Vec<(Option<Key>, Known)>, Fault> {
    let mut known = broker.orders()?;
    known.sort_by(|a, b| a.key.cmp(&b.key));
    let read = known.into_iter().map(|of| Ok((of.ours()?, of)));
    let all = read.collect::<Result<Vec<_>, Fault>>()?;
    match all.windows(2).find(|two| two[0].0.is_some() && two[0].0 == two[1].0) {
        Some(two) => Err(Fault::Input(format!("the broker has {} twice", two[0].1.key))),
        None => Ok(all),
    }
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
