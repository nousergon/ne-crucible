//! A trading day that is going on, with everything that a real one has but the broker: the real clock, the halt file, the
//! journal and the prices of now. Nothing is sent.
//!
//! It begins with the account that the engine this replaces had that morning, so what the two do differently on the day is
//! of that day alone. All its files are in one folder for the day. A run that broke off goes on from them.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write as _},
    os::unix::process::CommandExt as _,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    Fault,
    broker::{
        Account, Broker, Key, Known, Ticket,
        clock::{Wall, now},
        journal::{self, Beginning, Journal},
        pretend::Pretend,
        run::{self, World, run},
        summary::{self, Row, total},
    },
    calendar::Date,
    dry_run::{ACCOUNT, Eve, rules},
    model,
    morning::{Before, Morning, Rules},
    opening::{Notes, Position},
    orders::{ByName, is_price, price},
    recorded,
};

/// Written here: the names whose prices the day needs, as a JSON list.
const NAMES: &str = "names.json";
/// Read here: their newest prices, as ne-data's `quotes --names` prints them. Somebody else keeps it new.
const QUOTES: &str = "quotes.json";
const HALT: &str = "halt.json";
/// The pretended broker, after each change.
const BROKER: &str = "broker.json";
const JOURNAL: &str = "journal";
const END: &str = "end.json";
/// Prices that nobody has renewed for so long aren't those of now.
const OLD: Duration = Duration::from_secs(300);
/// So many pauses for the first prices, which is five minutes.
const PAUSES: usize = 150;

/// The files of a day that is going on.
pub struct Files<'a> {
    /// A copy of ne-data's.
    pub store: &'a Path,
    /// What the model says of the session before.
    pub scores: &'a Path,
    /// The folder with the operator's settings, as for a dry run.
    pub settings: &'a Path,
    /// The day's own.
    pub folder: &'a Path,
}

#[derive(Deserialize)]
struct Quotes {
    quotes: BTreeMap<String, Quote>,
}

#[derive(Deserialize)]
struct Quote {
    last: f64,
    day: Date,
    #[serde(default)]
    suspect: bool,
}

/// The pretended broker at the prices of now.
struct Live {
    inner: Pretend,
    folder: PathBuf,
    day: Date,
}

impl Live {
    /// Replaces the file whole, so that a run that dies here leaves the last one.
    fn keep(&self) -> Result<(), Fault> {
        let text = serde_json::to_vec(&self.inner)?;
        // A number that isn't one would be written as nothing.
        if journal::whole::<Pretend>(&text).is_none() {
            return Err(Fault::Input("the pretended account can't be written down".into()));
        }
        replace(&self.folder.join(BROKER), &text)
    }

    /// Goes on with what an earlier run of the day kept.
    fn again(folder: &Path, day: Date) -> Result<Self, Fault> {
        let inner = journal::text(&folder.join(BROKER)).and_then(|text| journal::whole(&text));
        Ok(Self {
            inner: inner.ok_or_else(|| Fault::Input("nobody can read what the pretended broker had".into()))?,
            folder: folder.to_owned(),
            day,
        })
    }

    /// The names that have a price of now. Each goes to the broker, whose stops it may reach.
    fn now(&mut self) -> Result<BTreeSet<String>, Fault> {
        let mut priced = BTreeSet::new();
        for (name, of) in quotes(&self.folder.join(QUOTES)) {
            // Before its first trade of the day a name has the price of another one.
            if of.day == self.day && !of.suspect && is_price(of.last) {
                self.inner.price(&name, of.last)?;
                priced.insert(name);
            }
        }
        if !priced.is_empty() {
            self.keep()?;
        }
        Ok(priced)
    }
}

/// None if the file isn't there, is old or can't be read. It is replaced every minute, so the next one may be fine.
fn quotes(file: &Path) -> BTreeMap<String, Quote> {
    let written = fs::metadata(file).and_then(|of| of.modified());
    let age = written.map(|at| SystemTime::now().duration_since(at).unwrap_or_default());
    if !age.is_ok_and(|age| age < OLD) {
        return BTreeMap::new();
    }
    let read = journal::text(file).and_then(|text| serde_json::from_slice::<Quotes>(&text).ok());
    read.map(|of| of.quotes).unwrap_or_default()
}

/// A reader sees the last file or this one, whole. The draft is new, so no link and no other file is ever written to.
fn replace(file: &Path, text: &[u8]) -> Result<(), Fault> {
    let mut draft = file.as_os_str().to_owned();
    draft.push(format!(".{}.draft", Uuid::new_v4()));
    let done = File::create_new(&draft).and_then(|mut new| {
        new.write_all(text)?;
        new.sync_all()?;
        fs::rename(&draft, file)
    });
    done.map_err(|e| Fault::Input(format!("a file of the day can't be written: {:?}", e.kind())))
}

