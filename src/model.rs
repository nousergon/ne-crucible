//! The two files shared with the Python model: the features it reads and the scores it writes back.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Write},
    path::Path,
    sync::Arc,
};

use arrow::{
    array::{ArrayRef, Date32Array, Float64Array, StringArray},
    datatypes::{DataType, Field, Schema},
    record_batch::RecordBatch,
};
use parquet::{arrow::ArrowWriter, basic::Compression, file::properties::WriterProperties};
use serde::Deserialize;

use crate::{
    Fault,
    calendar::Date,
    company,
    features::{Company, Features},
};

/// The features file's columns after `trading_day` and `ticker`, in order. `sector_raw` is text; every
/// other column is a number. The model reads columns by name, but the order is kept so the file matches
/// the one the engine this replaces wrote.
const FRONT: [&str; 29] = [
    "close_raw",
    "dollar_volume_20d_raw",
    "return_1d_log_return",
    "momentum_20d_log_return",
    "return_60d_log_return",
    "mom_12_1_log_return",
    "volatility_20d_ratio",
    "close_to_sma50_ratio",
    "close_to_sma200_ratio",
    "rsi_14_ratio",
    "liquidity_pass_raw",
    "tech_score_ratio",
    "momentum_20d_zscore",
    "return_60d_zscore",
    "mom_12_1_zscore",
    "market_return_1d_log_return",
    "beta_60d_raw",
    "residual_return_1d_log_return",
    "residual_vol_20d_ratio",
    "residual_momentum_252d_skip21d_ratio",
    "residual_momentum_252d_skip21d_zscore",
    "momentum_change_21d_log_return",
    "momentum_change_21d_zscore",
    "momentum_5d_log_return",
    "atr_14_ratio",
    "vol_ratio_10_60_ratio",
    "dist_from_52w_high_ratio",
    "dist_from_52w_low_ratio",
    SECTOR,
];

/// The company inputs come between these two.
const BACK: [&str; 10] = [
    "sustainable_growth_rate_ratio",
    "institutional_accumulation_raw",
    "return_120d_log_return",
    "quality_pillar_pct",
    "value_pillar_pct",
    "momentum_pillar_pct",
    "growth_pillar_pct",
    "stewardship_pillar_pct",
    "defensiveness_pillar_pct",
    "momentum_12_1_pillar_pct",
];

/// All columns after `trading_day` and `ticker`, in order.
pub fn columns() -> impl Iterator<Item = &'static str> {
    FRONT.into_iter().chain(company::ALL).chain(BACK)
}

/// The one text column.
pub const SECTOR: &str = "sector_raw";

