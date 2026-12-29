//! A write-ahead log of the orders of one day: each is on the disk before it goes. So after a restart nobody has to
//! guess: an order that is written down and that the broker doesn't know may have gone, and a person must look.

use std::{
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{Key, Known, Ticket};
use crate::{Fault, calendar::Date, orders::Side};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Written {
    pub key: String,
    pub side: Side,
    pub shares: u64,
    pub stop: Option<f64>,
    /// The price that its shares were counted with.
    pub sized: f64,
    pub run: String,
    /// Seconds since 1970, in UTC.
    pub at: u64,
}

/// One file for each order, because a file can be made only once: the disk itself refuses the same order twice.
#[derive(Clone, Debug)]
pub struct Journal {
    folder: PathBuf,
    day: String,
}

impl Journal {
    pub fn open(folder: &Path, day: &str) -> Result<Self, Fault> {
        Date::parse(day)?;
        let of_day = folder.join(day);
        fs::create_dir_all(&of_day)?;
        // A new folder is lost with the power until the one around it is on the disk.
        File::open(folder)?.sync_all()?;
        Ok(Self {
            folder: of_day,
            day: day.to_owned(),
        })
    }

    /// Returns once the order is on the disk. One that is written down already is a fault, and stays as it was.
    pub fn write(&self, ticket: &Ticket, sized: f64, run: &str) -> Result<(), Fault> {
        let key = ticket.key.text();
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let written = Written {
            side: ticket.side(),
            shares: ticket.shares,
            stop: ticket.stop,
            sized,
            run: run.to_owned(),
            at: since
                .map_err(|_| Fault::Rule("the clock is before 1970".into()))?
                .as_secs(),
            key,
        };
        let path = self.path(&written.key);
        if !self.is_whole(&written) {
            return Err(Fault::Input(format!("{} can't be written down", written.key)));
        }
        let text = serde_json::to_vec(&written)?;
        let mut file = File::create_new(path)?;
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
            let of: Option<Written> = serde_json::from_slice(&fs::read(&path)?).ok();
            let of = of.filter(|of| self.is_whole(of) && self.path(&of.key) == path);
            all.push(of.ok_or_else(|| Fault::Input(format!("{} is no whole order", path.display())))?);
        }
        all.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(all)
    }

    /// Those that the broker doesn't have.
    pub fn unknown(&self, known: &[Known]) -> Result<Vec<Written>, Fault> {
        let mut all = self.read()?;
        all.retain(|written| known.iter().all(|of| of.key != written.key));
        Ok(all)
    }

    fn is_whole(&self, of: &Written) -> bool {
        let ours = Key::read(&of.key).is_some_and(|key| key.day == self.day);
        ours && of.shares > 0 && of.sized.is_finite() && of.sized > 0.0
    }

    /// In hex, because a key has slashes, and so may a ticker.
    fn path(&self, key: &str) -> PathBuf {
        let name: String = key.bytes().map(|byte| format!("{byte:02x}")).collect();
        self.folder.join(name + ".json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{Broker, Kind, pretend::Pretend},
        orders::ByName,
    };

    const DAY: &str = "2026-03-06";

    fn journal() -> Result<Journal, Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-journal-{}", uuid::Uuid::new_v4()));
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
        }
    }

    #[test]
    fn the_same_order_twice_is_refused_and_the_first_stays() -> Result<(), Fault> {
        let journal = journal()?;
        journal.write(&ticket("AAA", 5), 100.0, "first")?;
        assert!(journal.write(&ticket("AAA", 9), 100.0, "second").is_err());
        let all = journal.read()?;
        assert_eq!((all.len(), all[0].shares, all[0].run.as_str()), (1, 5, "first"));
        Ok(())
    }

    #[test]
    fn an_order_that_the_broker_never_got_is_named() -> Result<(), Fault> {
        let journal = journal()?;
        let mut broker = Pretend::new("PAPER", 1000.0, ByName::new());
        broker.price("AAA", 1.0)?;
        for name in ["AAA", "BBB"] {
            journal.write(&ticket(name, 5), 1.0, "run")?;
        }
        broker.place(&ticket("AAA", 5))?;
        let unknown = journal.unknown(&broker.orders()?)?;
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0].key, ticket("BBB", 5).key.text());
        Ok(())
    }

    #[test]
    fn a_ticker_with_a_slash_does_not_leave_the_folder() -> Result<(), Fault> {
        let journal = journal()?;
        for name in ["../../AAA", "B/A", "B.A", "B A"] {
            journal.write(&ticket(name, 5), 1.0, "run")?;
        }
        assert_eq!(fs::read_dir(&journal.folder)?.count(), 4);
        assert_eq!(journal.read()?.len(), 4);
        Ok(())
    }

    #[test]
    fn a_file_cut_off_in_the_middle_is_named_and_not_left_out() -> Result<(), Fault> {
        let journal = journal()?;
        journal.write(&ticket("AAA", 5), 1.0, "run")?;
        let path = journal.path(&ticket("AAA", 5).key.text());
        let text = fs::read(&path)?;
        fs::write(&path, &text[..text.len() / 2])?;
        let fault = journal.read().err().map(|fault| fault.to_string()).unwrap_or_default();
        assert!(fault.contains(&path.display().to_string()), "{fault}");
        Ok(())
    }

    #[test]
    fn an_order_of_another_day_or_without_a_price_is_not_written() -> Result<(), Fault> {
        let journal = journal()?;
        let mut other = ticket("AAA", 5);
        other.key.day = "2026-03-05".into();
        assert!(journal.write(&other, 1.0, "run").is_err());
        assert!(journal.write(&ticket("AAA", 5), f64::NAN, "run").is_err());
        assert!(journal.read()?.is_empty());
        Ok(())
    }
}
