//! Each order written down before it goes, so that after a restart nobody has to guess whether it went.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{Known, Ticket};
use crate::{Fault, orders::Side};

/// An order that was written down before it was sent.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Written {
    pub key: String,
    pub side: Side,
    pub shares: u64,
    pub stop: Option<f64>,
    /// The price at which its shares were counted.
    pub sized: f64,
    pub run: String,
    /// Whole seconds since 1970, in UTC.
    pub at: u64,
}

/// The orders of one day, written down before they go.
#[derive(Clone, Debug)]
pub struct Journal {
    folder: PathBuf,
    day: String,
}

impl Journal {
    /// Opens the folder of `day`, making it if it is missing.
    pub fn open(folder: &Path, day: &str) -> Result<Self, Fault> {
        if !is_day(day) {
            return Err(Fault::Input(format!("{day} is not a day")));
        }
        let folder = folder.join(day);
        fs::create_dir_all(&folder)?;
        Ok(Self {
            folder,
            day: day.to_owned(),
        })
    }

    /// Writes the order down before it goes. An order already written down is a fault, and its file stays as it was.
    pub fn write(&self, ticket: &Ticket, sized: f64, run: &str) -> Result<(), Fault> {
        if ticket.key.day != self.day {
            return Err(Fault::Input(format!(
                "{} is not an order of {}",
                ticket.key.text(),
                self.day
            )));
        }
        if !(sized.is_finite() && sized > 0.0) {
            return Err(Fault::Input(format!("{} has no usable price", ticket.key.text())));
        }
        let written = Written {
            key: ticket.key.text(),
            side: ticket.side(),
            shares: ticket.shares,
            stop: ticket.stop,
            sized,
            run: run.to_owned(),
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| Fault::Input("the clock is before 1970".into()))?
                .as_secs(),
        };
        let bytes = serde_json::to_vec(&written)?;
        let path = self.path(&written.key);
        let mut file = File::create_new(&path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        File::open(&self.folder)?.sync_all()?;
        Ok(())
    }

    /// Every order written down for the day. A file that can't be read is a fault that names it.
    pub fn read(&self) -> Result<Vec<Written>, Fault> {
        let mut paths: Vec<PathBuf> = fs::read_dir(&self.folder)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()?;
        paths.sort();
        let mut written = Vec::with_capacity(paths.len());
        for path in paths {
            let bytes = fs::read(&path).map_err(|e| Fault::Input(format!("{} can't be read: {e}", path.display())))?;
            let order = serde_json::from_slice(&bytes)
                .map_err(|e| Fault::Input(format!("{} can't be read: {e}", path.display())))?;
            written.push(order);
        }
        Ok(written)
    }

    /// The written orders whose keys the broker doesn't have.
    pub fn unknown(&self, known: &[Known]) -> Result<Vec<Written>, Fault> {
        let known: BTreeSet<&str> = known.iter().map(|of| of.key.as_str()).collect();
        Ok(self
            .read()?
            .into_iter()
            .filter(|written| !known.contains(written.key.as_str()))
            .collect())
    }

    /// The file name is the key's text in hex, so it stays in the folder and no two keys share it.
    fn path(&self, key: &str) -> PathBuf {
        let name: String = key.bytes().map(|byte| format!("{byte:02x}")).collect();
        self.folder.join(format!("{name}.json"))
    }
}

