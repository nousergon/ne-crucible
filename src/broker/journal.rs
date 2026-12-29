//! A write-ahead log: what a day was going to do, and then each order before it goes. So after a restart nobody has to
//! guess: the day goes on with the plan that it began with, and an order that is written down and that the broker doesn't
//! know may have gone, and a person must look.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, ErrorKind, Write as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::{Key, Known, Ticket};
use crate::{Fault, calendar::Date, opening::Notes, orders::ByName, trading_day::Waiting};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Written {
    #[serde(flatten)]
    pub ticket: Ticket,
    pub run: String,
    /// Seconds since 1970, in UTC.
    pub at: u64,
}

/// What a day began with. A second start of the same day goes on with it, because by then the account has changed.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Beginning {
    /// For the next session.
    pub notes: Notes,
    pub orders: Vec<Waiting>,
    pub run: String,
}

/// What we wrote, or nothing if a single character of it is another. So a field that is gone can't pass for an empty one.
fn whole<T: DeserializeOwned + Serialize>(text: &[u8]) -> Option<T> {
    let read = serde_json::from_slice(text).ok()?;
    (serde_json::to_vec(&read).ok()? == text).then_some(read)
}

/// What `once` could have written there. Another number in it isn't noticed. The file itself, so a link is no file, and a pipe isn't waited for.
pub(crate) fn read<T: DeserializeOwned + Serialize>(path: &Path) -> Option<T> {
    let file = fs::symlink_metadata(path).is_ok_and(|of| of.is_file());
    file.then(|| fs::read(path).ok())
        .flatten()
        .and_then(|text| whole(&text))
}

/// Writes a file that can be written only once, and only as something that can be read back. It is made whole in `around`
/// first. So a run that dies here leaves no half file, and what it was going to do never happened. A link, unlike a
/// rename, never replaces a file.
pub(crate) fn once<T: DeserializeOwned + PartialEq + Serialize>(
    around: &Path,
    what: &T,
    path: &Path,
) -> Result<(), Fault> {
    let bad = || Fault::Input("this can't be written down and read back".into());
    let text = serde_json::to_vec(what).map_err(|_| bad())?;
    // A number that isn't one would be written as nothing.
    if whole(&text).as_ref() != Some(what) {
        return Err(bad());
    }
    let draft = around.join(format!("{}.draft", uuid::Uuid::new_v4()));
    let mut file = File::create_new(&draft).map_err(|e| unusable(&e))?;
    file.write_all(&text).map_err(|e| unusable(&e))?;
    file.sync_all().map_err(|e| unusable(&e))?;
    let linked = fs::hard_link(&draft, path);
    fs::remove_file(&draft).map_err(|e| unusable(&e))?;
    linked.map_err(|e| unusable(&e))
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
    date: Date,
}

impl Journal {
    /// `folder` must be there. The day gets a folder of its own in it.
    pub fn open(folder: &Path, day: &str) -> Result<Self, Fault> {
        let date = Date::parse(day)?;
        let locked = alone(folder)?;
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
            date,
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
        once(&self.around, &written, &self.path(&ticket.key))?;
        sync(&self.folder)
    }

    /// Writes down what the day is going to do, before its first order. A day begins once.
    pub fn begin(&self, with: &Beginning) -> Result<(), Fault> {
        if with.notes.day != self.date || with.run.is_empty() || !self.read()?.is_empty() {
            return Err(Fault::Input(
                "a day begins with its own notes, a run and no order".into(),
            ));
        }
        once(&self.around, with, &self.beginning_of(self.date))?;
        sync(&self.around)
    }

    /// What this day began with, if it did, and the last day before it.
    pub fn beginnings(&self) -> Result<(Option<Beginning>, Option<Beginning>), Fault> {
        let mut days = BTreeSet::new();
        for entry in fs::read_dir(&self.around).map_err(|e| unusable(&e))? {
            let entry = entry.map_err(|e| unusable(&e))?;
            let name = entry.file_name().into_string().unwrap_or_default();
            let day = match name.strip_suffix(".json") {
                Some(day) => day,
                None if name.ends_with(".draft") => continue,
                // A day that never began has an empty folder. One with orders did, or the notes of that day would be missed.
                None if fs::read_dir(entry.path()).map_err(|e| unusable(&e))?.next().is_none() => continue,
                None => &name,
            };
            days.insert(Date::parse(day)?);
        }
        if days.last().is_some_and(|last| *last > self.date) {
            return Err(Fault::Rule("the journal has a later day already".into()));
        }
        // Each of them, because a day that nobody can read is a journal that somebody has touched.
        let all = days.into_iter().map(|day| self.beginning(day));
        let mut all = all.collect::<Result<Vec<_>, _>>()?;
        let today = all.pop_if(|of| of.notes.day == self.date);
        Ok((today, all.pop()))
    }

    fn beginning(&self, day: Date) -> Result<Beginning, Fault> {
        let read = read(&self.beginning_of(day));
        let right = read.filter(|of: &Beginning| of.notes.day == day && !of.run.is_empty());
        right.ok_or_else(|| Fault::Input(format!("nobody can read what {day} began with")))
    }

