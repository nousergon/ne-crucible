//! A write-ahead log of the orders of one day: each is on the disk before it goes. So after a restart nobody has to
//! guess: an order that is written down and that the broker doesn't know may have gone, and a person must look.

use std::{
    fs::{self, File},
    io::{self, ErrorKind, Write as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{Key, Known, Ticket};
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
///
/// While it is open nobody else can open one in the same folder, for any day. Two runs at once would each decide without
/// the orders of the other.
#[derive(Debug)]
pub struct Journal {
    around: PathBuf,
    /// The folder around the day's. The system locks it for us until this is closed, also if the program dies.
    _locked: File,
    folder: PathBuf,
    day: String,
}

impl Journal {
    /// `folder` must be there. The day gets a folder of its own in it.
    pub fn open(folder: &Path, day: &str) -> Result<Self, Fault> {
        Date::parse(day)?;
        let locked = File::open(folder).map_err(|e| unusable(&e))?;
        locked
            .try_lock()
            .map_err(|_| Fault::Rule("the journal can't be locked: another run may have it open".into()))?;
        let of_day = folder.join(day);
        if let Err(fault) = fs::create_dir(&of_day)
            && fault.kind() != ErrorKind::AlreadyExists
        {
            return Err(unusable(&fault));
        }
        // Not a file, and not a link to somewhere else.
        if !fs::symlink_metadata(&of_day).map_err(|e| unusable(&e))?.is_dir() {
            return Err(Fault::Input("the day of the journal is no folder".into()));
        }
        // A new folder is lost with the power until the one around it is on the disk.
        sync(folder)?;
        Ok(Self {
            around: folder.to_owned(),
            _locked: locked,
            folder: of_day,
            day: day.to_owned(),
        })
    }

    pub fn day(&self) -> &str {
        &self.day
    }

    /// Returns once the order is on the disk. One that is written down already is a fault, and stays as it was.
    pub fn write(&self, ticket: &Ticket, run: &str) -> Result<(), Fault> {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let written = Written {
            ticket: ticket.clone(),
            run: run.to_owned(),
            at: since
                .map_err(|_| Fault::Rule("the clock is before 1970".into()))?
                .as_secs(),
        };
        self.check(&written)?;
        let text = serde_json::to_vec(&written).map_err(|_| Fault::Input("an order can't be written down".into()))?;
        // Whole in the folder around the day's first. So a run that dies here leaves no half order in the journal, and
        // its order never went. A link, unlike a rename, never replaces a file.
        let draft = self.around.join(format!("{}.draft", uuid::Uuid::new_v4()));
        let mut file = File::create_new(&draft).map_err(|e| unusable(&e))?;
        file.write_all(&text).map_err(|e| unusable(&e))?;
        file.sync_all().map_err(|e| unusable(&e))?;
        let linked = fs::hard_link(&draft, self.path(&ticket.key));
        fs::remove_file(&draft).map_err(|e| unusable(&e))?;
        linked.map_err(|e| unusable(&e))?;
        sync(&self.folder)
    }

    /// All orders of the day. A file that isn't one is a fault that names it, never a shorter list.
    pub fn read(&self) -> Result<Vec<Written>, Fault> {
        let mut all = Vec::new();
        for entry in fs::read_dir(&self.folder).map_err(|e| unusable(&e))? {
            let entry = entry.map_err(|e| unusable(&e))?;
            let path = entry.path();
            let known = |name: &str| {
                name.strip_suffix(".json")
                    .is_some_and(|hex| hex.bytes().all(|of| of.is_ascii_hexdigit()))
            };
            let name = entry.file_name().into_string().ok().filter(|name| known(name));
            let name = name.ok_or_else(|| Fault::Input("a file in the journal is no order".into()))?;
            // Of the entry itself, so a link is no file, and a pipe isn't waited for.
            let file = entry.file_type().is_ok_and(|of| of.is_file());
            let text = file.then(|| fs::read(&path).ok()).flatten();
            let written = text.and_then(|text| serde_json::from_slice(&text).ok());
            let right = |of: &Written| self.check(of).is_ok() && file_name(&of.ticket.key) == name;
            let bad = || Fault::Input(format!("{name} in the journal is no whole order"));
            all.push(written.filter(right).ok_or_else(bad)?);
        }
        Ok(all)
    }

    /// The price at which each buy or sell of the day was sized. A name has one of them a day.
    pub fn sized(&self) -> Result<ByName<f64>, Fault> {
        let written = self.read()?.into_iter().map(|of| of.ticket);
        let traded = written.filter(|of| !of.key.kind.is_stop());
        Ok(traded.map(|of| (of.key.name, of.sized)).collect())
    }

    /// The written orders that the broker doesn't have. An order of ours that it has and that isn't written down with
    /// the same shares is a fault.
    pub fn unknown(&self, known: &[Known]) -> Result<Vec<Written>, Fault> {
        let mut unknown = self.read()?;
        for of in known {
            let Some(key) = of.ours()?.filter(|key| key.day == self.day) else {
                continue;
            };
            let same = |written: &Written| written.ticket.key == key && written.ticket.shares == of.order.shares;
            let i = unknown.iter().position(same);
            // Also if the broker has it twice.
            let i = i.ok_or_else(|| Fault::Rule(format!("{} isn't in the journal like that", file_name(&key))))?;
            unknown.remove(i);
        }
        Ok(unknown)
    }

    fn check(&self, of: &Written) -> Result<(), Fault> {
        if of.ticket.key.day != self.day || of.run.is_empty() {
            return Err(Fault::Input("the order is of another day or of no run".into()));
        }
        of.ticket.check()
    }

    fn path(&self, key: &Key) -> PathBuf {
        self.folder.join(file_name(key))
    }
}

/// In hex, because a key has slashes, and so may a ticker. A fault names an order by it.
fn file_name(key: &Key) -> String {
    let name: String = key.text().bytes().map(|byte| format!("{byte:02x}")).collect();
    name + ".json"
}

fn sync(folder: &Path) -> Result<(), Fault> {
    let synced = File::open(folder).and_then(|folder| folder.sync_all());
    synced.map_err(|e| unusable(&e))
}

fn unusable(fault: &io::Error) -> Fault {
    Fault::Input(format!("the journal can't be used: {:?}", fault.kind()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{Broker, Kind, pretend::Pretend};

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
        assert_eq!(fs::read_dir(&journal.around)?.count(), 1, "a draft was left behind");
        assert_eq!((all.len(), all[0].ticket.shares, all[0].run.as_str()), (1, 5, "first"));
        assert_eq!(journal.sized()?, [("AAA".to_owned(), 1.0)].into());
        Ok(())
    }

    #[test]
    fn an_order_that_the_broker_never_got_is_named_and_one_nobody_wrote_down_is_a_fault() -> Result<(), Fault> {
        let journal = journal()?;
        let mut broker = Pretend::new("PAPER", 1000.0, ByName::new());
        for name in ["AAA", "BBB", "CCC"] {
            broker.price(name, 1.0)?;
        }
        for name in ["AAA", "BBB"] {
            journal.write(&ticket(name, 5), "run")?;
        }
        broker.place(&ticket("AAA", 5))?;
        let unknown = journal.unknown(&broker.orders()?)?;
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0].ticket, ticket("BBB", 5));
        let twice = [broker.orders()?, broker.orders()?].concat();
        assert!(journal.unknown(&twice).is_err());
        // Other shares than it was written down with.
        broker.place(&ticket("BBB", 6))?;
        assert!(journal.unknown(&broker.orders()?).is_err());
        Ok(())
    }

    #[test]
    fn an_order_under_another_name_or_behind_a_link_is_not_passed_over() -> Result<(), Fault> {
        let journal = journal()?;
        let of = ticket("AAA", 5);
        journal.write(&of, "run")?;
        let (right, other) = (journal.path(&of.key), journal.around.join("other"));
        let mut renamed = right.clone();
        renamed.set_extension("json.draft");
        fs::rename(&right, &renamed)?;
        assert!(journal.read().is_err());
        fs::rename(&renamed, &other)?;
        std::os::unix::fs::symlink(&other, &right)?;
        assert!(journal.read().is_err());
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
    fn a_run_that_died_while_writing_does_not_block_the_next_one() -> Result<(), Fault> {
        let journal = journal()?;
        fs::write(journal.around.join("a.draft"), "{\"key\":")?;
        assert!(journal.read()?.is_empty());
        journal.write(&ticket("AAA", 5), "run")?;
        assert_eq!(journal.read()?.len(), 1);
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
            assert!(fault.contains(&file_name(&of.key)) && !fault.contains("AAA"), "{fault}");
        }
        Ok(())
    }

    #[test]
    fn the_same_day_written_in_another_way_or_a_link_does_not_get_a_second_journal() -> Result<(), Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-journal-{}", uuid::Uuid::new_v4()));
        assert!(Journal::open(&folder, DAY).is_err(), "nobody made the folder");
        fs::create_dir(&folder)?;
        for day in ["2026-+3-06", "+026-03-06", "2026-03-+6", "2026-3-6", "../2026-03-06"] {
            assert!(Journal::open(&folder, day).is_err(), "{day}");
        }
        fs::write(folder.join("2026-03-09"), "")?;
        std::os::unix::fs::symlink(&folder, folder.join("2026-03-10"))?;
        for day in ["2026-03-09", "2026-03-10"] {
            assert!(Journal::open(&folder, day).is_err(), "{day}");
        }
        Ok(())
    }

    #[test]
    fn two_runs_at_once_spend_the_same_money() -> Result<(), Fault> {
        let folder = std::env::temp_dir().join(format!("ne-crucible-journal-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&folder)?;
        let first = Journal::open(&folder, DAY)?;
        for day in [DAY, "2026-03-09"] {
            assert!(Journal::open(&folder, day).is_err(), "{day}");
        }
        first.write(&ticket("AAA", 5), "first")?;
        drop(first);
        // The next run finds what the first one wrote.
        assert_eq!(Journal::open(&folder, DAY)?.read()?.len(), 1);
        Ok(())
    }

    #[test]
    fn an_order_of_another_day_of_no_stock_or_of_no_run_is_not_written() -> Result<(), Fault> {
        let journal = journal()?;
        let mut other = ticket("AAA", 5);
        other.key.day = "2026-03-05".into();
        assert!(journal.write(&other, "run").is_err());
        assert!(journal.write(&ticket("", 5), "run").is_err());
        assert!(journal.write(&ticket("AAA", 5), "").is_err());
        assert!(journal.read()?.is_empty());
        Ok(())
    }
}
