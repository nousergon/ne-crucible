//! A trading day that is going on, with everything that a real one has but the broker: the real clock, the halt file, the
//! journal and the prices of now. Nothing is sent.
//!
//! It begins with the account that the engine this replaces had that morning, so what the two do differently on the day is
//! of that day alone. All its files are in one folder for the day.

use std::{collections::BTreeSet, fs, io, path::Path, process::Command, thread};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::{
    Fault,
    broker::{
        Broker,
        clock::{Wall, now},
        journal::{Beginning, Journal},
        pretend::Pretend,
        quoted::{self, Quoted, Shared, replace},
        run::{self, World, run},
        summary::{self, Row, total},
    },
    calendar::Date,
    dry_run::{ACCOUNT, Eve, rules},
    model,
    morning::{Before, Morning, Rules},
    opening::{Notes, Position},
    orders::ByName,
    recorded,
    timing::Time,
};

/// Written here: the names whose prices the day needs, as a JSON list.
const NAMES: &str = "names.json";
const HALT: &str = "halt.json";
const JOURNAL: &str = "journal";
const END: &str = "end.json";
/// How long after the day began the first prices may come. What the morning calculates is a part of that.
const FIRST: Time = 300;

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
    /// Written down, and the pretended broker never had them.
    unknown: Vec<String>,
    /// Held, and without a price at the close, so their part of `worth` is of an earlier one.
    unpriced: Vec<String>,
    halted: bool,
}

/// Trades `day` while it goes on, and returns once the market has closed. The morning takes far more memory than the
/// day, so it is a program of its own: this one with the same words, but `morning` as the command, and after it until when
/// the first prices may come.
pub fn live(files: &Files, day: &str, morning: &str) -> Result<(), Fault> {
    let day = Date::parse(day)?;
    let mut world = Wall::new(day, files.folder.join(HALT), now, thread::sleep)?;
    world.wait();
    let begun = world.time().ok_or_else(|| Fault::Input("the session is over".into()))?;
    let done = Command::new(std::env::current_exe()?)
        .args([morning, &(begun + FIRST).to_string()])
        .args(std::env::args_os().skip(2))
        .status()?;
    if !done.success() {
        return Err(Fault::Input("the morning failed, and its own lines say why".into()));
    }
    go_on(files.folder, day, &mut world)
}

/// What a day has seen of its prices, its halt and its time is gone with the run, so a day that broke off is over, and nobody
/// trades it again. Only a real broker would need more.
fn claim(folder: &Path) -> Result<(), Fault> {
    if [END, NAMES, quoted::BROKER]
        .iter()
        .any(|ours| folder.join(ours).exists())
    {
        return Err(Fault::Input(
            "the folder has files of a day that was begun before".into(),
        ));
    }
    fs::create_dir(folder.join(JOURNAL)).map_err(|e| {
        Fault::Input(match e.kind() {
            io::ErrorKind::AlreadyExists => "the folder has a day that was begun before".into(),
            kind => format!("the day's folder can't be used: {kind:?}"),
        })
    })
}

/// Writes down the day's orders and by which settings they go, once for a folder. Only `live` starts it, when the market has
/// opened. `late` is for `plan`, and `floor` is as for a dry run.
pub fn morning(files: &Files, late: &str, day: &str, floor: f64) -> Result<(), Fault> {
    let day = Date::parse(day)?;
    let mut world = Wall::new(day, files.folder.join(HALT), now, thread::sleep)?;
    let late = late
        .parse()
        .map_err(|_| Fault::Input("the time for the first prices isn't one".into()))?;
    claim(files.folder)?;
    let (rules, limits) = rules(files.settings)?;
    let eve = Eve::read(files.store, files.scores, files.settings, day, floor)?;
    let opens = recorded::opening(files.folder, day.session_before()?, day)?;
    let set = limits.of_run(day, &Uuid::new_v4().to_string())?;
    plan(files.folder, day, (eve, opens), &rules, &set, late, &mut world)
}

/// What is known in the morning, and the account with its notes.
type Opens = (Eve, (f64, ByName<Position>, Notes));

/// Trades the day's orders.
fn go_on(folder: &Path, day: Date, world: &mut dyn World) -> Result<(), Fault> {
    let mut journal = Journal::open(&folder.join(JOURNAL), &day.to_string())?;
    let begun = journal.beginnings()?.0;
    let Beginning {
        orders, settings: set, ..
    } = begun.ok_or_else(|| Fault::Input("the morning wrote no orders".into()))?;
    let world = Shared::new(world);
    let mut clock = &world;
    let mut live = Quoted::again(folder, day, &world)?;
    let mut end = run(&mut live, &mut clock, &mut journal, &set, orders).map_err(|broken| broken.fault)?;
    // That ends when nothing is left to send. The stops can still sell until the close.
    while live.now()?.is_some() {
        end.halted |= clock.halted()?;
        clock.minute();
    }
    let unpriced = live.unpriced();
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
            .filter(|name| live.broker.held.contains_key(name))
            .collect(),
        unknown: end.unknown,
        unpriced,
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
        unpriced = end.unpriced.join(" "),
        halted = end.halted,
        "the day ended"
    );
    Ok(())
}

