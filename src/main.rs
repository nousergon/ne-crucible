//! `ne-crucible compare|features|members|session|chain|hard-risk DAYS_FOLDER DAY...`: builds each recorded day's book,
//! features, universe cut or session again and compares it with what the engine this replaces recorded. Logs one JSON
//! line per day and exits with 0 if every day is the same, 1 if at least one day differs and every day was built,
//! or 2 if at least one day was not built or the arguments are wrong. `ne-crucible account` reads the account at the
//! broker once, `write-features` makes a day's features, `score` scores one day or fills missing scores, `evening`
//! makes both features and scores for days that are still missing, `inputs` says which inputs of the model broke, and
//! `book` trades them in the new engine's own book and reports how it has done. `spread` says how that book is spread.
//! `live` trades a day while it goes on, at a pretended broker.

use std::{collections::BTreeMap, error::Error, fs, io, path::Path, process::ExitCode, str::FromStr, time::Instant};

use ne_crucible::{
    PRODUCT,
    book::book,
    broker::ib::{Holding, Reader},
    calendar::Date,
    choice::choose,
    collected,
    dry_run::{self, dry_run},
    evening::evening,
    exposure::spread,
    features::{self, Bar, Company},
    gaps,
    learn::Archive,
    live::{self, live, morning},
    model,
    portfolio::Day,
    rankings,
    recipe::Recipe,
    record, recorded,
    risk::Risk,
    session,
};
use tracing::{Subscriber, error, info, info_span, warn};
use tracing_subscriber::fmt::MakeWriter;
use uuid::Uuid;

const USAGE: &str = "usage: compare|features|members|session|chain|hard-risk DAYS_FOLDER DAY... | write-features DAY_FOLDER OUT_FILE | write-features STORE DAY OUT_FILE | dry-run STORE DAY SCORES SETTINGS OUT_FILE [LAST_FILE] | score ARCHIVE RECIPES NAME [DAY] | choose ARCHIVE RECIPES NAME OTHER... | evening STORE ARCHIVE RECIPES NAME OTHER_SCORES | inputs ARCHIVE RECIPES NAME | book STORE ARCHIVE RECIPES NAME SETTINGS | spread STORE ARCHIVE | live STORE DAY SCORES SETTINGS DAY_FOLDER | calendar DAY | record LINES OUT_FILE | account";
/// What `live` begins with. It starts that itself.
const LIVE_MORNING: &str = "live-morning";
/// The dollar volume a name must trade in a day to count as liquid. Operator configuration.
const LIQUIDITY_FLOOR: &str = "NE_CRUCIBLE_LIQUIDITY_FLOOR_USD";
/// A Python with the libraries of `model/`, if it isn't the one that a release is installed with.
const PYTHON: &str = "NE_CRUCIBLE_PYTHON";
/// Where the broker's gateway listens, the number of this program there, and the account. Operator configuration.
const GATEWAY: &str = "NE_CRUCIBLE_GATEWAY";
const GATEWAY_CLIENT: &str = "NE_CRUCIBLE_GATEWAY_CLIENT";
const ACCOUNT: &str = "NE_CRUCIBLE_ACCOUNT";
/// The commit this build came from, set at build time.
const CODE_SHA: &str = match option_env!("NE_CRUCIBLE_SHA") {
    Some(sha) => sha,
    None => "unknown",
};

/// Builds one recorded day and returns whether it came out the same.
fn compare(folder: &Path) -> Result<bool, Box<dyn Error>> {
    let start = Instant::now();
    compare_book("compare", folder, recorded::read(folder)?, start)
}

/// Builds one recorded day from its prices, company records and model scores through features, the cut and
/// the session to the book, and returns whether the book came out the same as the recorded one. The book
/// held, the hard-risk decision and the settings are the recorded ones.
fn compare_chain(folder: &Path) -> Result<bool, Box<dyn Error>> {
    let start = Instant::now();
    let day = recorded::read_features(folder)?;
    let built = features::build(&day.bars, &day.day, &day.companies, liquidity_floor()?)?;
    let (cut, _) = recorded::read_members(folder)?;
    let members = rankings::members(&built, &cut)?;
    let (scores, _, stances) = recorded::read_session(folder)?;
    let mut session = session::build(&scores, &members, &day.bars, &built, &day.day);
    if !stances {
        // The engine sized every name in full before 2026-12-22.
        session.stance_cap.fill(1.0);
    }
    compare_book("chain", folder, recorded::read_built(folder, &session, &built)?, start)
}

