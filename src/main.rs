//! `ne-crucible compare|features|members|session|chain|hard-risk DAYS_FOLDER DAY...` or `write-features DAY_FOLDER OUT_FILE`: builds each recorded day's book, features,
//! universe cut or session again and compares it with what the engine this replaces recorded. Logs one JSON
//! line per day and exits with 1 if a day differs or can't be read.

use std::{error::Error, io, path::Path, process::ExitCode, time::Instant};

use ne_crucible::{PRODUCT, features, model, portfolio::Day, rankings, recorded, risk::Risk, session};
use tracing::{Subscriber, error, info, info_span, warn};
use tracing_subscriber::fmt::MakeWriter;
use uuid::Uuid;

const USAGE: &str =
    "usage: compare|features|members|session|chain|hard-risk DAYS_FOLDER DAY... | write-features DAY_FOLDER OUT_FILE";
/// The dollar volume a name must trade in a day to count as liquid. Operator configuration.
const LIQUIDITY_FLOOR: &str = "NE_CRUCIBLE_LIQUIDITY_FLOOR_USD";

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
    let comparison = recorded::compare(&record, &book.weights);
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
        first_difference: Option<usize>,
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
        Extra::Members {
            members,
            recorded,
            first_difference,
        } => match first_difference {
            Some(first_difference) => emit!(members, recorded, first_difference,),
            None => emit!(members, recorded,),
        },
        Extra::Session { names, stances } => emit!(names, stances,),
        Extra::HardRisk => emit!(),
    }
}

/// The liquidity floor, from the operator's configuration.
fn liquidity_floor() -> Result<f64, Box<dyn Error>> {
    Ok(std::env::var(LIQUIDITY_FLOOR)
        .map_err(|_| format!("{LIQUIDITY_FLOOR} is not set"))?
        .parse()
        .map_err(|_| format!("{LIQUIDITY_FLOOR} is not a number"))?)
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
    let first_difference = (!same).then(|| {
        members
            .iter()
            .zip(&recorded)
            .position(|(a, b)| a != b)
            .unwrap_or(members.len().min(recorded.len()))
    });
    let differences = first_difference.map_or_else(String::new, |first| format!("first difference at {first}"));
    result(
        "members",
        folder,
        same,
        &differences,
        ms,
        Extra::Members {
            members: members.len(),
            recorded: recorded.len(),
            first_difference,
        },
    );
    Ok(same)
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

/// Builds one recorded day's features and writes them where the model reads them.
fn write_features(folder: &Path, out: &Path) -> Result<(), Box<dyn Error>> {
    let day = recorded::read_features(folder)?;
    let built = features::build(&day.bars, &day.day, &day.companies, liquidity_floor()?)?;
    model::write_features(out, &built, &day.companies)?;
    info!(day = %day.day, file = %out.display(), names = built.tickers.len(), "features written");
    Ok(())
}

/// The program. It gets what it needs from its caller, so a test can call it.
fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    if let [command, folder, out] = args
        && command == "write-features"
    {
        return write_features(Path::new(folder), Path::new(out));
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
    for day in days {
        match check(&Path::new(folder).join(day)) {
            Ok(true) => {}
            Ok(false) => different += 1,
            Err(fault) => {
                error!(day, %fault, "not built");
                different += 1;
            }
        }
    }
    match different {
        0 => Ok(()),
        n => Err(format!("{n} of {} days differ or were not built", days.len()).into()),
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
    let _run = info_span!("run", program = PRODUCT, id = %Uuid::new_v4()).entered();
    match run(args) {
        Ok(()) => {
            info!("done");
            ExitCode::SUCCESS
        }
        Err(error) => {
            error!(%error, "failed");
            ExitCode::FAILURE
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
    fn a_failure_that_cannot_be_traced_to_its_run() {
        let (reader, writer) = io::pipe().unwrap();
        let code = tracing::subscriber::with_default(json_log(Arc::new(writer)), || start(&["nonsense".into()]));

        assert_eq!(code, ExitCode::FAILURE);
        let lines = io::read_to_string(reader).unwrap();
        let failed = lines.lines().last().unwrap();
        assert!(failed.contains(r#""message":"failed""#), "{failed}");
        assert!(
            failed.contains(r#""spans":[{"id":""#) && failed.contains(r#""program":"ne-crucible""#),
            "{failed}"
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