/// The day's orders, written down before the first of them goes, and the broker at which they will. Prices that aren't there
/// before `late` don't count.
fn plan(
    folder: &Path,
    day: Date,
    (eve, (cash, positions, notes)): Opens,
    rules: &Rules,
    set: &run::Settings,
    late: Time,
    world: &mut dyn World,
) -> Result<(), Fault> {
    let shares = positions.iter().map(|(name, of)| (name.clone(), of.shares)).collect();
    let mut inner = Pretend::new(ACCOUNT, cash, shares);
    for (name, of) in &positions {
        inner.price(name, of.price)?;
        inner.paid.insert(name.clone(), of.cost);
    }
    // At the prices of the positions, whatever is known by now.
    let account = inner.account()?;
    let world = Shared::new(world);
    let mut live = Quoted::new(inner, folder, day, &world)?;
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
    let mut needed = morning.unpriced();
    needed.extend(positions.keys().cloned());
    replace(&folder.join(NAMES), &serde_json::to_vec(&needed)?)?;
    let mut prices = ByName::new();
    while prices.len() < needed.len() {
        let next = live.prices(&needed)?;
        // The clock is read after them, so none that came too late counts.
        let now = (&world).time();
        if now.is_none_or(|now| now >= late) {
            break;
        }
        prices = next;
        (&world).pause();
    }
    let without: BTreeSet<_> = needed.into_iter().filter(|name| !prices.contains_key(name)).collect();
    let orders = morning.orders(&prices, &without)?;
    let floors = morning.floors();
    let unpriced = without.into_iter().collect::<Vec<_>>().join(" ");
    // As in a dry run. Others don't matter here.
    let unknown = morning.unknown.iter().filter(|name| positions.contains_key(*name));
    let unknown = unknown.cloned().collect::<Vec<_>>().join(" ");
    let fine = !orders.is_empty() && unpriced.is_empty() && unknown.is_empty() && !morning.fallback && eve.splits_known;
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
    Journal::open(&folder.join(JOURNAL), &day.to_string())?.begin(&Beginning {
        settings: run::Settings { floors, ..set.clone() },
        notes: morning.notes,
        orders,
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, path::PathBuf};

    use super::*;
    use crate::{
        calendar::OPEN,
        dry_run::tests::{rules, unsplit},
        morning::tests::bars,
    };

    const DAY: &str = "2026-03-04";

    /// A day that passes at once. With each minute come new prices, and from `halts` on somebody has stopped it.
    struct Fast<'a> {
        folder: &'a Path,
        now: Time,
        halts: Time,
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
            self.now += 2;
            write(self.folder, DAY, &(self.prices)(self.now));
        }
        fn halted(&mut self) -> Result<bool, Fault> {
            Ok(self.now >= self.halts)
        }
    }

    fn write(folder: &Path, day: &str, prices: &[(&str, f64)]) {
        let quotes: BTreeMap<_, _> = prices
            .iter()
            .map(|(name, last)| (name, serde_json::json!({"last": last, "day": day})))
            .collect();
        let text = serde_json::json!({ "quotes": quotes }).to_string();
        fs::write(folder.join("quotes.json"), text).unwrap();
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

    /// `took` is how long the morning calculated.
    fn traded(
        folder: &Path,
        took: Time,
        halts: Time,
        prices: fn(Time) -> [(&'static str, f64); 2],
        opens: Opens,
    ) -> End {
        let mut world = Fast {
            folder,
            now: OPEN + took,
            halts,
            prices,
        };
        let (mut rules, limits) = rules().unwrap();
        rules.book.max_position_pct = Some(0.45);
        let day = Date::parse(DAY).unwrap();
        let set = limits.of_run(day, "run").unwrap();
        claim(folder).unwrap();
        plan(folder, day, opens, &rules, &set, OPEN + FIRST, &mut world).unwrap();
        go_on(folder, day, &mut world).unwrap();
        serde_json::from_slice(&fs::read(folder.join(END)).unwrap()).unwrap()
    }

    #[test]
    fn a_day_forgets_what_it_bought_or_is_traded_twice() {
        let folder = folder();
        // AAA falls from its high at ten, and is under its stop in the last hour. BBB waits for the afternoon.
        let prices = |now| match now {
            ..36000 => [("AAA", 11.0), ("BBB", 10.5)],
            36000..54600 => [("AAA", 10.6), ("BBB", 10.5)],
            _ => [("AAA", 9.0), ("BBB", 10.5)],
        };
        let end = traded(&folder, 240, Time::MAX, prices, opens().unwrap());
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
        assert!(end.unpriced.is_empty() && !end.halted && claim(&folder).is_err());
        // Also with a copy of the folder that lacks the journal.
        fs::remove_dir_all(folder.join(JOURNAL)).unwrap();
        assert!(claim(&folder).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_price_that_is_gone_before_the_close_or_a_late_halt_stays_unsaid() {
        let folder = folder();
        // From eight minutes before the close on AAA has no price, and a minute later somebody stops the day.
        let prices = |now| match now {
            ..36000 => [("AAA", 11.0), ("BBB", 10.5)],
            36000..57120 => [("AAA", 10.6), ("BBB", 10.5)],
            _ => [("AAA", 0.0), ("BBB", 10.5)],
        };
        let end = traded(&folder, 0, 57180, prices, opens().unwrap());
        assert_eq!(
            (end.unpriced, end.held.len(), end.halted),
            (vec!["AAA".to_owned()], 2, true)
        );
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_slow_morning_gives_the_first_prices_more_time() {
        let folder = folder();
        let end = traded(
            &folder,
            FIRST,
            Time::MAX,
            |_| [("AAA", 10.0), ("BBB", 10.0)],
            opens().unwrap(),
        );
        assert!(end.rows.is_empty() && end.cash == 1000.0);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_name_without_a_price_leaves_its_share_in_cash() {
        let both = |_| [("AAA", 10.0), ("BBB", 10.0)];
        let one = |_| [("AAA", 10.0), ("BBB", 0.0)];
        let neither = |_| [("AAA", 0.0), ("BBB", 0.0)];
        let dear = |_| [("AAA", 500.0), ("BBB", 500.0)];
        for (prices, lacks, planned, cash) in [
            (both as fn(Time) -> _, "", 2, 100.0),
            (one, "BBB", 1, 550.0),
            (neither, "AAA BBB", 0, 1000.0),
            (dear, "", 0, 1000.0),
        ] {
            let folder = folder();
            let path = folder.join("log");
            let writer = fs::File::create(&path).unwrap();
            let log = tracing_subscriber::fmt().json().with_writer(writer).finish();
            let end =
                tracing::subscriber::with_default(log, || traded(&folder, 240, Time::MAX, prices, opens().unwrap()));
            assert_eq!(end.cash, cash);
            assert_eq!(end.held.len(), planned);
            if planned > 0 {
                assert_eq!(end.held["AAA"], 45);
            }
            if planned == 2 {
                assert_eq!(end.held["BBB"], 45);
            }
            let log = fs::read_to_string(path).unwrap();
            let mut lines = log
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap());
            let line = lines
                .find(|line| line["fields"]["message"] == "the day's orders")
                .unwrap();
            assert_eq!(line["fields"]["unpriced"], lacks);
            assert_eq!(line["fields"]["planned"], planned);
            assert_eq!(line["level"], if planned == 2 { "INFO" } else { "WARN" });
            fs::remove_dir_all(folder).unwrap();
        }
    }

    #[test]
    fn a_holding_without_a_price_loses_its_floor_or_stops_a_buy() {
        let folder = folder();
        let (eve, (cash, mut positions, notes)) = opens().unwrap();
        // Hard risk and the gap from the close would each sell it whole at the old price.
        let (shares, cost, price) = (1, 25.0, 8.0);
        positions.insert("AAA".into(), Position { shares, cost, price });
        // A price comes in time for a stop, too late for the book.
        let prices = |now| [("AAA", if now < OPEN + FIRST { 0.0 } else { 10.0 }), ("BBB", 10.0)];
        let end = traded(&folder, 240, Time::MAX, prices, (eve, (cash, positions, notes)));
        let names: Vec<String> = serde_json::from_slice(&fs::read(folder.join(NAMES)).unwrap()).unwrap();
        assert!(names.iter().any(|name| name == "AAA"));
        assert_eq!(end.held["AAA"], 1);
        assert_eq!(end.held["BBB"], 45);
        assert!(end.without_stop.is_empty());
        let journal = Journal::open(&folder.join(JOURNAL), DAY).unwrap();
        let (today, _) = journal.beginnings().unwrap();
        assert!(today.unwrap().settings.floors.contains_key("AAA"));
        fs::remove_dir_all(folder).unwrap();
    }
}