/// Writes the day's features where the model reads them. A file already there is never replaced: a day's
/// files are written once, so a later run can't change what an earlier decision read.
pub fn write_features(path: &Path, features: &Features, companies: &BTreeMap<String, Company>) -> Result<(), Fault> {
    let rows = features.tickers.len();
    let day = Date::parse(&features.day)?.since_1970()?;
    let mut fields = vec![
        Field::new("trading_day", DataType::Date32, false),
        Field::new("ticker", DataType::Utf8, false),
    ];
    let mut arrays: Vec<ArrayRef> = vec![
        Arc::new(Date32Array::from(vec![day; rows])),
        Arc::new(StringArray::from(features.tickers.clone())),
    ];
    for name in columns() {
        if name == SECTOR {
            let sectors: Vec<Option<&str>> = features
                .tickers
                .iter()
                .map(|t| companies.get(t).and_then(|c| c.sector.as_deref()))
                .collect();
            fields.push(Field::new(name, DataType::Utf8, true));
            arrays.push(Arc::new(StringArray::from(sectors)));
            continue;
        }
        let values = features
            .columns
            .get(name)
            .ok_or_else(|| Fault::Input(format!("the features have no {name}")))?;
        let values: Vec<Option<f64>> = values.iter().map(|v| (!v.is_nan()).then_some(*v)).collect();
        fields.push(Field::new(name, DataType::Float64, true));
        arrays.push(Arc::new(Float64Array::from(values)));
    }
    let batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays)
        .map_err(|_| Fault::Input("the features table can't be formed".into()))?;
    // Made in memory, so that only the disk can fail below, and its error says which kind it is.
    let properties = WriterProperties::builder().set_compression(Compression::SNAPPY).build();
    let table = || {
        let mut writer = ArrowWriter::try_new(Vec::new(), batch.schema(), Some(properties))?;
        writer.write(&batch)?;
        writer.into_inner()
    };
    let table = table().map_err(|_| Fault::Input("the features can't be written as Parquet".into()))?;
    // Written beside the target first and linked in whole, so a failed write leaves nothing that blocks a retry,
    // and a file already at the target is still never replaced.
    let mut partial = path.as_os_str().to_owned();
    partial.push(format!(".partial-{}", std::process::id()));
    let partial = std::path::PathBuf::from(partial);
    // Only a partial file this call created is ever removed.
    let unwritten = |fault: io::Error| Fault::Input(format!("the features can't be written: {:?}", fault.kind()));
    let file = File::create_new(&partial).map_err(unwritten)?;
    let written = put(file, &table)
        .and_then(|()| std::fs::hard_link(&partial, path))
        .map_err(unwritten);
    match (written, std::fs::remove_file(&partial)) {
        (Ok(()), removed) => removed.map_err(unwritten),
        (Err(fault), Ok(())) => Err(fault),
        (Err(fault), Err(left)) => Err(Fault::Input(format!(
            "{fault}; and a partial file beside them is left behind: {:?}",
            left.kind()
        ))),
    }
}

fn put(mut file: File, table: &[u8]) -> io::Result<()> {
    file.write_all(table)?;
    file.sync_all()
}

/// What the model scored for one day: each name's alpha, and the spread of its error where it gives one.
#[derive(Debug, Clone, PartialEq)]
pub struct Scores {
    pub alpha: BTreeMap<String, f64>,
    pub spread: Option<BTreeMap<String, f64>>,
}

/// Reads the model's scores for `day`. A file for another day, a missing or non-finite alpha, or a spread
/// that doesn't cover exactly the scored names is refused, never filled in.
pub fn read_scores(path: &Path, day: &str) -> Result<Scores, Fault> {
    #[derive(Deserialize)]
    struct File {
        schema_version: String,
        trading_day: String,
        predicted_alpha: BTreeMap<String, f64>,
        predicted_alpha_std: Option<BTreeMap<String, f64>>,
    }
    let text = std::fs::read(path);
    let text = text.map_err(|e| Fault::Input(format!("the scores can't be read: {:?}", e.kind())))?;
    let file: File = serde_json::from_slice(&text)?;
    if file.schema_version != "arm_predictions.v1" {
        return Err(Fault::Input("the scores are not arm_predictions.v1".into()));
    }
    if file.trading_day != day {
        return Err(Fault::Input("the scores are for another day".into()));
    }
    if file.predicted_alpha.is_empty() || file.predicted_alpha.values().any(|a| !a.is_finite()) {
        return Err(Fault::Input(
            "the scores have no alphas, or one that isn't a number".into(),
        ));
    }
    if let Some(spread) = &file.predicted_alpha_std
        && (!spread.keys().eq(file.predicted_alpha.keys()) || spread.values().any(|s| !s.is_finite() || *s < 0.0))
    {
        return Err(Fault::Input("the spread doesn't cover exactly the scored names".into()));
    }
    Ok(Scores {
        alpha: file.predicted_alpha,
        spread: file.predicted_alpha_std,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_disk_passes_for_a_written_file_or_for_any_other_error() -> io::Result<()> {
        let full = File::options().write(true).open("/dev/full")?;
        let fault = put(full, b"x").map_err(|fault| fault.kind());
        assert_eq!(fault, Err(io::ErrorKind::StorageFull));
        Ok(())
    }
}