impl Broker for Live {
    fn account(&mut self) -> Result<Account, Fault> {
        self.inner.account()
    }

    fn held(&mut self) -> Result<ByName<u64>, Fault> {
        self.inner.held()
    }

    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
        let priced = self.now()?;
        self.inner.prices(&names.intersection(&priced).cloned().collect())
    }

    fn orders(&mut self) -> Result<Vec<Known>, Fault> {
        self.inner.orders()
    }

    fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
        self.inner.place(ticket)?;
        self.keep()
    }

    fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
        self.inner.cancel(key)?;
        self.keep()
    }
}

/// How the day ended.
#[derive(Debug, Deserialize, PartialEq, Serialize)]
struct End {
    run: String,
    day: Date,
    cash: f64,
    worth: f64,
    held: ByName<u64>,
    /// Each order, the stops too.
    rows: Vec<Row>,
    unsent: Vec<String>,
    without_stop: Vec<String>,
    /// Written down, and the pretended broker never had them, because a run broke off in between.
    unknown: Vec<String>,
    halted: bool,
}

/// Trades `day` while it goes on, and returns once the market has closed. `floor` is as for a dry run.
pub fn live(files: &Files, day: &str, floor: f64) -> Result<(), Fault> {
    let day = Date::parse(day)?;
    if ended(files.folder, day)? {
        info!(%day, "ended before");
        return Ok(());
    }
    let (rules, limits) = rules(files.settings)?;
    let mut world = Wall::new(day, files.folder.join(HALT), now, thread::sleep)?;
    let id = Uuid::new_v4().to_string();
    let set = limits.of_run(day, &id)?;
    let morning = || {
        let eve = Eve::read(files.store, files.scores, files.settings, day, floor)?;
        Ok((eve, recorded::opening(files.folder, day.session_before()?, day)?))
    };
    world.wait();
    if begin(files.folder, day, morning, &rules, &set, &mut world)? {
        // The morning takes far more memory than the day, and most of it would stay with this process until the
        // close. So the day goes on in its place as a new one, as it does after a run that broke off.
        let new = Command::new(std::env::current_exe()?)
            .args(std::env::args_os().skip(1))
            .exec();
        return Err(Fault::Input(format!("the day can't go on: {:?}", new.kind())));
    }
    go_on(files.folder, day, &set, &mut world)
}

/// Whether an earlier run brought the day to its end.
fn ended(folder: &Path, day: Date) -> Result<bool, Fault> {
    let file = folder.join(END);
    if !file.exists() {
        return Ok(false);
    }
    match journal::text(&file).and_then(|text| serde_json::from_slice::<End>(&text).ok()) {
        Some(end) if end.day == day => Ok(true),
        _ => Err(Fault::Input(
            "the folder has the end of another day, or one that nobody can read".into(),
        )),
    }
}

/// What is known in the morning, and the account with its notes.
type Opens = (Eve, (f64, ByName<Position>, Notes));

/// Writes down the day's orders if nobody has yet, and says whether it did.
fn begin(
    folder: &Path,
    day: Date,
    known: impl FnOnce() -> Result<Opens, Fault>,
    rules: &Rules,
    set: &run::Settings,
    world: &mut dyn World,
) -> Result<bool, Fault> {
    let around = folder.join(JOURNAL);
    match fs::create_dir(&around) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
            return Err(Fault::Input(format!("the day's folder can't be used: {:?}", e.kind())));
        }
        _ => (),
    }
    let journal = Journal::open(&around, &day.to_string())?;
    if journal.beginnings()?.0.is_some() {
        return Ok(false);
    }
    if world.time().is_none() {
        return Err(Fault::Input("the session is over, and the day never began".into()));
    }
    plan(folder, day, known()?, rules, set, world, &journal)?;
    Ok(true)
}

