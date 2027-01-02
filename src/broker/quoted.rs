//! A pretended broker for a day that is going on: it fills at the prices of now, and is written down after each change, so a
//! run that broke off can go on.

use std::{
    cell::Cell,
    collections::BTreeSet,
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
};

use uuid::Uuid;

use super::{Account, Broker, Key, Known, Ticket, journal, pretend::Pretend, run::World};
use crate::{Fault, calendar::Date, orders::ByName, quotes, timing::Time};

/// Read here: the newest prices, as ne-data's `quotes --names` prints them. Somebody else keeps it new.
const QUOTES: &str = "quotes.json";
/// The pretended broker, after each change.
const BROKER: &str = "broker.json";

/// The pretended broker at the prices of now. After the close it takes no order and fills none. One can still be called back,
/// as at a real broker.
pub struct Quoted<'a> {
    pub inner: Pretend,
    folder: PathBuf,
    day: Date,
    /// The names that had a price of now when somebody last asked.
    pub fresh: BTreeSet<String>,
    open: &'a Cell<bool>,
    /// Nobody knows whether the last change is in the file. Then only the file can tell, so this one answers nothing more,
    /// and the run that comes after it begins with what is there.
    lost: bool,
}

impl<'a> Quoted<'a> {
    /// A new one, which is written down at once. `folder` is that of the day, where the prices come too.
    pub fn new(inner: Pretend, folder: &Path, day: Date, open: &'a Cell<bool>) -> Result<Self, Fault> {
        let mut new = Self {
            inner,
            folder: folder.to_owned(),
            day,
            fresh: BTreeSet::new(),
            open,
            lost: false,
        };
        new.change(|_| Ok(()))?;
        Ok(new)
    }

    /// Goes on with what an earlier run of the day kept.
    pub fn again(folder: &Path, day: Date, open: &'a Cell<bool>) -> Result<Self, Fault> {
        let inner = journal::text(&folder.join(BROKER)).and_then(|text| journal::whole(&text));
        Ok(Self {
            inner: inner.ok_or_else(|| Fault::Input("nobody can read what the pretended broker had".into()))?,
            folder: folder.to_owned(),
            day,
            fresh: BTreeSet::new(),
            open,
            lost: false,
        })
    }

    /// Here and in the file. What the pretended broker refuses changes neither.
    fn change(&mut self, how: impl FnOnce(&mut Pretend) -> Result<(), Fault>) -> Result<(), Fault> {
        self.known()?;
        let mut next = self.inner.clone();
        how(&mut next)?;
        let text = serde_json::to_vec(&next)?;
        // A number that isn't one would be written as nothing.
        if journal::whole::<Pretend>(&text).is_none() {
            return Err(Fault::Input("the pretended account can't be written down".into()));
        }
        self.lost = true;
        replace(&self.folder.join(BROKER), &text)?;
        self.lost = false;
        self.inner = next;
        Ok(())
    }

    fn known(&self) -> Result<(), Fault> {
        match self.lost {
            true => Err(Fault::Input("nobody knows what the pretended broker has".into())),
            false => Ok(()),
        }
    }

    /// Takes the prices of now to the broker, whose stops they may reach. After the close there are none.
    pub fn now(&mut self) -> Result<(), Fault> {
        if !self.open.get() {
            return Ok(());
        }
        let prices = quotes::now(&self.folder.join(QUOTES), self.day);
        // Only once the broker has them are they those at which it fills.
        self.fresh.clear();
        if !prices.is_empty() {
            self.change(|inner| prices.iter().try_for_each(|(name, at)| inner.awake(name, *at)))?;
        }
        self.fresh = prices.into_keys().collect();
        Ok(())
    }
}

/// A reader sees the last file or this one, whole. The draft is new, so no link and no other file is ever written to.
pub fn replace(file: &Path, text: &[u8]) -> Result<(), Fault> {
    let mut draft = file.as_os_str().to_owned();
    draft.push(format!(".{}.draft", Uuid::new_v4()));
    let done = File::create_new(&draft).and_then(|mut new| {
        new.write_all(text)?;
        new.sync_all()?;
        fs::rename(&draft, file)?;
        file.parent().map_or(Ok(()), |folder| File::open(folder)?.sync_all())
    });
    done.map_err(|e| Fault::Input(format!("a file of the day can't be written: {:?}", e.kind())))
}

/// Tells the broker whether the market is open.
pub struct Hours<'a> {
    pub world: &'a mut dyn World,
    pub open: &'a Cell<bool>,
}

