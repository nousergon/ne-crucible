//! The files that go from one step to the next: a day's features and its scores.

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
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tracing::warn;
use uuid::Uuid;

use crate::{
    Fault,
    calendar::Date,
    collected::once,
    company,
    features::{Company, Features, MOVED, VOLUME},
};

/// The features file's columns after `trading_day` and `ticker`, in order. `sector_raw` is text; every
/// other column is a number. The model reads columns by name, but the order is kept so the file matches
/// the one the engine this replaces wrote.
const FRONT: [&str; 29] = [
    "close_raw",
    VOLUME,
    MOVED,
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
    let made = || {
        let batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays)?;
        let properties = WriterProperties::builder().set_compression(Compression::SNAPPY).build();
        let mut writer = ArrowWriter::try_new(Vec::new(), batch.schema(), Some(properties))?;
        writer.write(&batch)?;
        writer.into_inner()
    };
    save(
        path,
        &made().map_err(|_| Fault::Input("the features table can't be formed".into()))?,
    )
}

/// Written beside the target first and linked in whole, so a failed write leaves nothing that blocks a retry, and a file
/// already at the target is never replaced. Once it is there the call has done its work, whatever becomes of the partial one.
pub fn save(path: &Path, content: &[u8]) -> Result<(), Fault> {
    let mut partial = path.as_os_str().to_owned();
    // Whatever an interrupted run left behind has another name.
    partial.push(format!(".partial-{}", Uuid::new_v4()));
    let partial = std::path::PathBuf::from(partial);
    // Only a partial file this call created is ever removed.
    let unwritten = |fault: io::Error| Fault::Input(format!("a file can't be written: {:?}", fault.kind()));
    let file = File::create_new(&partial).map_err(unwritten)?;
    let written = put(file, content)
        .and_then(|()| std::fs::hard_link(&partial, path))
        .map_err(unwritten);
    match (written, std::fs::remove_file(&partial)) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(left)) => {
            warn!(kind = ?left.kind(), "a partial file is left behind beside a new one");
            Ok(())
        }
        (Err(fault), Ok(())) => Err(fault),
        (Err(fault), Err(left)) => Err(Fault::Input(format!(
            "{fault}; and a partial file beside it is left behind: {:?}",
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

impl Scores {
    pub(crate) fn check(&self) -> Result<(), Fault> {
        if self.alpha.is_empty()
            || self.alpha.keys().any(|name| name.trim().is_empty())
            || self.alpha.values().any(|a| !a.is_finite())
        {
            return Err(Fault::Input(
                "the scores have no alphas, or one without a name or a number".into(),
            ));
        }
        if let Some(spread) = &self.spread
            && (!spread.keys().eq(self.alpha.keys()) || spread.values().any(|s| !s.is_finite() || *s < 0.0))
        {
            return Err(Fault::Input("the spread doesn't cover exactly the scored names".into()));
        }
        Ok(())
    }
}

/// One number for each stock, and none twice.
#[derive(Serialize, Deserialize)]
struct Named(#[serde(deserialize_with = "once")] BTreeMap<String, f64>);

/// A file of scores as this program writes it. It has these fields and no other, so nothing in it is passed over.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Written {
    schema_version: String,
    trading_day: String,
    predicted_alpha: Named,
    /// Null if the model gives none. Serde lets an `Option` be left out unless it is told how to read it.
    #[serde(deserialize_with = "Option::deserialize")]
    predicted_alpha_std: Option<Named>,
    /// The recipe that they are from.
    recipe: String,
}

const SCHEMA: &str = "arm_predictions.v1";

/// Writes the scores for `day`, and never over others. `read_scores` reads them too.
pub fn write_scores(path: &Path, day: &str, scores: Scores, recipe: &str) -> Result<(), Fault> {
    scores.check()?;
    let written = Written {
        schema_version: SCHEMA.into(),
        trading_day: day.into(),
        predicted_alpha: Named(scores.alpha),
        predicted_alpha_std: scores.spread.map(Named),
        recipe: recipe.into(),
    };
    save(path, &serde_json::to_vec(&written)?)
}

/// Reads an object. Serde would also take a list of the right values, and then nobody has said which is which.
fn named<T: DeserializeOwned>(text: &[u8]) -> Result<T, Fault> {
    if !text.trim_ascii_start().starts_with(b"{") {
        return Err(Fault::Input("the scores have no names for what they say".into()));
    }
    Ok(serde_json::from_slice(text)?)
}

/// Reads what `write_scores` wrote for `day`, but only if it is from this recipe.
pub fn read_scores_by(recipe: &str, path: &Path, day: &str) -> Result<Scores, Fault> {
    let text =
        std::fs::read(path).map_err(|fault| Fault::Input(format!("the scores can't be read: {:?}", fault.kind())))?;
    let written: Option<Written> = named(&text).ok();
    let of = written.ok_or_else(|| Fault::Input("the scores are none that this program writes".into()))?;
    if of.schema_version != SCHEMA || of.trading_day != day || of.recipe != recipe {
        return Err(Fault::Input(
            "the scores are of another day or from another recipe".into(),
        ));
    }
    let scores = Scores {
        alpha: of.predicted_alpha.0,
        spread: of.predicted_alpha_std.map(|named| named.0),
    };
    scores.check()?;
    Ok(scores)
}

/// Reads the scores for `day` that the engine this replaces wrote, which have more fields. A file for another day, a missing
/// or non-finite alpha, a spread that doesn't cover exactly the scored names, or a name that is there twice is refused, never filled in.
pub fn read_scores(path: &Path, day: &str) -> Result<Scores, Fault> {
    #[derive(Deserialize)]
    struct File {
        schema_version: String,
        trading_day: String,
        predicted_alpha: Named,
        predicted_alpha_std: Option<Named>,
    }
    let text = std::fs::read(path)?;
    let file: File = named(&text)?;
    if file.schema_version != SCHEMA {
        return Err(Fault::Input("the scores are not arm_predictions.v1".into()));
    }
    if file.trading_day != day {
        return Err(Fault::Input("the scores are for another day".into()));
    }
    let scores = Scores {
        alpha: file.predicted_alpha.0,
        spread: file.predicted_alpha_std.map(|named| named.0),
    };
    scores.check()?;
    Ok(scores)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_says_a_thing_twice_or_one_that_nobody_reads_passes_for_scores() {
        let file = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let read = |text: &str| {
            std::fs::write(&file, text).unwrap();
            read_scores_by("one", &file, "2026-03-02").map_err(|fault| fault.to_string())
        };
        let with = |alpha: &str, more: &str| {
            format!(
                r#"{{"schema_version":"{SCHEMA}","trading_day":"2026-03-02","predicted_alpha":{alpha},"predicted_alpha_std":null,"recipe":"one"{more}}}"#
            )
        };
        let right = with(r#"{"A":1.0,"B":2.0}"#, "");
        assert!(read(&right).is_ok());
        // Each of the fields has to be there.
        for field in [
            "schema_version",
            "trading_day",
            "predicted_alpha",
            "predicted_alpha_std",
            "recipe",
        ] {
            let mut less: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&right).unwrap();
            assert!(less.remove(field).is_some());
            assert!(read(&serde_json::to_string(&less).unwrap()).is_err(), "{field}");
        }
        for (alpha, more) in [
            (r#"{"A":1.0,"A":2.0}"#, ""),
            (r#"{"A":1.0," ":2.0}"#, ""),
            (r#"["A",1.0]"#, ""),
            (r#"{"A":1.0}"#, r#","recipe":"one""#),
            (r#"{"A":1.0}"#, r#","more":{"slot":"one","slot":"two"}"#),
        ] {
            assert!(read(&with(alpha, more)).is_err(), "{alpha} {more}");
        }
        // The other engine's reader is no less strict about it.
        assert!(read(&with(r#"{"A":1.0,"A":2.0}"#, "")).is_err() && read_scores(&file, "2026-03-02").is_err());
        assert!(read(&right).is_ok() && read_scores(&file, "2026-03-02").is_ok());
        // The right values in the right order.
        assert!(read(&format!(r#"["{SCHEMA}","2026-03-02",{{"A":1.0}},null,"one"]"#)).is_err());
        std::fs::write(&file, format!(r#"["{SCHEMA}","2026-03-02",{{"A":1.0}},null]"#)).unwrap();
        assert!(read_scores(&file, "2026-03-02").is_err());
        let fault = read(&with(r#"{"A":"secret"}"#, "")).unwrap_err();
        assert!(!fault.contains("secret"), "{fault}");
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn scores_that_nobody_can_use_are_written_or_ones_of_another_recipe_are_read() {
        let folder = std::env::temp_dir().join(Uuid::new_v4().to_string());
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("scores");
        let scores = |alpha: f64, spread: &str| Scores {
            alpha: BTreeMap::from([("A".into(), alpha)]),
            spread: Some(BTreeMap::from([(spread.into(), 0.5)])),
        };
        assert!(write_scores(&file, "2026-03-02", scores(f64::INFINITY, "A"), "one").is_err());
        assert!(write_scores(&file, "2026-03-02", scores(1.0, "B"), "one").is_err());
        assert!(!file.exists());
        write_scores(&file, "2026-03-02", scores(0.1, "A"), "one").unwrap();
        assert_eq!(read_scores_by("one", &file, "2026-03-02").unwrap(), scores(0.1, "A"));
        assert!(read_scores_by("another", &file, "2026-03-02").is_err());
        assert!(read_scores_by("one", &file, "2026-03-03").is_err());
        // A second time is one time too many, and leaves nothing beside the first.
        assert!(write_scores(&file, "2026-03-02", scores(0.2, "A"), "one").is_err());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        assert_eq!(read_scores(&file, "2026-03-02").unwrap(), scores(0.1, "A"));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn what_an_interrupted_run_left_blocks_a_later_one_with_its_process_id() {
        let folder = std::env::temp_dir().join(Uuid::new_v4().to_string());
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("scores");
        // This run is the later one, and the earlier one had the same process id and broke off while it wrote.
        let left = folder.join(format!("scores.partial-{}", std::process::id()));
        std::fs::write(&left, "half").unwrap();
        save(&file, b"whole").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"whole");
        // Another run may still be writing it.
        assert_eq!(std::fs::read(&left).unwrap(), b"half");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_full_disk_passes_for_a_written_file_or_for_any_other_error() -> io::Result<()> {
        let full = File::options().write(true).open("/dev/full")?;
        let fault = put(full, b"x").map_err(|fault| fault.kind());
        assert_eq!(fault, Err(io::ErrorKind::StorageFull));
        Ok(())
    }
}
