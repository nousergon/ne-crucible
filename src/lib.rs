//! Builds the day's stock portfolio from plain files: the book held, the model's alphas and the strategy's
//! settings. The rule numbers in the comments are those of the rules list the engine is checked against.

pub mod broker;
pub mod calendar;
pub mod collected;
pub mod features;
pub mod funds;
pub mod hard_risk;
pub mod model;
pub mod orders;
pub mod portfolio;
pub mod rankings;
pub mod recorded;
pub mod report;
pub mod risk;
pub mod session;
pub mod settings;
pub mod small_order;
mod solve;
pub mod stops;
pub mod timing;
pub mod trading_day;

/// The program's name, in one place, because it may change.
pub const PRODUCT: &str = env!("CARGO_PKG_NAME");

/// The day as it appears in result lines and reports.
pub fn day_name(folder: &std::path::Path) -> &str {
    folder.file_name().and_then(|name| name.to_str()).unwrap_or_default()
}

#[derive(Debug, thiserror::Error)]
pub enum Fault {
    #[error("{0}")]
    Input(String),
    #[error("a rule can't be kept: {0}")]
    Rule(String),
    #[error("the optimizer failed: {0}")]
    Solver(String),
    #[error(transparent)]
    File(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Yaml(#[from] serde_yaml_ng::Error),
    #[error(transparent)]
    Parquet(#[from] parquet::errors::ParquetError),
    #[error(transparent)]
    Arrow(#[from] arrow::error::ArrowError),
}