impl World for Hours<'_> {
    fn time(&mut self) -> Option<Time> {
        let time = self.world.time();
        self.open.set(time.is_some());
        time
    }
    fn minute(&mut self) {
        self.world.minute();
    }
    fn pause(&mut self) {
        self.world.pause();
    }
    fn halted(&mut self) -> Result<bool, Fault> {
        self.world.halted()
    }
}

impl Broker for Quoted<'_> {
    fn account(&mut self) -> Result<Account, Fault> {
        self.known()?;
        self.inner.account()
    }

    fn held(&mut self) -> Result<ByName<u64>, Fault> {
        self.known()?;
        self.inner.held()
    }

    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
        self.known()?;
        self.now()?;
        if !self.open.get() {
            return Ok(ByName::new());
        }
        self.inner.prices(&names.intersection(&self.fresh).cloned().collect())
    }

    fn orders(&mut self) -> Result<Vec<Known>, Fault> {
        self.known()?;
        self.inner.orders()
    }

    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
        if !self.open.get() {
            return Err(Fault::Rule("the market is closed".into()));
        }
        let waits = !self.fresh.contains(&ticket.key.name);
        if waits && ticket.stop.is_some() {
            return Err(Fault::Rule("a stop needs a price of now".into()));
        }
        self.change(|inner| {
            // As at a real broker it waits for a price.
            if waits {
                inner.slow.insert(ticket.key.name.clone());
            }
            inner.place(ticket)
        })
    }

    fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
        self.change(|inner| inner.cancel(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::Kind;

    const DAY: &str = "2026-03-04";

    fn ticket(name: &str, kind: Kind, shares: u64, stop: Option<f64>) -> Ticket {
        let (day, name) = (DAY.into(), name.into());
        Ticket {
            key: Key { day, name, kind },
            shares,
            stop,
            sized: 10.0,
        }
    }

    fn write(folder: &Path, name: &str, last: f64) {
        let text = serde_json::json!({"quotes": {name: {"last": last, "day": DAY}}}).to_string();
        fs::write(folder.join(QUOTES), text).unwrap();
    }

    #[test]
    fn an_order_goes_at_an_old_price_or_after_the_close_or_is_forgotten() {
        let folder = std::env::temp_dir().join(format!("ne-crucible-quoted-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let (day, open) = (Date::parse(DAY).unwrap(), Cell::new(true));
        let mut inner = Pretend::new("PAPER", 100.0, [("OLD".to_owned(), 5)].into());
        inner.price("OLD", 10.0).unwrap();
        let mut broker = Quoted::new(inner, &folder, day, &open).unwrap();
        let both = ["OLD".to_owned(), "NEW".to_owned()].into();
        assert!(
            broker.prices(&both).unwrap().is_empty(),
            "it has the price of the morning"
        );
        // Nobody knows its price now, so a stop isn't compared with it and the sale waits.
        assert!(broker.place(&ticket("OLD", Kind::Stop(1), 5, Some(11.0))).is_err());
        broker.place(&ticket("OLD", Kind::Sell, 3, None)).unwrap();
        assert_eq!(broker.inner.held["OLD"], 5);
        write(&folder, "OLD", 12.0);
        broker.now().unwrap();
        write(&folder, "NEW", 4.0);
        assert_eq!(broker.prices(&both).unwrap(), [("NEW".to_owned(), 4.0)].into());
        broker.place(&ticket("NEW", Kind::Buy, 10, None)).unwrap();
        broker.place(&ticket("NEW", Kind::Stop(1), 10, Some(3.0))).unwrap();

        let mut again = Quoted::again(&folder, day, &open).unwrap();
        assert!(again.inner == broker.inner && again.inner.cash == 100.0 + 36.0 - 40.0);
        open.set(false);
        write(&folder, "NEW", 2.0);
        assert!(again.prices(&both).unwrap().is_empty());
        assert!(again.place(&ticket("OLD", Kind::Sell, 1, None)).is_err());
        assert_eq!(again.inner, broker.inner);

        // It called an order back after the close.
        again.cancel(&ticket("NEW", Kind::Stop(1), 10, None).key).unwrap();
        assert_ne!(again.inner, broker.inner);

        // Nobody knows whether the last change was written down, and it goes on all the same.
        open.set(true);
        fs::remove_dir_all(folder).unwrap();
        assert!(broker.place(&ticket("NEW", Kind::Sell, 1, None)).is_err());
        assert!(broker.held().is_err() && broker.orders().is_err() && broker.account().is_err());
        assert!(broker.prices(&both).is_err());
    }
}