/// Trades the day's orders, from wherever the last run was.
fn go_on(folder: &Path, day: Date, set: &run::Settings, world: &mut dyn World) -> Result<(), Fault> {
    let mut journal = Journal::open(&folder.join(JOURNAL), &day.to_string())?;
    let begun = journal.beginnings()?.0;
    let Beginning {
        run: begun_by, orders, ..
    } = begun.ok_or_else(|| Fault::Input("the day never began".into()))?;
    info!(%day, begun_by, "goes on");
    let mut live = Live::again(folder, day)?;
    let end = run(&mut live, world, &mut journal, set, orders).map_err(|broken| broken.fault)?;
    // That ends with the last order. The stops can still sell until the close.
    while world.time().is_some() {
        live.now()?;
        world.minute();
    }
    let orders = live.orders()?.into_iter().map(|of| Ok((of.ours()?, of)));
    let orders = orders.collect::<Result<Vec<_>, Fault>>()?;
    let account = live.account()?;
    let end = End {
        run: set.run.clone(),
        day,
        cash: account.cash,
        worth: account.worth,
        held: live.held()?,
        rows: summary::rows(&day.to_string(), &orders, &journal.sized()?),
        unsent: end.unsent,
        without_stop: end
            .without_stop
            .into_iter()
            .filter(|name| live.inner.held.contains_key(name))
            .collect(),
        unknown: end.unknown,
        halted: end.halted,
    };
    model::save(&folder.join(END), &serde_json::to_vec(&end)?)?;
    let total = total(&end.rows);
    info!(
        %day,
        run = end.run,
        orders = total.orders,
        bought = total.bought,
        sold = total.sold,
        cost = total.cost,
        worth = end.worth,
        holdings = end.held.len(),
        unsent = end.unsent.join(" "),
        without_stop = end.without_stop.join(" "),
        unknown = end.unknown.join(" "),
        halted = end.halted,
        "the day ended"
    );
    Ok(())
}

