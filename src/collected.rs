//! Reads the price panel of a finished day from a local copy of ne-data's store.

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;

use crate::{Fault, calendar::Date, features::Bar, recorded};

const PUBLICATIONS: &str = "panel/published";

/// A finished table and the local paths to its prices and, if published, its index list.
#[derive(Debug)]
pub struct Published {
    pub day: String,
    pub prices: PathBuf,
    pub members: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Record {
    day: String,
    prices: PathBuf,
    // An explicit null says there is no index list. An omitted field says nothing.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    members: Option<PathBuf>,
}

fn date(text: &str) -> Result<Date, Fault> {
    Date::parse(text)
        .ok()
        .filter(|date| date.to_string() == text)
        .ok_or_else(|| Fault::Input("collected prices: invalid trading day".into()))
}

fn io_fault(at: &str) -> impl FnOnce(io::Error) -> Fault + '_ {
    move |_| Fault::Input(format!("{at}: io::Error"))
}

fn relative(path: &Path) -> Result<(), Fault> {
    if path.components().any(|part| matches!(part, Component::Normal(_)))
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    {
        Ok(())
    } else {
        Err(Fault::Input(
            "collected publication: not a store-relative file path".into(),
        ))
    }
}

fn inside(store: &Path, path: &Path, directory: bool) -> Result<PathBuf, Fault> {
    let path = path.canonicalize().map_err(io_fault("collected path resolution"))?;
    if !path.starts_with(store) || path == store {
        return Err(Fault::Input(
            "collected path resolves outside its store directory".into(),
        ));
    }
    let kind = path.metadata().map_err(io_fault("collected path metadata"))?;
    let expected = if directory { kind.is_dir() } else { kind.is_file() };
    if !expected {
        return Err(Fault::Input("collected path has the wrong file type".into()));
    }
    Ok(path)
}

/// The highest-numbered publication of the requested day, not a table of a different day.
pub fn newest(store: &Path, day: &str) -> Result<Published, Fault> {
    let asked = date(day)?;
    let store = store.canonicalize().map_err(io_fault("collected store resolution"))?;
    let folder = inside(&store, &store.join(PUBLICATIONS), true)?;
    let mut numbers = BTreeSet::new();
    let (mut latest, mut found) = (None, None);
    for entry in fs::read_dir(folder).map_err(io_fault("collected publication directory"))? {
        let path = entry.map_err(io_fault("collected publication entry"))?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let number = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| stem.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|stem| stem.parse::<u64>().ok())
            .ok_or_else(|| Fault::Input("collected publication: invalid record number".into()))?;
        if !numbers.insert(number) {
            return Err(Fault::Input("collected publication: repeated record number".into()));
        }
        let path = inside(&store, &path, false)?;
        let bytes = fs::read(path).map_err(io_fault("collected publication read"))?;
        let record: Record = serde_json::from_slice(&bytes)
            .map_err(|_| Fault::Input("collected publication decode: serde_json::Error".into()))?;
        let on = date(&record.day)?;
        relative(&record.prices)?;
        if let Some(path) = &record.members {
            relative(path)?;
        }
        if latest.is_none_or(|(n, _)| number > n) {
            latest = Some((number, on));
        }
        if on == asked && found.as_ref().is_none_or(|(n, _)| number > *n) {
            found = Some((number, record));
        }
    }
    let (_, record) = found.ok_or_else(|| {
        let latest = latest.map_or_else(|| "no published day".into(), |(_, on)| format!("newest day is {on}"));
        Fault::Input(format!("no collected publication for {asked}; {latest}"))
    })?;
    let resolve = |path: PathBuf| inside(&store, &store.join(path), false);
    Ok(Published {
        day: record.day,
        prices: resolve(record.prices)?,
        members: record.members.map(resolve).transpose()?,
    })
}