fn compare_book(step: &str, folder: &Path, record: recorded::Record, start: Instant) -> Result<bool, Box<dyn Error>> {
    let day = Day {
        stocks: &record.stocks,
        settings: &record.settings,
        cost: record.recipe.cost,
        notional: record.notional,
        buying: record.buying,
    };
    let book = day.build(&Risk::new(&record.returns)?)?;
    let comparison = recorded::compare(&record, &book);
    let same = comparison.same();
    let differences = comparison.differences.join("; ");
    let ms = start.elapsed().as_millis();
    result(
        step,
        folder,
        same,
        &differences,
        ms,
        Extra::Book {
            fallback: book.fallback,
            orders: comparison.orders,
            shares_off: comparison.most_shares_off,
            weight_off: comparison.largest_weight_difference,
        },
    );
    Ok(same)
}

/// What a step adds to its result line beyond the fields every step shares.
enum Extra {
    Book {
        fallback: bool,
        orders: usize,
        shares_off: i64,
        weight_off: f64,
    },
    Features {
        features: usize,
        inputs: usize,
    },
    Members {
        members: usize,
        recorded: usize,
    },
    Session {
        names: usize,
        stances: bool,
    },
    HardRisk,
}

/// Writes the one result line of a step, so every step logs the same fields.
fn result(step: &str, folder: &Path, same: bool, differences: &str, ms: u128, extra: Extra) {
    let day = folder.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    // tracing writes a u128 as a JSON string.
    let ms = u64::try_from(ms).unwrap_or(u64::MAX);
    macro_rules! emit {
        ($($extra:tt)*) => {
            if same {
                info!(step, day, same, differences, ms, $($extra)* "same");
            } else {
                warn!(step, day, same, differences, ms, $($extra)* "different");
            }
        };
    }
    match extra {
        Extra::Book {
            fallback,
            orders,
            shares_off,
            weight_off,
        } => emit!(fallback, orders, shares_off, weight_off,),
        Extra::Features { features, inputs } => emit!(features, inputs,),
        Extra::Members { members, recorded } => emit!(members, recorded,),
        Extra::Session { names, stances } => emit!(names, stances,),
        Extra::HardRisk => emit!(),
    }
}

/// A value of the operator's configuration.
fn setting(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}

fn number<T: FromStr>(name: &str) -> Result<T, String> {
    setting(name)?.parse().map_err(|_| format!("{name} is not a number"))
}

/// The liquidity floor, from the operator's configuration.
fn liquidity_floor() -> Result<f64, Box<dyn Error>> {
    Ok(number(LIQUIDITY_FLOOR)?)
}

/// Reads the account at the broker once and logs how much of it came, without its amounts and names. `off_bps` is what
/// cash and holdings at our prices miss of the broker's own sum. Prices may be 15 minutes old, so it isn't 0.
fn read_account() -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let broker = Reader::connect(&setting(GATEWAY)?, number(GATEWAY_CLIENT)?, &setting(ACCOUNT)?)?;
    let account = broker.account()?;
    let held = broker.held()?;
    let prices = broker.prices(&held)?;
    let worth = |(name, of): (&String, &Holding)| prices.get(name).map(|price| price * of.shares as f64);
    // `None` as soon as one holding has no price.
    let sum = held
        .iter()
        .map(worth)
        .sum::<Option<f64>>()
        .map(|sum| sum + account.cash);
    let off_bps = sum.map(|sum| (sum / account.worth - 1.0) * 10_000.0);
    let off_bps = off_bps.filter(|off| account.worth > 0.0 && off.is_finite());
    info!(
        held = held.len(),
        priced = prices.len(),
        off_bps,
        ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        "account read"
    );
    off_bps.ok_or("a holding has no price or the account no usable worth, so nothing was compared")?;
    Ok(())
}

