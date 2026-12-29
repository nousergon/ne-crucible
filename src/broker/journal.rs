//! Each order written down before it goes, so that after a restart nobody has to guess whether it went.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{Key, Known, Ticket, usable};
use crate::{Fault, calendar::Date, orders::Side};

/// An order that was written down before it was sent.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Written {
    pub key: String,
    pub side: Side,
    pub shares: u64,
    // A market order records an explicit null. A missing field is a damaged record.
    #[serde(deserialize_with = "Option::deserialize")]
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
        if !Date::parse(day).is_ok_and(|date| date.to_string() == day) {
            return Err(Fault::Input("invalid journal day".into()));
        }
        let folder = std::path::absolute(folder.join(day)).map_err(io_fault)?;
        // Sync the day's parent even if another opener made the day first.
        // If we also create the journal root, persist each new directory entry.
        let mut parents = Vec::new();
        for parent in folder.ancestors().skip(1) {
            parents.push(parent);
            if parent.try_exists().map_err(io_fault)? {
                break;
            }
        }
        fs::create_dir_all(&folder).map_err(io_fault)?;
        for parent in parents {
            sync_folder(parent)?;
        }
        Ok(Self {
            folder,
            day: day.to_owned(),
        })
    }

    /// Writes the order down before it goes. An order already written down is a fault, and its file stays as it was.
    pub fn write(&self, ticket: &Ticket, sized: f64, run: &str) -> Result<(), Fault> {
        self.validate(ticket, sized, run)?;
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
        let bytes = serde_json::to_vec(&written).map_err(|_| Fault::Input("journal order can't be encoded".into()))?;
        let path = self.path(&written.key);
        let mut file = File::create_new(&path).map_err(io_fault)?;
        file.write_all(&bytes).map_err(io_fault)?;
        file.sync_all().map_err(io_fault)?;
        sync_folder(&self.folder)
    }

    fn validate(&self, ticket: &Ticket, sized: f64, run: &str) -> Result<(), Fault> {
        ticket.validate()?;
        if ticket.key.day != self.day || ticket.key.name.trim().is_empty() || !usable(sized) || run.trim().is_empty() {
            return Err(Fault::Input("invalid journal order".into()));
        }
        Ok(())
    }

    /// Every order written down for the day. A file that can't be read is a fault that names it.
    pub fn read(&self) -> Result<Vec<Written>, Fault> {
        let mut paths: Vec<PathBuf> = fs::read_dir(&self.folder)
            .map_err(io_fault)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()
            .map_err(io_fault)?;
        paths.sort();
        let mut written = Vec::with_capacity(paths.len());
        for path in paths {
            let bad = || {
                Fault::Input(format!(
                    "invalid or unreadable journal file {:?}",
                    path.file_name().unwrap_or_default()
                ))
            };
            if !path.symlink_metadata().map_err(|_| bad())?.is_file() {
                return Err(bad());
            }
            let bytes = fs::read(&path).map_err(|_| bad())?;
            let order: Written = serde_json::from_slice(&bytes).map_err(|_| bad())?;
            let ticket = Ticket {
                key: Key::read(&order.key).ok_or_else(bad)?,
                shares: order.shares,
                stop: order.stop,
            };
            self.validate(&ticket, order.sized, &order.run).map_err(|_| bad())?;
            // Only one directory entry can have the canonical name for this key.
            if ticket.side() != order.side || self.path(&order.key) != path {
                return Err(bad());
            }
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

fn io_fault(error: io::Error) -> Fault {
    Fault::Input(format!("journal I/O failed: {:?}", error.kind()))
}

fn sync_folder(folder: &Path) -> Result<(), Fault> {
    File::open(folder).and_then(|file| file.sync_all()).map_err(io_fault)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{Broker, Kind, pretend::Pretend};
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
        let lost = ticket("2026-03-06", "BBB", Kind::Stop(1), 5, Some(18.0));
        let mut broker = Pretend::default();
        broker.price(&went.key.name, 12.0)?;
        journal.write(&went, 12.0, "run-1")?;
        broker.place(&went)?;
        journal.write(&lost, 19.0, "run-1")?;
        let unknown = Journal::open(&folder, "2026-03-06")?.unknown(&broker.orders()?)?;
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
        for day in ["2026-3-6", "2026-+3-06", "2026-02-30", "2026-03-06/../x", ""] {
            assert_eq!(
                Journal::open(&folder, day).unwrap_err().to_string(),
                "invalid journal day"
            );
        }
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn an_invalid_order_reserves_its_key() -> Result<(), Fault> {
        let folder = temp();
        let day = "2026-03-06";
        let journal = Journal::open(&folder, day)?;
        for (kind, shares, stop) in [
            (Kind::Buy, 0, None),
            (Kind::Sell, 1, Some(10.0)),
            (Kind::Stop(1), 1, None),
            (Kind::Stop(1), 1, Some(0.0)),
            (Kind::Stop(1), 1, Some(f64::NAN)),
            (Kind::Stop(1), 1, Some(f64::INFINITY)),
        ] {
            let order = ticket(day, "AAA", kind, shares, stop);
            assert!(journal.write(&order, 10.0, "run-1").is_err());
        }
        let order = ticket(day, "AAA", Kind::Buy, 1, None);
        let error = journal.write(&order, f64::NAN, "run-1").unwrap_err();
        assert!(!error.to_string().contains("AAA"));
        assert!(journal.read()?.is_empty());
        fs::remove_dir_all(folder)?;
        Ok(())
    }

    #[test]
    fn a_damaged_record_hides_an_unknown_order() -> Result<(), Fault> {
        let folder = temp();
        let day = "2026-03-06";
        let journal = Journal::open(&folder, day)?;
        let order = ticket(day, "AAA", Kind::Buy, 1, None);
        journal.write(&order, 10.0, "run-1")?;
        let path = journal.path(&order.key.text());
        let original: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
        let mut missing = original.clone();
        missing.as_object_mut().unwrap().remove("stop");
        fs::write(&path, serde_json::to_vec(&missing)?)?;
        assert!(journal.read().is_err());
        for (field, value) in [
            ("side", serde_json::json!("sell")),
            ("side", serde_json::json!("rejected")),
            ("shares", serde_json::json!(0)),
            ("sized", serde_json::json!(-1)),
            (
                "key",
                serde_json::json!(ticket(day, "BBB", Kind::Buy, 1, None).key.text()),
            ),
        ] {
            let mut damaged = original.clone();
            damaged[field] = value;
            fs::write(&path, serde_json::to_vec(&damaged)?)?;
            let error = journal.unknown(&[]).unwrap_err();
            assert!(!error.to_string().contains("rejected"));
        }
        let other = Journal::open(&folder, "2026-03-07")?;
        fs::write(other.path(&order.key.text()), serde_json::to_vec(&original)?)?;
        assert!(other.read().is_err());
        fs::remove_dir_all(folder)?;
        Ok(())
    }
}