/// The day's orders, written down before the first of them goes, and the broker at which they will.
fn plan(
    folder: &Path,
    day: Date,
    (eve, (cash, positions, notes)): Opens,
    rules: &Rules,
    set: &run::Settings,
    world: &mut dyn World,
    journal: &Journal,
) -> Result<(), Fault> {
    let shares = positions.iter().map(|(name, of)| (name.clone(), of.shares)).collect();
    let mut inner = Pretend::new(ACCOUNT, cash, shares);
    for (name, of) in &positions {
        inner.price(name, of.price)?;
        inner.paid.insert(name.clone(), of.cost);
    }
    let mut live = Live {
        inner,
        folder: folder.to_owned(),
        day,
    };
    let account = live.account()?;
    let morning = Morning::new(
        &Before {
            day,
            account: &account,
            positions: &positions,
            notes: Some(&notes),
            session: &eve.session,
            bars: &eve.bars,
            splits_known: eve.splits_known,
            volumes: &eve.volumes,
        },
        rules,
    )?;
    let needed = morning.unpriced();
    let names: BTreeSet<&String> = needed.iter().chain(positions.keys()).collect();
    replace(&folder.join(NAMES), &serde_json::to_vec(&names)?)?;
    let mut prices = live.prices(&needed)?;
    for _ in 0..PAUSES {
        if needed.iter().all(|name| price(&prices, name).is_some()) {
            break;
        }
        world.pause();
        prices = live.prices(&needed)?;
    }
    let unpriced: Vec<&String> = needed.iter().filter(|name| price(&prices, name).is_none()).collect();
    // As in a dry run nothing is bought or sold for the book then, because the others would get that name's share.
    let orders = if unpriced.is_empty() {
        morning.orders(&prices)?
    } else {
        Vec::new()
    };
    let unpriced = unpriced.into_iter().cloned().collect::<Vec<_>>().join(" ");
    // As in a dry run. Others don't matter here.
    let unknown = morning.unknown.iter().filter(|name| positions.contains_key(*name));
    let unknown = unknown.cloned().collect::<Vec<_>>().join(" ");
    let fine = unpriced.is_empty() && unknown.is_empty() && !morning.fallback && eve.splits_known;
    macro_rules! say {
        ($how:ident) => {
            $how!(%day, run = set.run, planned = orders.len(), worth_before = account.worth, fallback = morning.fallback,
                splits_known = eve.splits_known, unknown, unpriced, "the day's orders")
        };
    }
    if fine {
        say!(info)
    } else {
        say!(warn)
    }
    live.keep()?;
    journal.begin(&Beginning {
        notes: morning.notes,
        orders,
        run: set.run.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        calendar::OPEN,
        dry_run::tests::{rules, unsplit},
        morning::tests::bars,
        timing::Time,
    };

    const DAY: &str = "2026-03-04";

    /// A day that passes at once. With each minute come new prices, and at `breaks` it breaks off.
    struct Fast<'a> {
        folder: &'a Path,
        now: Time,
        breaks: Option<Time>,
        prices: fn(Time) -> [(&'static str, f64); 2],
    }

    impl World for Fast<'_> {
        fn time(&mut self) -> Option<Time> {
            Some(self.now).filter(|now| *now < 16 * 3600)
        }
        fn minute(&mut self) {
            self.now += 60;
            write(self.folder, DAY, &(self.prices)(self.now));
        }
        fn pause(&mut self) {
            write(self.folder, DAY, &(self.prices)(self.now));
        }
        fn halted(&mut self) -> Result<bool, Fault> {
            match self.breaks {
                Some(at) if self.now >= at => Err(Fault::Input("it breaks off".into())),
                _ => Ok(false),
            }
        }
    }

    fn write(folder: &Path, day: &str, prices: &[(&str, f64)]) {
        let quotes: BTreeMap<_, _> = prices
            .iter()
            .map(|(name, last)| (name, serde_json::json!({"last": last, "day": day})))
            .collect();
        let text = serde_json::json!({ "quotes": quotes }).to_string();
        fs::write(folder.join(QUOTES), text).unwrap();
    }

    fn folder() -> PathBuf {
        let folder = std::env::temp_dir().join(format!("ne-crucible-{}", Uuid::new_v4()));
        fs::create_dir(&folder).unwrap();
        folder
    }

    /// An account with cash alone.
    fn opens() -> Result<Opens, Fault> {
        let notes = Notes {
            day: Date::parse("2026-03-03")?,
            peak: 1000.0,
            lockouts: BTreeMap::new(),
            since: BTreeMap::new(),
        };
        Ok((unsplit(bars()), (1000.0, ByName::new(), notes)))
    }

    fn traded(world: &mut Fast, known: impl FnOnce() -> Result<Opens, Fault>) -> Result<End, Fault> {
        let (rules, limits) = rules()?;
        let day = Date::parse(DAY)?;
        let folder = world.folder;
        let set = limits.of_run(day, "run")?;
        begin(folder, day, known, &rules, &set, world)?;
        go_on(folder, day, &set, world)?;
        Ok(serde_json::from_slice(&fs::read(folder.join(END))?)?)
    }

    #[test]
    fn a_day_that_broke_off_buys_twice_or_forgets_what_it_bought() {
        let folder = folder();
        // AAA falls from its high at ten, and is under its stop in the last hour. BBB waits for the afternoon.
        let prices = |now| match now {
            ..36000 => [("AAA", 11.0), ("BBB", 10.5)],
            36000..54600 => [("AAA", 10.6), ("BBB", 10.5)],
            _ => [("AAA", 9.0), ("BBB", 10.5)],
        };
        let mut world = Fast {
            folder: &folder,
            now: OPEN,
            breaks: Some(40000),
            prices,
        };
        assert!(traded(&mut world, opens).is_err());
        world.breaks = None;
        let end = traded(&mut world, || Err(Fault::Input("it is planned again".into()))).unwrap();
        let went: Vec<_> = end.rows.iter().filter(|row| row.filled > 0).collect();
        let went: Vec<_> = went
            .iter()
            .map(|row| (&*row.name, row.stop.is_some(), row.average))
            .collect();
        assert_eq!(went, [("AAA", false, 10.6), ("AAA", true, 9.0), ("BBB", false, 10.5)]);
        assert_eq!(end.held.keys().collect::<Vec<_>>(), ["BBB"]);
        let spent: f64 = end
            .rows
            .iter()
            .map(|row| if row.stop.is_some() { -row.money() } else { row.money() })
            .sum();
        assert!((end.cash + spent - 1000.0).abs() < 1e-9);
        assert!(end.unsent.is_empty() && end.unknown.is_empty() && end.without_stop.is_empty());
        // It isn't the end of another day.
        let day = Date::parse(DAY).unwrap();
        assert!(ended(&folder, day).unwrap() && ended(&folder, day.next()).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_wanted_name_without_a_price_leaves_its_share_to_the_others() {
        let folder = folder();
        let mut world = Fast {
            folder: &folder,
            now: OPEN,
            breaks: None,
            prices: |_| [("AAA", 10.0), ("CCC", 10.0)],
        };
        let end = traded(&mut world, opens).unwrap();
        assert!(end.rows.is_empty() && end.cash == 1000.0);
        let names: Vec<String> = serde_json::from_slice(&fs::read(folder.join(NAMES)).unwrap()).unwrap();
        assert!(names.contains(&"BBB".to_owned()));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_price_of_yesterday_or_one_that_nobody_renews_reaches_a_stop() {
        let folder = folder();
        let mut live = Live {
            inner: Pretend::new(ACCOUNT, 1.0, [("AAA".to_owned(), 1)].into()),
            folder: folder.clone(),
            day: Date::parse(DAY).unwrap(),
        };
        let mut priced = || live.now().unwrap().len();
        assert_eq!(priced(), 0);
        write(&folder, "2026-03-03", &[("AAA", 5.0)]);
        assert_eq!(priced(), 0);
        write(&folder, DAY, &[("AAA", 5.0), ("BBB", -1.0)]);
        assert_eq!(priced(), 1);
        let file = File::options().write(true).open(folder.join(QUOTES)).unwrap();
        file.set_modified(SystemTime::now() - OLD - Duration::from_secs(1))
            .unwrap();
        assert_eq!(priced(), 0);
        fs::remove_dir_all(folder).unwrap();
    }
}