/// Builds one recorded day's features and returns whether every one matches the recorded value.
fn compare_features(folder: &Path) -> Result<bool, Box<dyn Error>> {
    let start = Instant::now();
    let floor = liquidity_floor()?;
    let day = recorded::read_features(folder)?;
    let built = features::build(&day.bars, &day.day, &day.companies, floor)?;
    let rows = recorded::compare_features(&built, &day.recorded);
    let off: Vec<String> = rows
        .iter()
        .filter(|(_, largest, one_sided)| *largest > 1e-9 || *one_sided > 0)
        .map(|(name, largest, one_sided)| format!("{name} {largest:.1e} ({one_sided} one-sided)"))
        .collect();
    let ms = start.elapsed().as_millis();
    let same = off.is_empty();
    let differences = off.join("; ");
    let inputs = recorded::replay_inputs().len();
    result(
        "features",
        folder,
        same,
        &differences,
        ms,
        Extra::Features {
            features: rows.len(),
            inputs,
        },
    );
    Ok(same)
}

/// Builds one recorded day's features, then its universe cut, and returns whether the cut kept the recorded
/// names in the recorded order.
fn compare_members(folder: &Path) -> Result<bool, Box<dyn Error>> {
    let start = Instant::now();
    let floor = liquidity_floor()?;
    let day = recorded::read_features(folder)?;
    let built = features::build(&day.bars, &day.day, &day.companies, floor)?;
    let (cut, recorded) = recorded::read_members(folder)?;
    let members = rankings::members(&built, &cut)?;
    let ms = start.elapsed().as_millis();
    let same = members == recorded;
    let differences = member_differences(&members, &recorded);
    result(
        "members",
        folder,
        same,
        &differences,
        ms,
        Extra::Members {
            members: members.len(),
            recorded: recorded.len(),
        },
    );
    Ok(same)
}

/// Describes how our members differ from the recorded ones: names only in one list, and where the common
/// names first appear in another order.
fn member_differences(ours: &[String], recorded: &[String]) -> String {
    let ours_names: std::collections::BTreeSet<&String> = ours.iter().collect();
    let recorded_names: std::collections::BTreeSet<&String> = recorded.iter().collect();
    let mut parts = Vec::new();
    let only_here: Vec<&str> = ours_names
        .difference(&recorded_names)
        .map(|name| name.as_str())
        .collect();
    if !only_here.is_empty() {
        parts.push(format!("only here: {}", only_here.join(", ")));
    }
    let only_recorded: Vec<&str> = recorded_names
        .difference(&ours_names)
        .map(|name| name.as_str())
        .collect();
    if !only_recorded.is_empty() {
        parts.push(format!("only recorded: {}", only_recorded.join(", ")));
    }
    let ours_common: Vec<(usize, &String)> = ours
        .iter()
        .enumerate()
        .filter(|(_, name)| recorded_names.contains(*name))
        .collect();
    let recorded_common: Vec<&String> = recorded.iter().filter(|name| ours_names.contains(*name)).collect();
    let position = ours_common
        .into_iter()
        .zip(recorded_common)
        .find(|((_, a), b)| a != b)
        .map(|((index, _), _)| index + 1);
    if let Some(position) = position {
        parts.push(format!("order differs from position {position}"));
    }
    parts.join("; ")
}

/// Builds one recorded day's features, cut and session from its prices, company records and model scores,
/// and returns whether the session matches the one the engine built.
fn compare_session(folder: &Path) -> Result<bool, Box<dyn Error>> {
    let start = Instant::now();
    let floor = liquidity_floor()?;
    let day = recorded::read_features(folder)?;
    let built = features::build(&day.bars, &day.day, &day.companies, floor)?;
    let (cut, _) = recorded::read_members(folder)?;
    let members = rankings::members(&built, &cut)?;
    let (scores, recorded, stances) = recorded::read_session(folder)?;
    let ours = session::build(&scores, &members, &day.bars, &built, &day.day);
    let mut off = Vec::new();
    let names = recorded.tickers.len();
    let aligned = [recorded.alpha.len(), recorded.eligible.len(), recorded.stance_cap.len()]
        .iter()
        .all(|length| *length == names);
    if !aligned {
        off.push("the recorded session's lists differ in length".to_string());
    } else if ours.tickers != recorded.tickers {
        off.push("tickers".to_string());
    } else {
        let mut pairs = vec![("alpha", &ours.alpha, &recorded.alpha)];
        if stances {
            pairs.push(("stance_cap", &ours.stance_cap, &recorded.stance_cap));
        }
        for (name, a, b) in pairs {
            let n = a.iter().zip(b).filter(|(x, y)| (*x - *y).abs() > 1e-12).count();
            if n > 0 {
                off.push(format!("{name} on {n} names"));
            }
        }
        let n = ours
            .eligible
            .iter()
            .zip(&recorded.eligible)
            .filter(|(x, y)| x != y)
            .count();
        if n > 0 {
            off.push(format!("eligible on {n} names"));
        }
    }
    let ms = start.elapsed().as_millis();
    let same = off.is_empty();
    let differences = off.join("; ");
    result(
        "session",
        folder,
        same,
        &differences,
        ms,
        Extra::Session {
            names: ours.tickers.len(),
            stances,
        },
    );
    Ok(same)
}

