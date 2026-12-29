//! Reads a day's prices from a local copy of ne-data's store: its published record and the table it names.
//! The next change, reading the feature builder's inputs from that store, calls `newest` and `bars`.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;

use crate::{Fault, features::Bar, recorded};

/// A published table: the day it ends on and its files, resolved from the store's root.
#[derive(Debug, Clone, PartialEq)]
pub struct Published {
    pub day: String,
    pub prices: PathBuf,
    pub members: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Record {
    day: String,
    prices: String,
    members: Option<String>,
}

/// A path from the store's root, refused if it is absolute or climbs out with `..`.
fn inside(store: &Path, what: &str, path: &str) -> Result<PathBuf, Fault> {
    let path = Path::new(path);
    if path.is_absolute() || path.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err(Fault::Input(format!(
            "the published {what} path is not inside the store"
        )));
    }
    Ok(store.join(path))
}

/// The highest-numbered published record whose day is `day`.
pub fn newest(store: &Path, day: &str) -> Result<Published, Fault> {
    let folder = store.join("panel").join("published");
    let mut records = Vec::new();
    match fs::read_dir(&folder) {
        Ok(entries) => {
            for entry in entries {
                let path = entry?.path();
                if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                    continue;
                }
                let Some(number) = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .and_then(|stem| stem.parse::<u64>().ok())
                else {
                    continue;
                };
                let record: Record = serde_json::from_slice(&fs::read(&path)?)?;
                records.push((number, record));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    records.sort_by_key(|(number, _)| *number);
    let newest_day = records
        .iter()
        .map(|(_, record)| record.day.as_str())
        .max()
        .unwrap_or("none")
        .to_owned();
    let Some((_, record)) = records.into_iter().rev().find(|(_, record)| record.day == day) else {
        return Err(Fault::Input(format!(
            "there is no published record for {day}; the newest day is {newest_day}"
        )));
    };
    let prices = inside(store, "prices", &record.prices)?;
    let members = record
        .members
        .as_deref()
        .map(|path| inside(store, "members", path))
        .transpose()?;
    Ok(Published {
        day: record.day,
        prices,
        members,
    })
}

/// The rows of the published table with `listed` true, as the feature builder's bars.
pub fn bars(published: &Published) -> Result<Vec<Bar>, Fault> {
    let mut bars = Vec::new();
    let mut has_day = false;
    for (words, values) in recorded::rows(
        &published.prices,
        &["trading_day", "ticker"],
        &["high_raw", "low_raw", "close_raw", "volume_raw", "listed"],
    )? {
        let ([on, ticker], [high, low, close, volume, listed]) = (
            <[String; 2]>::try_from(words).map_err(|_| Fault::Input("two text columns".into()))?,
            <[f64; 5]>::try_from(values).map_err(|_| Fault::Input("five number columns".into()))?,
        );
        if on.is_empty() || ticker.is_empty() {
            return Err(Fault::Input(
                "the prices table has a row with a missing trading_day or ticker".into(),
            ));
        }
        if on == published.day {
            has_day = true;
        }
        let listed = if listed == 1.0 {
            true
        } else if listed == 0.0 {
            false
        } else {
            return Err(Fault::Input(
                "the prices table has a row with an unknown listed value".into(),
            ));
        };
        if listed {
            bars.push(Bar {
                day: on,
                ticker,
                high,
                low,
                close,
                volume,
            });
        }
    }
    if !has_day {
        return Err(Fault::Input(format!(
            "the prices table has no row on {}",
            published.day
        )));
    }
    Ok(bars)
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File},
        path::Path,
        sync::Arc,
    };

    use arrow::{
        array::{ArrayRef, BooleanArray, Float64Array, StringArray},
        datatypes::{DataType, Field, Schema},
        record_batch::RecordBatch,
    };
    use parquet::{arrow::ArrowWriter, basic::Compression, file::properties::WriterProperties};
    use uuid::Uuid;

    use super::*;

    fn store(name: &str) -> PathBuf {
        let store = std::env::temp_dir().join(format!("ne-crucible-{}-{name}-{}", std::process::id(), Uuid::new_v4()));
        fs::create_dir_all(store.join("panel").join("published")).unwrap();
        store
    }

    fn publish(store: &Path, number: u32, day: &str, prices: &str, members: Option<&str>) {
        let record = serde_json::json!({
            "day": day,
            "prices": prices,
            "members": members,
        });
        let path = store.join("panel").join("published").join(format!("{number:08}.json"));
        fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
    }

    fn write_prices(path: &Path, rows: &[(&str, &str, f64, f64, f64, f64, bool)]) {
        let fields = vec![
            Field::new("trading_day", DataType::Utf8, false),
            Field::new("ticker", DataType::Utf8, false),
            Field::new("high_raw", DataType::Float64, true),
            Field::new("low_raw", DataType::Float64, true),
            Field::new("close_raw", DataType::Float64, true),
            Field::new("volume_raw", DataType::Float64, true),
            Field::new("listed", DataType::Boolean, false),
        ];
        let arrays: Vec<ArrayRef> = vec![
            Arc::new(StringArray::from(rows.iter().map(|row| row.0).collect::<Vec<_>>())),
            Arc::new(StringArray::from(rows.iter().map(|row| row.1).collect::<Vec<_>>())),
            Arc::new(Float64Array::from(rows.iter().map(|row| row.2).collect::<Vec<_>>())),
            Arc::new(Float64Array::from(rows.iter().map(|row| row.3).collect::<Vec<_>>())),
            Arc::new(Float64Array::from(rows.iter().map(|row| row.4).collect::<Vec<_>>())),
            Arc::new(Float64Array::from(rows.iter().map(|row| row.5).collect::<Vec<_>>())),
            Arc::new(BooleanArray::from(rows.iter().map(|row| row.6).collect::<Vec<_>>())),
        ];
        write_batch(path, fields, arrays);
    }

    fn write_batch(path: &Path, fields: Vec<Field>, arrays: Vec<ArrayRef>) {
        let batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = File::create(path).unwrap();
        let properties = WriterProperties::builder().set_compression(Compression::SNAPPY).build();
        let mut writer = ArrowWriter::try_new(file, batch.schema(), Some(properties)).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
    }

    #[test]
    fn two_records_of_one_day_take_the_higher_number() {
        let store = store("higher");
        publish(&store, 1, "2025-01-02", "old.parquet", None);
        publish(&store, 2, "2025-01-02", "new.parquet", Some("members.json"));
        publish(&store, 3, "2025-01-03", "later.parquet", None);
        let published = newest(&store, "2025-01-02").unwrap();
        assert_eq!(published.day, "2025-01-02");
        assert_eq!(published.prices, store.join("new.parquet"));
        assert_eq!(published.members, Some(store.join("members.json")));
        fs::remove_dir_all(&store).unwrap();
    }

    #[test]
    fn a_day_without_a_record_names_the_newest_day() {
        let store = store("missing");
        publish(&store, 1, "2025-01-02", "prices.parquet", None);
        publish(&store, 2, "2025-01-03", "prices.parquet", None);
        let error = newest(&store, "2025-01-01").unwrap_err().to_string();
        assert!(error.contains("2025-01-01"), "{error}");
        assert!(error.contains("2025-01-03"), "{error}");
        fs::remove_dir_all(&store).unwrap();
    }

    #[test]
    fn a_store_without_published_records_is_a_fault_not_an_io_error() {
        let store = std::env::temp_dir().join(format!(
            "ne-crucible-{}-no-published-{}",
            std::process::id(),
            Uuid::new_v4()
        ));
        fs::create_dir_all(&store).unwrap();
        let error = newest(&store, "2025-01-02").unwrap_err().to_string();
        assert!(error.contains("2025-01-02"), "{error}");
        assert!(error.contains("none"), "{error}");
        fs::remove_dir_all(&store).unwrap();
    }

    #[test]
    fn a_listed_false_row_is_not_returned() {
        let store = store("listed");
        let day = "2025-01-02";
        publish(&store, 1, day, "prices.parquet", None);
        write_prices(
            &store.join("prices.parquet"),
            &[
                (day, "AAA", 11.0, 9.0, 10.0, 1000.0, true),
                (day, "BBB", 21.0, 19.0, 20.0, 2000.0, false),
            ],
        );
        let published = newest(&store, day).unwrap();
        let bars = bars(&published).unwrap();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].ticker, "AAA");
        assert_eq!(bars[0].day, day);
        assert_eq!(
            (bars[0].high, bars[0].low, bars[0].close, bars[0].volume),
            (11.0, 9.0, 10.0, 1000.0)
        );
        fs::remove_dir_all(&store).unwrap();
    }

    #[test]
    fn a_row_with_an_unknown_listed_value_is_a_fault() {
        let store = store("unknown-listed");
        let day = "2025-01-02";
        publish(&store, 1, day, "prices.parquet", None);
        let fields = vec![
            Field::new("trading_day", DataType::Utf8, false),
            Field::new("ticker", DataType::Utf8, false),
            Field::new("high_raw", DataType::Float64, true),
            Field::new("low_raw", DataType::Float64, true),
            Field::new("close_raw", DataType::Float64, true),
            Field::new("volume_raw", DataType::Float64, true),
            Field::new("listed", DataType::Float64, true),
        ];
        let arrays: Vec<ArrayRef> = vec![
            Arc::new(StringArray::from(vec![day])),
            Arc::new(StringArray::from(vec!["AAA"])),
            Arc::new(Float64Array::from(vec![11.0])),
            Arc::new(Float64Array::from(vec![9.0])),
            Arc::new(Float64Array::from(vec![10.0])),
            Arc::new(Float64Array::from(vec![1000.0])),
            Arc::new(Float64Array::from(vec![None::<f64>])),
        ];
        write_batch(&store.join("prices.parquet"), fields, arrays);
        let published = newest(&store, day).unwrap();
        assert!(bars(&published).is_err());
        fs::remove_dir_all(&store).unwrap();
    }

    #[test]
    fn a_row_without_a_ticker_is_a_fault() {
        let store = store("missing-ticker");
        let day = "2025-01-02";
        publish(&store, 1, day, "prices.parquet", None);
        let fields = vec![
            Field::new("trading_day", DataType::Utf8, false),
            Field::new("ticker", DataType::Utf8, true),
            Field::new("high_raw", DataType::Float64, true),
            Field::new("low_raw", DataType::Float64, true),
            Field::new("close_raw", DataType::Float64, true),
            Field::new("volume_raw", DataType::Float64, true),
            Field::new("listed", DataType::Float64, true),
        ];
        let arrays: Vec<ArrayRef> = vec![
            Arc::new(StringArray::from(vec![day])),
            Arc::new(StringArray::from(vec![None::<&str>])),
            Arc::new(Float64Array::from(vec![11.0])),
            Arc::new(Float64Array::from(vec![9.0])),
            Arc::new(Float64Array::from(vec![10.0])),
            Arc::new(Float64Array::from(vec![1000.0])),
            Arc::new(Float64Array::from(vec![1.0])),
        ];
        write_batch(&store.join("prices.parquet"), fields, arrays);
        let published = newest(&store, day).unwrap();
        assert!(bars(&published).is_err());
        fs::remove_dir_all(&store).unwrap();
    }

    #[test]
    fn a_path_with_parent_directories_is_a_fault() {
        let store = store("path");
        publish(&store, 1, "2025-01-02", "panel/../prices.parquet", None);
        let error = newest(&store, "2025-01-02").unwrap_err().to_string();
        assert!(!error.contains("panel"), "{error}");
        assert!(!error.contains("prices.parquet"), "{error}");
        fs::remove_dir_all(&store).unwrap();
    }

    #[test]
    fn a_table_without_the_day_is_a_fault() {
        let store = store("wrong-day");
        let day = "2025-01-02";
        publish(&store, 1, day, "prices.parquet", None);
        write_prices(
            &store.join("prices.parquet"),
            &[("2025-01-01", "AAA", 11.0, 9.0, 10.0, 1000.0, true)],
        );
        let published = newest(&store, day).unwrap();
        assert!(bars(&published).is_err());
        fs::remove_dir_all(&store).unwrap();
    }
}
