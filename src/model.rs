//! The two files shared with the Python model: the features it reads and the scores it writes back.

use std::{collections::BTreeMap, fs::File, path::Path, sync::Arc};

use arrow::{
    array::{ArrayRef, Date32Array, Float64Array, StringArray},
    datatypes::{DataType, Field, Schema},
    record_batch::RecordBatch,
};
use parquet::{arrow::ArrowWriter, basic::Compression, file::properties::WriterProperties};
use serde::Deserialize;

use crate::{
    Fault,
    features::{Company, Features},
};

/// The features file's columns after `trading_day` and `ticker`, in order. `sector_raw` is text; every
/// other column is a number. The model reads columns by name, but the order is kept so the file matches
/// the one the engine this replaces wrote.
pub const COLUMNS: [&str; 51] = [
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
    "sector_earliest_snapshot_backfill_raw",
    "roe_ratio",
    "debt_to_equity_div2_ratio",
    "gross_margin_ratio",
    "current_ratio_div3_ratio",
    "pe_div30_ratio",
    "pb_div5_ratio",
    "fcf_yield_ratio",
    "revenue_growth_3y_ratio",
    "eps_growth_3y_ratio",
    "capex_growth_5y_ratio",
    "payout_ratio",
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

/// The one text column.
pub const SECTOR: &str = "sector_raw";

/// Days from 1970-01-01 to a `YYYY-MM-DD` day.
fn epoch_days(day: &str) -> Result<i32, Fault> {
    let bad = || Fault::Input(format!("{day} is not a day"));
    let mut parts = day.split('-').map(|p| p.parse::<i64>().map_err(|_| bad()));
    let (y, m, d) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(y), Some(m), Some(d), None) => (y?, m?, d?),
        _ => return Err(bad()),
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days_in_month = match m {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => 0,
    };
    if !(1900..=9999).contains(&y) || !(1..=days_in_month).contains(&d) {
        return Err(bad());
    }
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    i32::try_from(era * 146_097 + doe - 719_468).map_err(|_| bad())
}

/// Writes the day's features where the model reads them. A file already there is never replaced: a day's
/// files are written once, so a later run can't change what an earlier decision read.
pub fn write_features(path: &Path, features: &Features, companies: &BTreeMap<String, Company>) -> Result<(), Fault> {
    let rows = features.tickers.len();
    let mut fields = vec![
        Field::new("trading_day", DataType::Date32, false),
        Field::new("ticker", DataType::Utf8, false),
    ];
    let mut arrays: Vec<ArrayRef> = vec![
        Arc::new(Date32Array::from(vec![epoch_days(&features.day)?; rows])),
        Arc::new(StringArray::from(features.tickers.clone())),
    ];
    for name in COLUMNS {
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
        .map_err(|e| Fault::Input(format!("the features table can't be formed: {e}")))?;
    // Written beside the target first and linked in whole, so a failed write leaves nothing that blocks a retry,
    // and a file already at the target is still never replaced.
    let mut partial = path.as_os_str().to_owned();
    partial.push(format!(".partial-{}", std::process::id()));
    let partial = std::path::PathBuf::from(partial);
    // Only a partial file this call created is ever removed.
    let file = File::create_new(&partial)?;
    let written = (|| -> Result<(), Fault> {
        let properties = WriterProperties::builder().set_compression(Compression::SNAPPY).build();
        let mut writer = ArrowWriter::try_new(file, batch.schema(), Some(properties))?;
        writer.write(&batch)?;
        writer.close()?;
        std::fs::hard_link(&partial, path)?;
        Ok(())
    })();
    match (written, std::fs::remove_file(&partial)) {
        (Ok(()), removed) => Ok(removed?),
        (Err(fault), Ok(())) => Err(fault),
        (Err(fault), Err(left)) => Err(Fault::Input(format!(
            "{fault}; and the partial file {} is left behind: {left}",
            partial.display()
        ))),
    }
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
    let file: File = serde_json::from_slice(&std::fs::read(path)?)?;
    if file.schema_version != "arm_predictions.v1" {
        return Err(Fault::Input(format!(
            "the scores are {}, not arm_predictions.v1",
            file.schema_version
        )));
    }
    if file.trading_day != day {
        return Err(Fault::Input(format!(
            "the scores are for {}, not {day}",
            file.trading_day
        )));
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
    fn a_day_that_does_not_exist_written_as_another() {
        // February 30 or a year far out of range would otherwise land on some other day, or overflow.
        for day in [
            "2026-02-30",
            "2025-02-29",
            "2026-04-31",
            "99999999999999-01-01",
            "2026-13-01",
        ] {
            assert!(epoch_days(day).is_err(), "{day}");
        }
        assert!(epoch_days("2024-02-29").is_ok());
    }

    #[test]
    fn a_day_written_one_day_off() {
        assert_eq!(epoch_days("1970-01-01").unwrap(), 0);
        assert_eq!(epoch_days("2000-03-01").unwrap(), 11_017);
        assert_eq!(epoch_days("2026-12-23").unwrap(), 20_810);
    }
}