/// Builds one day's features and writes them where the model reads them.
fn write_features(
    day: &str,
    bars: &[Bar],
    companies: &BTreeMap<String, Company>,
    out: &Path,
) -> Result<(), Box<dyn Error>> {
    let built = features::build(bars, day, companies, liquidity_floor()?)?;
    model::save(out, &model::features_table(&built, companies)?)?;
    info!(day, file = %out.display(), names = built.tickers.len(), "features written");
    Ok(())
}

fn open(archive: &str) -> Result<Archive, Box<dyn Error>> {
    let python = match std::env::var_os(PYTHON) {
        Some(python) => python.into(),
        None => std::env::current_exe()?.with_file_name("python"),
    };
    Ok(Archive::new(Path::new(archive), &python))
}

/// Which of the three outcomes a run had.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Same,
    Different {
        days: usize,
        different: usize,
    },
    NotBuilt {
        days: usize,
        different: usize,
        not_built: usize,
    },
}

/// The program. It gets what it needs from its caller, so a test can call it.
fn run(args: &[String]) -> Result<Outcome, Box<dyn Error>> {
    match args {
        [command, day] if command == "calendar" => {
            let day = Date::parse(day)?;
            info!(%day, trades = day.is_trading_day()?, "calendar");
            return Ok(Outcome::Same);
        }
        [command, folder, out] if command == "write-features" => {
            let of = recorded::read_features(Path::new(folder))?;
            write_features(&of.day, &of.bars, &of.companies, Path::new(out))?;
            return Ok(Outcome::Same);
        }
        [command, store, day, out] if command == "write-features" => {
            let of = collected::day(Path::new(store), day)?;
            write_features(day, &of.bars, &of.companies, Path::new(out))?;
            return Ok(Outcome::Same);
        }
        [command, store, day, scores, settings, out, last @ ..] if command == "dry-run" && last.len() < 2 => {
            let files = dry_run::Files {
                store: Path::new(store),
                scores: Path::new(scores),
                settings: Path::new(settings),
                last: last.first().map(Path::new),
                out: Path::new(out),
            };
            dry_run(&files, day, liquidity_floor()?)?;
            return Ok(Outcome::Same);
        }
        [command, late @ .., store, day, scores, settings, folder]
            if (command == "live" && late.is_empty()) || (command == LIVE_MORNING && late.len() == 1) =>
        {
            let files = live::Files {
                store: Path::new(store),
                scores: Path::new(scores),
                settings: Path::new(settings),
                folder: Path::new(folder),
            };
            match late {
                [late] => morning(&files, late, day, liquidity_floor()?)?,
                _ => live(&files, day, LIVE_MORNING)?,
            }
            return Ok(Outcome::Same);
        }
        [command, archive, recipes, name, day @ ..] if command == "score" && day.len() < 2 => {
            let start = Instant::now();
            let archive = open(archive)?;
            let recipe = Recipe::read(Path::new(recipes), name)?;
            let report = |day, (name, stocks, rows_learned)| {
                info!(%day, name, stocks, rows_learned, "scored");
            };
            if let Some(day) = day.first() {
                let day = Date::parse(day)?;
                for scored in archive.score(&recipe, day)? {
                    report(day, scored);
                }
                info!(%day, name, ms = start.elapsed().as_millis(), "all scored");
            } else {
                archive.score_missing(&recipe, report)?;
            }
            return Ok(Outcome::Same);
        }
        [command, archive, recipes, name, others @ ..] if command == "choose" && !others.is_empty() => {
            let read = |name: &String| Recipe::read(Path::new(recipes), name);
            let current = read(name)?;
            let others = others.iter().map(read).collect::<Result<Vec<_>, _>>()?;
            choose(&open(archive)?, &current, &others)?;
            return Ok(Outcome::Same);
        }
        [command, store, archive, recipes, name, others] if command == "evening" => {
            let (store, floor) = (Path::new(store), liquidity_floor()?);
            let archive = open(archive)?;
            let recipe = Recipe::read(Path::new(recipes), name)?;
            let days = || collected::days(store);
            evening(days, &archive, &recipe, Path::new(others), |day| {
                let day = day.to_string();
                let of = collected::day(store, &day)?;
                let built = features::build(&of.bars, &day, &of.companies, floor)?;
                model::features_table(&built, &of.companies)
            })?;
            return Ok(Outcome::Same);
        }
        [command, archive, recipes, name] if command == "inputs" => {
            gaps::inputs(&open(archive)?, &Recipe::read(Path::new(recipes), name)?)?;
            return Ok(Outcome::Same);
        }
        [command, store, archive, recipes, name, settings] if command == "book" => {
            let floor = liquidity_floor()?;
            let archive = open(archive)?;
            let recipe = Recipe::read(Path::new(recipes), name)?;
            let trade = |scores: &Path, day: Date, last: Option<&Path>, out: &Path| {
                let files = dry_run::Files {
                    store: Path::new(store),
                    scores,
                    settings: Path::new(settings),
                    last,
                    out,
                };
                dry_run(&files, &day.to_string(), floor)
            };
            let benchmark = dry_run::benchmark(Path::new(settings))?;
            let market = |day| collected::closes(Path::new(store), day, &benchmark);
            book(&archive, &recipe, trade, market)?;
            return Ok(Outcome::Same);
        }
        [command, lines, out] if command == "record" => {
            let lines = fs::read_to_string(lines).map_err(|_| "the evening's lines can't be read")?;
            let record = serde_json::to_vec_pretty(&record::record(&lines)?)?;
            // Written beside it in a file of this run's own and then put in its place, so the last record stands until a
            // whole new one replaces it, and two runs at once never write one file.
            let out = Path::new(out);
            let mut written = out.as_os_str().to_owned();
            written.push(format!(".{}.part", Uuid::new_v4()));
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&written)
                .map_err(|_| "the record can't be written")?;
            io::Write::write_all(&mut file, &record)
                .and_then(|()| file.sync_all())
                .map_err(|_| "the record can't be written")?;
            fs::rename(&written, out).map_err(|_| "the record can't be put in place")?;
            return Ok(Outcome::Same);
        }
        [command, store, archive] if command == "spread" => {
            spread(Path::new(store), &open(archive)?)?;
            return Ok(Outcome::Same);
        }
        _ => (),
    }
    if args == ["account"] {
        read_account()?;
        return Ok(Outcome::Same);
    }
    let [command, folder, days @ ..] = args else {
        return Err(USAGE.into());
    };
    let check = match command.as_str() {
        "compare" => compare,
        "features" => compare_features,
        "members" => compare_members,
        "session" => compare_session,
        "chain" => compare_chain,
        "hard-risk" => compare_hard_risk,
        _ => return Err(USAGE.into()),
    };
    if days.is_empty() {
        return Err(USAGE.into());
    }
    let mut different = 0;
    let mut not_built = 0;
    for day in days {
        match check(&Path::new(folder).join(day)) {
            Ok(true) => {}
            Ok(false) => different += 1,
            Err(fault) => {
                error!(day, %fault, "not built");
                not_built += 1;
            }
        }
    }
    if not_built > 0 {
        Ok(Outcome::NotBuilt {
            days: days.len(),
            different,
            not_built,
        })
    } else if different > 0 {
        Ok(Outcome::Different {
            days: days.len(),
            different,
        })
    } else {
        Ok(Outcome::Same)
    }
}

