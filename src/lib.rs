//! Builds the day's stock portfolio from plain files: the book held, the model's alphas and the strategy's
//! settings. The rule numbers in the comments are those of the rules list the engine is checked against.

pub mod beside;
pub mod better;
pub mod book;
pub mod broker;
pub mod calendar;
pub mod choice;
pub mod collected;
pub mod company;
pub mod dry_run;
pub mod earned;
pub mod evening;
pub mod exposure;
pub mod features;
pub mod folds;
pub mod funds;
/// Pure checks for worsening gaps and stuck feature columns.
pub mod gaps;
pub mod graded;
pub mod hard_risk;
pub mod learn;
pub mod lineup;
pub mod model;
pub mod morning;
pub mod opening;
pub mod orders;
pub mod portfolio;
pub mod ranked;
pub mod rankings;
pub mod recipe;
pub mod recorded;
pub mod risk;
pub mod session;
pub mod settings;
pub mod small_order;
mod solve;
pub mod stops;
pub mod timing;
pub mod trading_day;
pub mod why;

use std::{fs::File, path::Path};

use serde::de::DeserializeOwned;

/// The program's name, in one place, because it may change.
pub const PRODUCT: &str = env!("CARGO_PKG_NAME");

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("{0}")]
    Input(String),
    #[error("a rule can't be kept: {0}")]
    Rule(String),
    #[error("the optimizer failed: {0}")]
    Solver(String),
    #[error(transparent)]
    Refused(#[from] orders::Refused),
    #[error(transparent)]
    File(#[from] std::io::Error),
    #[error(transparent)]
    Parquet(#[from] parquet::errors::ParquetError),
    #[error(transparent)]
    Arrow(#[from] arrow::error::ArrowError),
}

/// Until this is closed, no other run gets it for the same folder. The system also closes it when the program dies.
pub(crate) fn alone(folder: &Path) -> Result<File, Fault> {
    let unusable = |fault: std::io::Error| Fault::Input(format!("the folder can't be used: {:?}", fault.kind()));
    let locked = File::open(folder).map_err(unusable)?;
    let done = locked.try_lock();
    done.map_err(|_| Fault::Rule("the folder can't be locked: another run may have it".into()))?;
    Ok(locked)
}

/// Reads an object. Serde would also take a list of the right values, and then nobody has said which is which.
pub(crate) fn json_object<T: DeserializeOwned>(text: &[u8]) -> Result<T, Fault> {
    if !text.trim_ascii_start().starts_with(b"{") {
        return Err(Fault::Input("the JSON must be an object".into()));
    }
    Ok(serde_json::from_slice(text)?)
}

/// Only where it is. The readers' own words quote what is there, and settings and holdings don't belong in a log.
fn unread(place: Option<(usize, usize)>) -> Fault {
    let place = place.map(|(line, column)| format!(" at line {line}, column {column}"));
    Fault::Input(format!("a text can't be read{}", place.unwrap_or_default()))
}

impl From<serde_json::Error> for Fault {
    fn from(error: serde_json::Error) -> Self {
        unread(Some((error.line(), error.column())))
    }
}

impl From<serde_yaml_ng::Error> for Fault {
    fn from(error: serde_yaml_ng::Error) -> Self {
        unread(error.location().map(|at| (at.line(), at.column())))
    }
}