    fn beginning_of(&self, day: Date) -> PathBuf {
        self.around.join(format!("{day}.json"))
    }

    /// All orders of the day. A file that isn't one is a fault that names it, never a shorter list.
    pub fn read(&self) -> Result<Vec<Written>, Fault> {
        let mut all = Vec::new();
        for entry in fs::read_dir(&self.folder).map_err(|e| unusable(&e))? {
            let entry = entry.map_err(|e| unusable(&e))?;
            let known = |name: &str| {
                name.strip_suffix(".json")
                    .is_some_and(|hex| hex.bytes().all(|of| of.is_ascii_hexdigit()))
            };
            let name = entry.file_name().into_string().ok().filter(|name| known(name));
            let name = name.ok_or_else(|| Fault::Input("a file in the journal is no order".into()))?;
            let written = read(&entry.path());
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

/// Until this is closed no other run gets it for the same folder, also if the program dies.
pub(crate) fn alone(folder: &Path) -> Result<File, Fault> {
    let locked = File::open(folder).map_err(|e| unusable(&e))?;
    let done = locked.try_lock();
    done.map_err(|_| Fault::Rule("the journal can't be locked: another run may have it open".into()))?;
    Ok(locked)
}

fn sync(folder: &Path) -> Result<(), Fault> {
    let synced = File::open(folder).and_then(|folder| folder.sync_all());
    synced.map_err(|e| unusable(&e))
}

pub(crate) fn unusable(fault: &io::Error) -> Fault {
    Fault::Input(format!("the journal can't be used: {:?}", fault.kind()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{
        broker::{Broker, Kind, pretend::Pretend},
        orders::{Order, Side},
    };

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

    fn beginning(day: &str, peak: f64) -> Result<Beginning, Fault> {
        Ok(Beginning {
            notes: Notes {
                day: Date::parse(day)?,
                peak,
                lockouts: BTreeMap::new(),
                since: [("AAA".to_owned(), None), ("BBB".to_owned(), Some(Date::parse(day)?))].into(),
            },
            orders: vec![Waiting {
                order: Order {
                    name: "AAA".into(),
                    side: Side::Buy,
                    shares: 5,
                },
                sized: 0.1 + 0.2,
                support: None,
                at_once: true,
            }],
            run: "run".into(),
        })
    }

    #[test]
    fn a_second_start_or_the_next_day_forgets_what_a_day_began_with() -> Result<(), Fault> {
        let first = journal()?;
        assert_eq!(first.beginnings()?, (None, None));
        let of = beginning(DAY, 1000.0)?;
        assert!(first.begin(&beginning(DAY, f64::NAN)?).is_err());
        assert_eq!(first.beginnings()?, (None, None));
        first.begin(&of)?;
        assert!(first.begin(&beginning(DAY, 2000.0)?).is_err(), "a day begins once");
        assert_eq!(first.beginnings()?, (Some(of.clone()), None));
        let around = first.around.clone();
        drop(first);
        // The next one was opened and never began.
        drop(Journal::open(&around, "2026-03-09")?);
        let third = Journal::open(&around, "2026-03-10")?;
        assert_eq!(third.beginnings()?, (None, Some(of)));
        assert!(third.begin(&beginning(DAY, 1.0)?).is_err(), "notes of another day");
        drop(third);
        assert!(
            Journal::open(&around, "2026-03-05")?.beginnings().is_err(),
            "a later day began"
        );
        Ok(())
    }

    #[test]
    fn a_day_whose_notes_are_lost_or_damaged_is_passed_over() -> Result<(), Fault> {
        let first = journal()?;
        first.write(&ticket("AAA", 5), "run")?;
        assert!(first.begin(&beginning(DAY, 1000.0)?).is_err(), "after an order");
        assert!(first.beginnings().is_err());
        let around = first.around.clone();
        drop(first);
        let next = Journal::open(&around, "2026-03-09")?;
        assert!(next.beginnings().is_err());
        let path = around.join(format!("{DAY}.json"));
        let text = serde_json::to_string(&beginning(DAY, 1000.0)?)?;
        fs::write(&path, &text)?;
        assert!(next.beginnings()?.1.is_some());
        let lost = text.replace(r#","support":null"#, "");
        assert_ne!(lost, text);
        for bad in [&text[..text.len() / 2], &text.replace(DAY, "2026-03-05"), &lost] {
            fs::write(&path, bad)?;
            assert!(next.beginnings().is_err(), "{bad}");
        }
        // Whole, but somewhere else.
        let elsewhere = around.join("elsewhere.draft");
        fs::write(&elsewhere, &text)?;
        fs::remove_file(&path)?;
        std::os::unix::fs::symlink(&elsewhere, &path)?;
        assert!(next.beginnings().is_err());
        // Nor does a newer day that began hide it.
        next.begin(&beginning("2026-03-09", 1000.0)?)?;
        assert!(next.beginnings().is_err());
        fs::rename(&elsewhere, &path)?;
        assert!(next.beginnings()?.1.is_some_and(|of| of.notes.day.to_string() == DAY));
        Ok(())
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