/// A real `YYYY-MM-DD` day.
fn is_day(day: &str) -> bool {
    let bytes = day.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let digits = |from: usize, to: usize| -> Option<u32> {
        let text = day.get(from..to)?;
        text.bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| text.parse().ok())?
    };
    let (Some(y), Some(m), Some(d)) = (digits(0, 4), digits(5, 7), digits(8, 10)) else {
        return false;
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    (1..=days).contains(&d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        broker::{Key, Kind},
        orders::Order,
    };
    use uuid::Uuid;

    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!("ne-crucible-{}", Uuid::new_v4()))
    }

    fn ticket(day: &str, name: &str, kind: Kind, shares: u64, stop: Option<f64>) -> Ticket {
        Ticket {
            key: Key {
                day: day.into(),
                name: name.into(),
                kind,
            },
            shares,
            stop,
        }
    }

    #[test]
    fn the_same_order_twice() -> Result<(), Fault> {
        let folder = temp();
        let journal = Journal::open(&folder, "2026-03-06")?;
        let order = ticket("2026-03-06", "AAA", Kind::Buy, 10, None);
        journal.write(&order, 12.0, "run-1")?;
        let before = fs::read_dir(folder.join("2026-03-06"))?.next().unwrap()?.path();
        let bytes = fs::read(&before)?;
        assert!(
            journal.write(&order, 13.0, "run-2").is_err(),
            "the same order went twice"
        );
        assert_eq!(fs::read(&before)?, bytes, "the first file was changed");
        assert_eq!(journal.read()?.len(), 1);
        fs::remove_dir_all(folder)?;
        Ok(())
    }

    #[test]
    fn an_order_that_went_and_one_the_broker_never_got() -> Result<(), Fault> {
        let folder = temp();
        let journal = Journal::open(&folder, "2026-03-06")?;
        let went = ticket("2026-03-06", "AAA", Kind::Buy, 10, None);
        let lost = ticket("2026-03-06", "BBB", Kind::Sell, 5, Some(18.0));
        journal.write(&went, 12.0, "run-1")?;
        journal.write(&lost, 19.0, "run-1")?;
        let known = [Known {
            key: went.key.text(),
            order: Order {
                name: "AAA".into(),
                side: Side::Buy,
                shares: 10,
            },
            stop: None,
            filled: 10,
            average: 12.0,
            open: false,
        }];
        let unknown = journal.unknown(&known)?;
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0].key, lost.key.text());
        assert_eq!(unknown[0].side, Side::Sell);
        assert_eq!(unknown[0].shares, 5);
        assert_eq!(unknown[0].stop, Some(18.0));
        assert_eq!(unknown[0].sized, 19.0);
        assert_eq!(unknown[0].run, "run-1");
        assert!(unknown[0].at > 0);
        fs::remove_dir_all(folder)?;
        Ok(())
    }

    #[test]
    fn a_ticker_with_a_slash() -> Result<(), Fault> {
        let folder = temp();
        let journal = Journal::open(&folder, "2026-03-06")?;
        let slash = ticket("2026-03-06", "BRK/B", Kind::Buy, 1, None);
        let dot = ticket("2026-03-06", "../BRK B", Kind::Sell, 2, None);
        journal.write(&slash, 10.0, "run-1")?;
        journal.write(&dot, 20.0, "run-1")?;
        let day = folder.join("2026-03-06");
        assert_eq!(fs::read_dir(&day)?.count(), 2, "two keys shared a file");
        assert_eq!(fs::read_dir(&folder)?.count(), 1, "a file left the day's folder");
        let keys: BTreeSet<String> = journal.read()?.into_iter().map(|written| written.key).collect();
        assert_eq!(keys, [slash.key.text(), dot.key.text()].into());
        fs::remove_dir_all(folder)?;
        Ok(())
    }

    #[test]
    fn a_file_cut_off_in_the_middle() -> Result<(), Fault> {
        let folder = temp();
        let journal = Journal::open(&folder, "2026-03-06")?;
        journal.write(&ticket("2026-03-06", "AAA", Kind::Buy, 10, None), 12.0, "run-1")?;
        let path = fs::read_dir(folder.join("2026-03-06"))?.next().unwrap()?.path();
        let bytes = fs::read(&path)?;
        fs::write(&path, &bytes[..bytes.len() / 2])?;
        let error = journal.read().expect_err("a cut off file was taken for an order");
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(error.to_string().contains(name.as_ref()), "{error}");
        fs::remove_dir_all(folder)?;
        Ok(())
    }

    #[test]
    fn a_day_that_is_not_one() {
        let folder = temp();
        for day in ["2026-3-6", "2026-02-30", "2026-03-06/../x", ""] {
            assert!(Journal::open(&folder, day).is_err(), "{day}");
        }
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn orders_are_written_with_their_fields() -> Result<(), Fault> {
        let folder = temp();
        let journal = Journal::open(&folder, "2026-03-06")?;
        let order = ticket("2026-03-06", "AAA", Kind::Stop(2), 4, Some(9.5));
        journal.write(&order, 10.0, "run-1")?;
        let written = &journal.read()?[0];
        assert_eq!(written.key, order.key.text());
        assert_eq!(written.side, Side::Sell);
        assert_eq!(written.shares, 4);
        assert_eq!(written.stop, Some(9.5));
        assert_eq!(written.sized, 10.0);
        assert_eq!(written.run, "run-1");
        fs::remove_dir_all(folder)?;
        Ok(())
    }
}
