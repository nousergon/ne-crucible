//! A write-ahead log of the orders of one day: each is on the disk before it goes. So after a restart nobody has to
//! guess: an order that is written down and that the broker doesn't know may have gone, and a person must look.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{ErrorKind, Write as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{Account, Broker, Key, Known, Moment, Ticket};
use crate::{Fault, calendar::Date, orders::ByName};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Written {
    #[serde(flatten)]
    pub ticket: Ticket,
    pub run: String,
    /// Seconds since 1970, in UTC.
    pub at: u64,
}

/// One file for each order, because a file can be made only once: the disk itself refuses the same order twice.
#[derive(Clone, Debug)]
pub struct Journal {
    folder: PathBuf,
    /// The day whose orders these are.
    pub(super) day: String,
}

impl Journal {
    /// `folder` must be there. The day gets a folder of its own in it.
    pub fn open(folder: &Path, day: &str) -> Result<Self, Fault> {
        Date::parse(day)?;
        let of_day = folder.join(day);
        match fs::create_dir(&of_day) {
            Err(fault) if fault.kind() != ErrorKind::AlreadyExists => return Err(fault.into()),
            // A new folder is lost with the power until the one around it is on the disk.
            _ => File::open(folder)?.sync_all()?,
        }
        Ok(Self {
            folder: of_day,
            day: day.to_owned(),
        })
    }

    /// Returns once the order is on the disk. One that is written down already is a fault, and stays as it was.
    pub fn write(&self, ticket: &Ticket, run: &str) -> Result<(), Fault> {
        self.check(ticket)?;
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let written = Written {
            ticket: ticket.clone(),
            run: run.to_owned(),
            at: since
                .map_err(|_| Fault::Rule("the clock is before 1970".into()))?
                .as_secs(),
        };
        let text = serde_json::to_vec(&written)?;
        let mut file = File::create_new(self.path(&ticket.key))?;
        file.write_all(&text)?;
        file.sync_all()?;
        File::open(&self.folder)?.sync_all()?;
        Ok(())
    }

    /// All orders of the day. A file that isn't one is a fault that names it, never a shorter list.
    pub fn read(&self) -> Result<Vec<Written>, Fault> {
        let mut all = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let path = entry?.path();
            let written = fs::read(&path).ok().and_then(|text| serde_json::from_slice(&text).ok());
            let right = |of: &Written| self.check(&of.ticket).is_ok() && self.path(&of.ticket.key) == path;
            let bad = || Fault::Input(format!("{} is no whole order", path.display()));
            all.push(written.filter(right).ok_or_else(bad)?);
        }
        Ok(all)
    }

    /// All orders of the day, and the keys of those that the broker doesn't have. An order that the broker has and that
    /// isn't written down like that is a fault.
    pub fn compare(&self, now: &Moment) -> Result<(Vec<Written>, Vec<String>), Fault> {
        let written = self.read()?;
        let mut unknown: BTreeSet<String> = written.iter().map(|of| of.ticket.key.text()).collect();
        for (key, of) in &now.orders {
            let Some(key) = key.as_ref().filter(|key| key.day == self.day) else {
                continue;
            };
            let same = |written: &Written| written.ticket.key == *key && written.ticket.shares == of.order.shares;
            if !written.iter().any(same) {
                return Err(Fault::Rule(format!("{} went and isn't written down like that", of.key)));
            }
            unknown.remove(&of.key);
        }
        Ok((written, unknown.into_iter().collect()))
    }

    fn check(&self, ticket: &Ticket) -> Result<(), Fault> {
        if ticket.key.day != self.day {
            return Err(Fault::Input(format!("{} is of another day", ticket.key.text())));
        }
        ticket.check()
    }

    /// In hex, because a key has slashes, and so may a ticker.
    fn path(&self, key: &Key) -> PathBuf {
        let name: String = key.text().bytes().map(|byte| format!("{byte:02x}")).collect();
        self.folder.join(name + ".json")
    }
}

/// A broker that gets no order, also no stop, before it is written down.
pub struct Logged<'a> {
    pub broker: &'a mut dyn Broker,
    pub journal: &'a Journal,
    pub run: &'a str,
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
        self.broker.orders()
    }

    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
        self.journal.write(ticket, self.run)?;
        self.broker.place(ticket)
    }

    fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
        self.broker.cancel(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{Kind, moment, pretend::Pretend};

    const DAY: &str = "2026-03-06";

    fn journal() -> Result<Journal, Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-journal-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&folder)?;
        Journal::open(&folder, DAY)
    }

    fn ticket(name: &str, shares: u64) -> Ticket {
        Ticket {
            key: Key {
                day: DAY.into(),
                name: name.into(),
                kind: Kind::Buy,
            },
            shares,
            stop: None,
            sized: 1.0,
        }
    }

    #[test]
    fn the_same_order_twice_is_refused_and_the_first_stays() -> Result<(), Fault> {
        let journal = journal()?;
        journal.write(&ticket("AAA", 5), "first")?;
        assert!(journal.write(&ticket("AAA", 9), "second").is_err());
        let all = journal.read()?;
        assert_eq!((all.len(), all[0].ticket.shares, all[0].run.as_str()), (1, 5, "first"));
        Ok(())
    }

    #[test]
    fn an_order_that_the_broker_never_got_is_named_and_one_nobody_wrote_down_is_a_fault() -> Result<(), Fault> {
        let journal = journal()?;
        let mut broker = Pretend::new("PAPER", 1000.0, ByName::new());
        for name in ["AAA", "BBB", "CCC"] {
            broker.price(name, 1.0)?;
        }
        journal.write(&ticket("BBB", 5), "run")?;
        let mut logged = Logged {
            broker: &mut broker,
            journal: &journal,
            run: "run",
        };
        logged.place(&ticket("AAA", 5))?;
        let (_, unknown) = journal.compare(&moment(&mut broker, &mut || {}, 0)?)?;
        assert_eq!(unknown, [ticket("BBB", 5).key.text()]);
        // Other shares than it was sent with.
        broker.place(&ticket("BBB", 6))?;
        assert!(journal.compare(&moment(&mut broker, &mut || {}, 0)?).is_err());
        Ok(())
    }

    #[test]
    fn a_ticker_with_a_slash_does_not_leave_the_folder() -> Result<(), Fault> {
        let journal = journal()?;
        for name in ["../../AAA", "B/A", "B.A", "B A"] {
            journal.write(&ticket(name, 5), "run")?;
        }
        assert_eq!(fs::read_dir(&journal.folder)?.count(), 4);
        assert_eq!(journal.read()?.len(), 4);
        Ok(())
    }

    #[test]
    fn a_damaged_file_is_named_and_not_left_out() -> Result<(), Fault> {
        let journal = journal()?;
        let of = ticket("AAA", 5);
        journal.write(&of, "run")?;
        let path = journal.path(&of.key);
        let text = fs::read_to_string(&path)?;
        let half = text[..text.len() / 2].to_owned();
        for bad in [half, text.replace("/buy", "/sell"), text.replace(":5,", ":0,")] {
            assert_ne!(bad, text);
            fs::write(&path, bad)?;
            let fault = journal.read().err().map(|fault| fault.to_string()).unwrap_or_default();
            assert!(fault.contains(&path.display().to_string()), "{fault}");
        }
        Ok(())
    }

    #[test]
    fn an_order_of_another_day_is_not_written() -> Result<(), Fault> {
        let journal = journal()?;
        let mut other = ticket("AAA", 5);
        other.key.day = "2026-03-05".into();
        assert!(journal.write(&other, "run").is_err());
        assert!(journal.read()?.is_empty());
        Ok(())
    }
}