/// The listed names' price history, including the publication day. Raw nulls remain unknown (NaN).
pub fn bars(published: &Published) -> Result<Vec<Bar>, Fault> {
    let last = date(&published.day)?;
    let rows = recorded::panel_rows(&published.prices, Some("listed")).map_err(|fault| {
        let kind = match fault {
            Fault::File(_) => "io::Error",
            Fault::Parquet(_) => "ParquetError",
            Fault::Arrow(_) => "ArrowError",
            _ => "Input",
        };
        Fault::Input(format!("collected prices read: {kind}"))
    })?;
    let mut found = false;
    let mut seen = BTreeSet::new();
    let mut bars = Vec::new();
    for (bar, listed) in rows {
        let on = date(&bar.day)?;
        if on > last || bar.ticker.trim().is_empty() {
            return Err(Fault::Input("collected prices: invalid row identity".into()));
        }
        if [bar.high, bar.low, bar.close, bar.volume]
            .iter()
            .any(|v| v.is_infinite())
        {
            return Err(Fault::Input("collected prices: infinite raw value".into()));
        }
        match listed {
            Some(1.0) => {
                if !seen.insert((on, bar.ticker.clone())) {
                    return Err(Fault::Input("collected prices: repeated listed row".into()));
                }
                bars.push(bar);
            }
            Some(0.0) => (),
            _ => return Err(Fault::Input("collected prices: invalid listed value".into())),
        }
        found |= on == last;
    }
    if !found {
        return Err(Fault::Input(format!("collected prices: no rows for {last}")));
    }
    Ok(bars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::{
        array::{ArrayRef, BooleanArray, Float64Array, RecordBatch, StringArray},
        datatypes::{Field, Schema},
    };
    use parquet::arrow::ArrowWriter;
    use serde_json::{Value, json};
    use std::{fs::File, sync::Arc};
    use uuid::Uuid;

    const DAY: &str = "2026-02-11";
    const PRIOR: &str = "2026-02-10";
    const OTHER: &str = "2026-02-12";
    const NAME: &str = "invented-symbol-1";
    const UNLISTED: &str = "invented-symbol-2";
    const PRICES: &str = "prices.parquet";

    struct Store(PathBuf);

    impl Store {
        fn new() -> Self {
            let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
            fs::create_dir_all(path.join(PUBLICATIONS)).unwrap();
            Self(path)
        }

        fn record(&self, number: &str, value: Value) {
            fs::write(
                self.0.join(PUBLICATIONS).join(format!("{number}.json")),
                value.to_string(),
            )
            .unwrap();
        }

        fn publish(&self, number: &str, day: &str, prices: &str) {
            self.record(number, json!({"day": day, "prices": prices, "members": null}));
        }

        fn table(
            &self,
            days: Vec<Option<&str>>,
            tickers: Vec<Option<&str>>,
            listed: Vec<Option<bool>>,
            high: f64,
            extra: Option<&str>,
        ) {
            let count = days.len();
            let strings = |strings| Arc::new(StringArray::from(strings)) as ArrayRef;
            let numbers = |value| Arc::new(Float64Array::from(vec![value; count])) as ArrayRef;
            let mut columns = vec![
                ("trading_day", strings(days)),
                ("ticker", strings(tickers)),
                ("high_raw", numbers(Some(high))),
                ("low_raw", numbers(Some(2.0))),
                ("close_raw", numbers(Some(3.0))),
                (
                    "volume_raw",
                    Arc::new(Float64Array::from_iter((0..count).map(|row| (row != 1).then_some(5.0)))) as ArrayRef,
                ),
                ("listed", Arc::new(BooleanArray::from(listed)) as ArrayRef),
            ];
            if let Some(extra) = extra {
                columns.push((extra, numbers(Some(10.0))));
            }
            let (fields, arrays): (Vec<_>, Vec<_>) = columns
                .into_iter()
                .map(|(name, array)| (Field::new(name, array.data_type().clone(), true), array))
                .unzip();
            let batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays).unwrap();
            let mut writer =
                ArrowWriter::try_new(File::create(self.0.join(PRICES)).unwrap(), batch.schema(), None).unwrap();
            writer.write(&batch).unwrap();
            writer.close().unwrap();
        }

        fn bars(&self) -> Result<Vec<Bar>, Fault> {
            bars(&newest(&self.0, DAY)?)
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_higher_publication_for_another_day_does_not_replace_the_requested_day() {
        let store = Store::new();
        store.record(
            "00000012",
            json!({"day": DAY, "prices": PRICES, "members": "index.json"}),
        );
        store.publish("00000002", DAY, "previous.parquet");
        store.publish("00000013", OTHER, "other.parquet");
        for file in [PRICES, "index.json"] {
            File::create(store.0.join(file)).unwrap();
        }
        let published = newest(&store.0, DAY).unwrap();
        let root = store.0.canonicalize().unwrap();
        assert_eq!(published.day, DAY);
        assert_eq!(published.prices, root.join(PRICES));
        assert_eq!(published.members, Some(root.join("index.json")));
        let fault = newest(&store.0, PRIOR).unwrap_err().to_string();
        assert!(fault.contains(PRIOR) && fault.contains(OTHER));
    }

    #[test]
    fn ambiguous_publication_numbers_cannot_select_a_table() {
        let store = Store::new();
        for number in ["1", "00000001"] {
            store.publish(number, DAY, PRICES);
        }
        assert!(
            newest(&store.0, DAY)
                .unwrap_err()
                .to_string()
                .contains("repeated record number")
        );
    }

    #[test]
    fn partial_or_malformed_publications_cannot_supersede_a_complete_one_or_echo_input() {
        let store = Store::new();
        store.publish("00000001", DAY, PRICES);
        for bad in [
            json!({"day": DAY, "prices": PRICES}),
            json!({"day": 9123456, "prices": PRICES, "members": null}),
            json!({"day": "invalid-day", "prices": PRICES, "members": null}),
        ] {
            store.record("00000002", bad);
            let fault = newest(&store.0, DAY).unwrap_err().to_string();
            assert!(fault.contains("decode") || fault.contains("invalid trading day"));
            assert!(!fault.contains("9123456") && !fault.contains("invalid-day"));
        }
    }

    #[test]
    fn publication_paths_must_name_relative_files_without_echoing_rejected_values() {
        let store = Store::new();
        let absolute = store.0.join("invented-file");
        for bad in [
            Path::new("panel/../invented-file"),
            absolute.as_path(),
            Path::new(""),
            Path::new("."),
        ] {
            for record in [
                json!({"day": DAY, "prices": bad, "members": null}),
                json!({"day": DAY, "prices": PRICES, "members": bad}),
            ] {
                store.record("00000001", record);
                let fault = newest(&store.0, DAY).unwrap_err().to_string();
                assert!(fault.contains("not a store-relative file path") && !fault.contains("invented-file"));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_take_publications_or_their_files_outside_the_store() {
        use std::os::unix::fs::symlink;

        let store = Store::new();
        let outside = Store::new();
        let published = store.0.join(PUBLICATIONS);
        let records = outside.0.join(PUBLICATIONS);
        let record = published.join("00000001.json");
        outside.publish("00000001", DAY, PRICES);
        fs::remove_dir(&published).unwrap();
        symlink(&records, &published).unwrap();
        let escaped = || assert!(newest(&store.0, DAY).unwrap_err().to_string().contains("outside"));
        escaped();
        fs::remove_file(&published).unwrap();
        fs::create_dir(&published).unwrap();
        symlink(records.join("00000001.json"), &record).unwrap();
        escaped();
        fs::remove_file(record).unwrap();
        store.publish("00000001", DAY, PRICES);
        File::create(outside.0.join(PRICES)).unwrap();
        symlink(outside.0.join(PRICES), store.0.join(PRICES)).unwrap();
        escaped();
    }

    #[test]
    fn unlisted_rows_do_not_enter_history_and_raw_nulls_stay_unknown() {
        let store = Store::new();
        store.publish("00000001", DAY, PRICES);
        store.table(
            vec![Some(PRIOR), Some(DAY), Some(DAY)],
            vec![Some(NAME), Some(NAME), Some(UNLISTED)],
            vec![Some(true), Some(true), Some(false)],
            4.0,
            None,
        );
        let bars = store.bars().unwrap();
        assert_eq!(bars.len(), 2);
        for (row, day) in bars.iter().zip([PRIOR, DAY]) {
            assert_eq!((row.day.as_str(), row.ticker.as_str()), (day, NAME));
            assert_eq!([row.high, row.low, row.close], [4.0, 2.0, 3.0]);
        }
        assert_eq!(bars[0].volume, 5.0);
        assert!(bars[1].volume.is_nan());
    }

    #[test]
    fn a_table_without_its_declared_last_day_is_not_a_finished_table() {
        let store = Store::new();
        store.publish("00000001", DAY, PRICES);
        store.table(vec![Some(PRIOR)], vec![Some(NAME)], vec![Some(true)], 4.0, None);
        let fault = store.bars().unwrap_err().to_string();
        assert!(fault.contains(DAY) && !fault.contains(PRICES));
        store.table(vec![Some(DAY)], vec![Some(NAME)], vec![Some(false)], 4.0, None);
        assert!(store.bars().unwrap().is_empty());
    }

    #[test]
    fn invalid_rows_cannot_count_as_day_coverage_or_enter_history() {
        let store = Store::new();
        store.publish("00000001", DAY, PRICES);
        for (day, ticker, listed, high) in [
            (Some(DAY), Some(NAME), None, 4.0),
            (None, Some(NAME), Some(true), 4.0),
            (Some("invalid-day"), Some(NAME), Some(true), 4.0),
            (Some(OTHER), Some(NAME), Some(true), 4.0),
            (Some(DAY), None, Some(true), 4.0),
            (Some(DAY), Some(NAME), Some(true), f64::INFINITY),
        ] {
            store.table(vec![day], vec![ticker], vec![listed], high, None);
            let fault = store.bars().unwrap_err().to_string();
            assert!(!fault.contains("no rows") && !fault.contains("invalid-day"));
        }
    }

    #[test]
    fn a_repeated_listed_row_cannot_bias_feature_windows() {
        let store = Store::new();
        store.publish("00000001", DAY, PRICES);
        store.table(vec![Some(DAY); 2], vec![Some(NAME); 2], vec![Some(true); 2], 4.0, None);
        assert!(store.bars().unwrap_err().to_string().contains("repeated listed row"));
    }

    #[test]
    fn an_ambiguous_column_or_unreadable_table_cannot_return_prices_or_leak_its_path() {
        let store = Store::new();
        store.publish("00000001", DAY, PRICES);
        for column in ["listed", "close_raw"] {
            store.table(vec![Some(DAY)], vec![Some(NAME)], vec![Some(true)], 4.0, Some(column));
            assert_eq!(store.bars().unwrap_err().to_string(), "collected prices read: Input");
        }
        fs::write(store.0.join(PRICES), "not parquet").unwrap();
        assert_eq!(
            store.bars().unwrap_err().to_string(),
            "collected prices read: ParquetError"
        );
    }
}
