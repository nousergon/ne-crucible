//! A broker that writes each order down before it goes.

use std::collections::BTreeSet;

use tracing::warn;

use super::{
    Account, Broker, Key, Known, Ticket,
    journal::{Journal, Written},
};
use crate::{
    Fault,
    orders::{ByName, Order},
};

/// An order that is written down and that the broker doesn't know may have gone. So it counts as an open one in `orders`:
/// it goes at most once, a buy keeps its money, and the shares of a sell or a stop aren't sold again.
pub struct Logged<'a> {
    pub broker: &'a mut dyn Broker,
    pub journal: &'a Journal,
    pub run: &'a str,
}

impl Logged<'_> {
    /// The orders that may have gone or not. A person must look.
    pub fn unknown(&mut self) -> Result<Vec<Written>, Fault> {
        let known = self.broker.orders()?;
        self.journal.unknown(&known)
    }
}

impl Broker for Logged<'_> {
    fn account(&mut self) -> Result<Account, Fault> {
        self.broker.account()
    }

    fn held(&mut self) -> Result<ByName<u64>, Fault> {
        self.broker.held()
    }

    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
        self.broker.prices(names)
    }

    fn orders(&mut self) -> Result<Vec<Known>, Fault> {
        let mut orders = self.broker.orders()?;
        let unknown = self.journal.unknown(&orders)?.into_iter().map(|of| of.ticket);
        orders.extend(unknown.map(|of| Known {
            key: of.key.text(),
            order: Order {
                side: of.key.kind.side(),
                name: of.key.name,
                shares: of.shares,
            },
            stop: of.stop,
            filled: 0,
            average: 0.0,
            open: true,
        }));
        Ok(orders)
    }

    /// A fault if the order can't be written down, and then it didn't go. Whether the broker took it is seen in `orders`.
    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
        self.journal.write(ticket, self.run)?;
        if self.broker.place(ticket).is_err() {
            warn!(step = "an order went and nobody confirmed it", key = ticket.key.text());
        }
        Ok(())
    }

    fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
        self.broker.cancel(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{Kind, pretend::Pretend};

    const DAY: &str = "2026-03-06";

    #[test]
    fn an_order_that_nobody_confirmed_goes_again_or_is_forgotten() -> Result<(), Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-logged-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder)?;
        let journal = Journal::open(&folder, DAY)?;
        let mut broker = Pretend::new("PAPER", 1000.0, [("AAA".to_owned(), 5)].into());
        broker.price("AAA", 10.0)?;
        let ticket = Ticket {
            key: Key {
                day: DAY.into(),
                name: "AAA".into(),
                kind: Kind::Stop(1),
            },
            shares: 5,
            stop: Some(8.0),
            sized: 10.0,
        };
        // It is written down first, so this is also what is there after a run that died.
        broker.down = true;
        let mut logged = Logged {
            broker: &mut broker,
            journal: &journal,
            run: "run",
        };
        logged.place(&ticket)?;
        assert!(logged.orders().is_err(), "nothing answers");
        broker.down = false;
        let mut logged = Logged {
            broker: &mut broker,
            journal: &journal,
            run: "next",
        };
        assert!(logged.place(&ticket).is_err(), "it goes twice");
        assert_eq!(logged.unknown()?[0].ticket, ticket);
        let orders = logged.orders()?;
        let open = |of: &Known| (of.key.clone(), of.order.shares, of.stop, of.open);
        assert_eq!(orders.len(), 1);
        assert_eq!(open(&orders[0]), (ticket.key.text(), 5, Some(8.0), true));
        assert_eq!(orders[0].ours()?, Some(ticket.key.clone()));
        // The broker did get it, and says so late.
        broker.place(&ticket)?;
        let mut logged = Logged {
            broker: &mut broker,
            journal: &journal,
            run: "next",
        };
        assert!(logged.unknown()?.is_empty());
        assert_eq!(logged.orders()?.len(), 1);
        Ok(())
    }
}