/// Decides one recorded day's hard risk again from its broker facts and the state carried from the session
/// before, and returns whether the decision matches the recorded one.
fn compare_hard_risk(folder: &Path) -> Result<bool, Box<dyn Error>> {
    let start = Instant::now();
    let off = recorded::compare_hard_risk(folder)?;
    let ms = start.elapsed().as_millis();
    let same = off.is_empty();
    let differences = off.join("; ");
    result("hard-risk", folder, same, &differences, ms, Extra::HardRisk);
    Ok(same)
}

/// One JSON line per event, each with the run it belongs to.
fn json_log(writer: impl for<'a> MakeWriter<'a> + Send + Sync + 'static) -> impl Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_writer(writer)
        .finish()
}

fn start(args: &[String]) -> ExitCode {
    let _run = info_span!("run", program = PRODUCT, id = %Uuid::new_v4(), code_sha = CODE_SHA).entered();
    match run(args) {
        Ok(Outcome::Same) => {
            info!("done");
            ExitCode::SUCCESS
        }
        Ok(Outcome::Different { days, different }) => {
            error!(error = %format!("{different} of {days} days differ, 0 not built"), "failed");
            ExitCode::from(1)
        }
        Ok(Outcome::NotBuilt {
            days,
            different,
            not_built,
        }) => {
            error!(error = %format!("{different} of {days} days differ, {not_built} not built"), "failed");
            ExitCode::from(2)
        }
        Err(error) => {
            error!(%error, "failed");
            ExitCode::from(2)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A server checks the release it installs with this.
    if args == ["--version"] {
        println!("{PRODUCT} {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    tracing::subscriber::with_default(json_log(io::stdout), || start(&args))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn member_differences_names_the_names_and_order() {
        let ours: Vec<String> = ["AAA", "BBB", "CCC"].map(String::from).to_vec();
        let recorded: Vec<String> = ["BBB", "AAA", "DDD"].map(String::from).to_vec();
        assert_eq!(
            member_differences(&ours, &recorded),
            "only here: CCC; only recorded: DDD; order differs from position 1"
        );
        assert_eq!(member_differences(&ours, &ours), "");
        let missing: Vec<String> = ["BBB", "CCC"].map(String::from).to_vec();
        assert_eq!(member_differences(&ours, &missing), "only here: AAA");
    }

    #[test]
    fn a_failure_that_cannot_be_traced_to_its_run() {
        let (reader, writer) = io::pipe().unwrap();
        let code = tracing::subscriber::with_default(json_log(Arc::new(writer)), || start(&["nonsense".into()]));

        assert_eq!(code, ExitCode::from(2));
        let lines = io::read_to_string(reader).unwrap();
        let failed = lines.lines().last().unwrap();
        assert!(failed.contains(r#""message":"failed""#), "{failed}");
        assert!(
            failed.contains(r#""spans":[{"code_sha":"unknown","id":""#)
                && failed.contains(r#""program":"ne-crucible""#),
            "{failed}"
        );
    }

    #[test]
    fn a_day_that_was_not_built_returns_not_built() {
        let folder = std::env::temp_dir().join(format!("ne-crucible-{}", Uuid::new_v4()));
        std::fs::create_dir(&folder).unwrap();
        let args = [
            "compare".to_string(),
            folder.to_str().unwrap().to_string(),
            "2026-01-02".to_string(),
        ];
        let outcome = run(&args);
        std::fs::remove_dir(&folder).unwrap();
        assert_eq!(
            outcome.unwrap(),
            Outcome::NotBuilt {
                days: 1,
                different: 0,
                not_built: 1,
            }
        );
    }

    #[test]
    fn a_result_line_whose_fields_differ_between_steps() {
        let (reader, writer) = io::pipe().unwrap();
        tracing::subscriber::with_default(json_log(Arc::new(writer)), || {
            result(
                "features",
                Path::new("/days/2026-01-02"),
                false,
                "rsi_14 2.0e-3 (0 one-sided)",
                12,
                Extra::Features {
                    features: 10,
                    inputs: 4,
                },
            );
            result(
                "compare",
                Path::new("/days/2026-01-02"),
                true,
                "",
                5,
                Extra::Book {
                    fallback: false,
                    orders: 0,
                    shares_off: 0,
                    weight_off: 0.0,
                },
            );
        });
        let lines = io::read_to_string(reader).unwrap();
        let mut lines = lines.lines();
        let features = lines.next().unwrap();
        assert!(features.contains(r#""step":"features""#), "{features}");
        assert!(features.contains(r#""day":"2026-01-02""#), "{features}");
        assert!(features.contains(r#""same":false"#), "{features}");
        assert!(
            features.contains(r#""differences":"rsi_14 2.0e-3 (0 one-sided)""#),
            "{features}"
        );
        assert!(features.contains(r#""ms":12,"#), "{features}");
        let compare = lines.next().unwrap();
        assert!(compare.contains(r#""ms":5,"#), "{compare}");
        assert!(compare.contains(r#""same":true"#), "{compare}");
        assert!(compare.contains(r#""differences":"""#), "{compare}");
    }
}
