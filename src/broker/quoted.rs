//! A pretended broker for a day that is going on: it fills at the prices of now, and is written down after each change, so a
//! run that broke off can go on.

use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs::{self, File},
    io::Write as _,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Account, Broker, Key, Known, Ticket, journal, pretend::Pretend, run::World};
use crate::{Fault, calendar::Date, orders::ByName, quotes, timing::Time};

/// Read here: the newest prices, as ne-data's `quotes --names` prints them. Somebody else keeps it new.
const QUOTES: &str = "quotes.json";
/// The pretended broker, after each change.
const BROKER: &str = "broker.json";

/// What is written down.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub struct Kept {
    pub broker: Pretend,
    /// The minute of each name's newest price.
    seen: ByName<Time>,
}

/// The pretended broker at the prices of now. Each answer is of one moment: it reads the prices, then the clock, once, and all
/// that it changes is of then. It never goes by what was before. After the close it refuses each order and fills none. One can
/// still be called back, as at a real broker.
pub struct Quoted<'a> {
    pub kept: Kept,
    folder: PathBuf,
    day: Date,
    world: &'a Shared<'a>,
    /// Nobody knows whether the last change is in the file. Then only the file can tell, so this one answers nothing more,
    /// and the run that comes after it begins with what is there.
    lost: bool,
}

impl<'a> Quoted<'a> {
    /// A new one, which is written down at once, and never in the place of another. `folder` is that of the day, where the
    /// prices come too.
    pub fn new(broker: Pretend, folder: &Path, day: Date, world: &'a Shared<'a>) -> Result<Self, Fault> {
        if folder.join(BROKER).exists() {
            return Err(Fault::Input("the folder has a pretended broker already".into()));
        }
        let seen = ByName::new();
        let mut new = Self::with(Kept { broker, seen }, folder, day, world);
        new.keep(new.kept.clone())?;
        Ok(new)
    }

    /// Goes on with what an earlier run of the day kept.
    pub fn again(folder: &Path, day: Date, world: &'a Shared<'a>) -> Result<Self, Fault> {
        let kept = journal::text(&folder.join(BROKER)).and_then(|text| journal::whole(&text));
        let kept = kept.ok_or_else(|| Fault::Input("nobody can read what the pretended broker had".into()))?;
        Ok(Self::with(kept, folder, day, world))
    }

    fn with(kept: Kept, folder: &Path, day: Date, world: &'a Shared<'a>) -> Self {
        let folder = folder.to_owned();
        Self {
            kept,
            folder,
            day,
            world,
            lost: false,
        }
    }

    /// Takes the prices of now to the broker, whose stops they may reach, and then does `how` with the names that have one, or
    /// with nothing after the close. Both are written down together, or neither happened.
    fn answer(
        &mut self,
        how: impl FnOnce(&mut Pretend, Option<&BTreeSet<String>>) -> Result<(), Fault>,
    ) -> Result<Option<BTreeSet<String>>, Fault> {
        if self.lost {
            return Err(Fault::Input("nobody knows what the pretended broker has".into()));
        }
        let (age, prices) = quotes::now(&self.folder.join(QUOTES), self.day);
        let now = self.world.borrow_mut().time();
        let mut next = self.kept.clone();
        let mut priced = None;
        if let Some(now) = now {
            let written = now.saturating_sub(age.as_secs() as Time);
            for (name, at) in &prices {
                next.broker.awake(name, *at)?;
                next.seen.insert(name.clone(), written - written % 60);
            }
            priced = Some(prices.into_keys().collect());
        }
        how(&mut next.broker, priced.as_ref())?;
        if next != self.kept {
            self.keep(next)?;
        }
        Ok(priced)
    }

    fn keep(&mut self, next: Kept) -> Result<(), Fault> {
        let text = serde_json::to_vec(&next)?;
        // A number that isn't one would be written as nothing.
        if journal::whole::<Kept>(&text).is_none() {
            return Err(Fault::Input("the pretended account can't be written down".into()));
        }
        self.lost = true;
        replace(&self.folder.join(BROKER), &text)?;
        self.lost = false;
        self.kept = next;
        Ok(())
    }

    /// Takes the prices of now to the broker. Says which names have one, or nothing after the close.
    pub fn now(&mut self) -> Result<Option<BTreeSet<String>>, Fault> {
        self.answer(|_, _| Ok(()))
    }

    /// What is held and has no price of then or later.
    pub fn unpriced(&self, since: Time) -> Vec<String> {
        let held = self.kept.broker.held.keys();
        held.filter(|name| self.kept.seen.get(*name).is_none_or(|at| *at < since))
            .cloned()
            .collect()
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

/// The day's clock and its stop switch, for the day's loop and the broker alike.
pub type Shared<'a> = RefCell<&'a mut dyn World>;

impl World for &Shared<'_> {
    fn time(&mut self) -> Option<Time> {
        self.borrow_mut().time()
    }
    fn minute(&mut self) {
        self.borrow_mut().minute();
    }
    fn pause(&mut self) {
        self.borrow_mut().pause();
    }
    fn halted(&mut self) -> Result<bool, Fault> {
        self.borrow_mut().halted()
    }
}

impl Broker for Quoted<'_> {
    fn account(&mut self) -> Result<Account, Fault> {
        self.now()?;
        self.kept.broker.account()
    }

