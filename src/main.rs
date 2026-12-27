//! `ne-crucible compare DAYS_FOLDER DAY...`: builds each recorded day again and compares it with the book the
//! engine this replaces made. Logs one JSON line per day and exits with 1 if a day differs or can't be read.

use std::{error::Error, io, path::Path, process::ExitCode, time::Instant};

use ne_crucible::{PRODUCT, portfolio::Day, recorded, risk::Risk};
use tracing::{Subscriber, error, info, info_span, warn};
use tracing_subscriber::fmt::MakeWriter;
use uuid::Uuid;

const USAGE: &str = "usage: compare DAYS_FOLDER DAY...";

/// Builds one recorded day and returns whether it came out the same.
fn compare(folder: &Path) -> Result<bool, Box<dyn Error>> {
    let start = Instant::now();
    let record = recorded::read(folder)?;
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
    let fields = (
        comparison.orders,
        comparison.most_shares_off,
        comparison.largest_weight_difference,
    );
    let differences = comparison.differences.join("; ");
    let ms = start.elapsed().as_millis();
    if same {
        info!(day = %folder.display(), fallback = book.fallback, orders = fields.0, shares_off = fields.1, weight_off = fields.2, ms, "same");
    } else {
        warn!(day = %folder.display(), fallback = book.fallback, orders = fields.0, shares_off = fields.1, weight_off = fields.2, ms, differences, "different");
    }
    Ok(same)
}

/// The program. It gets what it needs from its caller, so a test can call it.
fn run(args: &[String]) -> Result<(), Box<dyn Error>> {
    let [command, folder, days @ ..] = args else {
        return Err(USAGE.into());
    };
    if command != "compare" || days.is_empty() {
        return Err(USAGE.into());
    }
    let mut different = 0;
    for day in days {
        match compare(&Path::new(folder).join(day)) {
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
}