    fn held(&mut self) -> Result<ByName<u64>, Fault> {
        self.now()?;
        self.kept.broker.held()
    }

    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
        let priced = self.now()?.unwrap_or_default();
        self.kept.broker.prices(&names.intersection(&priced).cloned().collect())
    }

    fn orders(&mut self) -> Result<Vec<Known>, Fault> {
        self.now()?;
        self.kept.broker.orders()
    }

    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
        let name = ticket.key.name.clone();
        let placed = self.answer(|broker, priced| {
            // As at a real broker it is refused after the close, and without a price it is taken and waits for one.
            match priced {
                None => broker.refused.insert(name),
                Some(priced) => !priced.contains(&name) && broker.asleep.insert(name),
            };
            broker.place(ticket)
        });
        placed.map(|_| ())
    }

    fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
        // A stop that the price has reached, or an order that waited for one, is filled and can't be called back.
        self.answer(|broker, _| broker.cancel(key)).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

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

    /// The market closes after so many more looks at the clock.
    struct Open<'a>(&'a Cell<u32>);

    impl World for Open<'_> {
        fn time(&mut self) -> Option<Time> {
            let left = self.0.get();
            self.0.set(left.saturating_sub(1));
            (left > 0).then_some(36059)
        }
        fn minute(&mut self) {}
        fn pause(&mut self) {}
        fn halted(&mut self) -> Result<bool, Fault> {
            Ok(false)
        }
    }

    #[test]
    fn an_order_goes_at_an_old_price_or_after_the_close_or_is_forgotten() {
        let folder = std::env::temp_dir().join(format!("ne-crucible-quoted-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        let (day, open) = (Date::parse(DAY).unwrap(), Cell::new(u32::MAX));
        let mut clock = Open(&open);
        let world = Shared::new(&mut clock);
        let mut inner = Pretend::new("PAPER", 100.0, [("OLD".to_owned(), 5)].into());
        inner.price("OLD", 10.0).unwrap();
        let mut broker = Quoted::new(inner, &folder, day, &world).unwrap();
        let both = ["OLD".to_owned(), "NEW".to_owned()].into();
        assert!(
            broker.prices(&both).unwrap().is_empty(),
            "it has the price of the morning"
        );
        // Nobody knows its price now, so the stop isn't compared with the old one, and both wait.
        broker.place(&ticket("OLD", Kind::Stop(1), 2, Some(11.0))).unwrap();
        broker.place(&ticket("OLD", Kind::Sell, 3, None)).unwrap();
        assert_eq!(broker.kept.broker.held["OLD"], 5);
        write(&folder, "OLD", 12.0);
        broker.now().unwrap();
        write(&folder, "NEW", 4.0);
        assert_eq!(broker.prices(&both).unwrap(), [("NEW".to_owned(), 4.0)].into());
        // Its price is gone between the look and the order.
        write(&folder, "OLD", 12.0);
        broker.place(&ticket("NEW", Kind::Buy, 10, None)).unwrap();
        assert!(!broker.kept.broker.held.contains_key("NEW"));
        // The purchase and the stop are of one moment, and the market closes right after it.
        write(&folder, "NEW", 4.0);
        open.set(1);
        broker.place(&ticket("NEW", Kind::Stop(1), 10, Some(3.0))).unwrap();

        assert!(Quoted::new(Pretend::default(), &folder, day, &world).is_err());
        let mut again = Quoted::again(&folder, day, &world).unwrap();
        assert!(again.kept.broker == broker.kept.broker && again.kept.broker.cash == 100.0 + 36.0 - 40.0);
        assert_eq!(
            (again.unpriced(36000), again.unpriced(36060)),
            (vec![], vec!["NEW".to_owned(), "OLD".to_owned()])
        );
        write(&folder, "NEW", 2.0);
        assert!(again.prices(&both).unwrap().is_empty());
        again.place(&ticket("NEW", Kind::Sell, 1, None)).unwrap();
        assert_eq!(
            (again.kept.broker.cash, again.kept.broker.held["NEW"]),
            (broker.kept.broker.cash, 10)
        );
        assert!(!again.orders().unwrap().last().unwrap().open, "it is there tomorrow");
        again.cancel(&ticket("NEW", Kind::Stop(1), 10, None).key).unwrap();

        // Nobody knows whether the last change was written down, and it goes on all the same.
        open.set(u32::MAX);
        fs::remove_dir_all(folder).unwrap();
        assert!(broker.cancel(&ticket("NEW", Kind::Stop(1), 10, None).key).is_err());
        assert!(broker.place(&ticket("NEW", Kind::Sell, 1, None)).is_err());
        assert!(broker.held().is_err() && broker.orders().is_err() && broker.account().is_err());
        assert!(broker.prices(&both).is_err());
    }
}
