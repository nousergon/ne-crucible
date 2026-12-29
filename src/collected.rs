//! Reads the price panel of a finished day from a local copy of ne-data's store.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::Deserialize;

use crate::{
    Fault,
    calendar::Date,
    company::{self, Fact, Split},
    features::Bar,
    recorded,
};

const PUBLICATIONS: &str = "panel/published";

/// A finished table and the local paths to its prices and, if published, its index list.
#[derive(Debug)]
pub struct Published {
    pub day: String,
    pub prices: PathBuf,
    pub members: Option<PathBuf>,
    /// Its splits and dividends.
    pub adjustments: PathBuf,
}

#[derive(Deserialize)]
struct Record {
    day: String,
    prices: PathBuf,
    adjustments: PathBuf,
    // An explicit null says there is no index list. An omitted field says nothing.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    members: Option<PathBuf>,
}

fn date(text: &str) -> Result<Date, Fault> {
    Date::parse(text).map_err(|_| Fault::Input("collected prices: invalid trading day".into()))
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
        relative(&record.adjustments)?;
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
        adjustments: resolve(record.adjustments)?,
        members: record.members.map(resolve).transpose()?,
    })
}

/// The listed names' price history, including the publication day. Raw nulls remain unknown (NaN).
pub fn bars(published: &Published) -> Result<Vec<Bar>, Fault> {
    let last = date(&published.day)?;
    let rows = recorded::panel_rows(&published.prices, Some("listed")).map_err(unreadable("prices"))?;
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

/// The splits of each stock.
fn splits(published: &Published) -> Result<BTreeMap<String, Vec<Split>>, Fault> {
    let mut all: BTreeMap<String, Vec<Split>> = BTreeMap::new();
    let rows = recorded::rows(&published.adjustments, &["ticker", "day", "kind", "state"], &["volume"]);
    for (words, volume) in rows.map_err(unreadable("adjustments"))? {
        let ([ticker, day, kind, state], [shares]) = (words.as_slice(), volume.as_slice()) else {
            return Err(Fault::Input("collected adjustments: five columns".into()));
        };
        if kind != "split" || state != "applied" {
            continue;
        }
        if !(shares.is_finite() && *shares > 0.0) {
            return Err(Fault::Input("collected adjustments: a split has no usable size".into()));
        }
        let split = Split {
            day: date(day)?,
            shares: *shares,
        };
        all.entry(ticker.clone()).or_default().push(split);
    }
    Ok(all)
}

/// The last entry until a day of what a stock had since when.
fn at<'a, T>(of: &'a BTreeMap<String, T>, day: &str) -> Option<(&'a String, &'a T)> {
    of.range(..=day.to_owned()).next_back()
}

/// Which company each ticker is a share of on a day, by the SEC's number. A fund has none.
fn numbers(store: &Path, day: &str) -> Result<BTreeMap<String, Option<u64>>, Fault> {
    #[derive(Deserialize)]
    struct Security {
        /// Each by the day since which it is so.
        tickers: BTreeMap<String, String>,
        companies: BTreeMap<String, u64>,
    }
    let path = inside(store, &store.join("securities.json"), false)?;
    let bytes = fs::read(path).map_err(io_fault("collected securities read"))?;
    let all: Vec<Security> = serde_json::from_slice(&bytes)
        .map_err(|_| Fault::Input("collected securities decode: serde_json::Error".into()))?;
    // Of two stocks that had a ticker, the later one has it.
    let mut by_ticker: BTreeMap<&String, (&String, Option<u64>)> = BTreeMap::new();
    for of in &all {
        let Some((since, ticker)) = at(&of.tickers, day) else {
            continue;
        };
        let had = by_ticker.get(ticker).map(|(since, _)| *since);
        if had == Some(since) {
            return Err(Fault::Input(
                "collected securities: two have one ticker since the same day".into(),
            ));
        }
        if had.is_none_or(|had| since > had) {
            let number = at(&of.companies, day).map(|(_, number)| *number);
            by_ticker.insert(ticker, (since, number));
        }
    }
    let numbers = by_ticker.into_iter();
    Ok(numbers.map(|(ticker, (_, number))| (ticker.clone(), number)).collect())
}

/// The numbers of a company's reports, or `None` if the store has nothing of it. Other filings, such as those about an
/// offering, say less checked things.
fn facts(store: &Path, number: u64) -> Result<Option<Vec<Fact>>, Fault> {
    let file = store.join(format!("filings/{number:010}.parquet"));
    if !file.try_exists().map_err(io_fault("collected filings lookup"))? {
        return Ok(None);
    }
    let file = inside(store, &file, false)?;
    let texts = ["concept", "unit", "start", "end", "filed", "accession", "form"];
    let mut facts = Vec::new();
    for (words, value) in recorded::rows(&file, &texts, &["value"]).map_err(unreadable("filings"))? {
        let (Ok([concept, unit, start, end, filed, accession, form]), [value]) =
            (<[String; 7]>::try_from(words), value.as_slice())
        else {
            return Err(Fault::Input("collected filings: eight columns".into()));
        };
        let report = form.strip_suffix("/A").unwrap_or(&form);
        if !matches!(report, "10-K" | "10-Q" | "10-KT" | "10-QT" | "10-K405") {
            continue;
        }
        if !company::reads(&concept) {
            continue;
        }
        if !value.is_finite() {
            return Err(Fault::Input("collected filings: a number isn't one".into()));
        }
        facts.push(Fact {
            concept,
            unit,
            start: (!start.is_empty()).then(|| date(&start)).transpose()?,
            end: date(&end)?,
            value: *value,
            filed: date(&filed)?,
            accession,
        });
    }
    Ok(Some(facts))
}

/// The company inputs of every listed stock at the end of the published day. A stock without filings, such as a fund,
/// isn't there.
pub fn companies(store: &Path, published: &Published) -> Result<BTreeMap<String, BTreeMap<&'static str, f64>>, Fault> {
    let store = store.canonicalize().map_err(io_fault("collected store resolution"))?;
    let on = date(&published.day)?;
    let (numbers, splits) = (numbers(&store, &published.day)?, splits(published)?);
    let mut all = BTreeMap::new();
    for bar in bars(published)?.into_iter().filter(|bar| bar.day == published.day) {
        let Some(number) = numbers.get(&bar.ticker).copied().flatten() else {
            continue;
        };
        let Some(facts) = facts(&store, number)? else {
            continue;
        };
        // The adjustments have the newest ticker on all days, as the prices do.
        let splits = splits.get(&bar.ticker).map_or(&[][..], Vec::as_slice);
        let figures = company::figures(&facts, on, bar.close, splits);
        all.insert(bar.ticker, figures);
    }
    Ok(all)
}

/// Without the reader's own words, which can hold a path.
fn unreadable(what: &'static str) -> impl FnOnce(Fault) -> Fault {
    move |fault| {
        let kind = match fault {
            Fault::File(_) => "io::Error",
            Fault::Parquet(_) => "ParquetError",
            Fault::Arrow(_) => "ArrowError",
            _ => "Input",
        };
        Fault::Input(format!("collected {what} read: {kind}"))
    }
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
    const ADJUSTMENTS: &str = "adjustments.parquet";

    struct Store(PathBuf);

    impl Store {
        fn new() -> Self {
            let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
            fs::create_dir_all(path.join(PUBLICATIONS)).unwrap();
            File::create(path.join(ADJUSTMENTS)).unwrap();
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
            self.record(
                number,
                json!({"day": day, "adjustments": ADJUSTMENTS, "prices": prices, "members": null}),
            );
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
            self.write(PRICES, columns);
        }

        fn write(&self, file: &str, columns: Vec<(&str, ArrayRef)>) {
            let (fields, arrays): (Vec<_>, Vec<_>) = columns
                .into_iter()
                .map(|(name, array)| (Field::new(name, array.data_type().clone(), true), array))
                .unzip();
            let batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays).unwrap();
            let mut writer =
                ArrowWriter::try_new(File::create(self.0.join(file)).unwrap(), batch.schema(), None).unwrap();
            writer.write(&batch).unwrap();
            writer.close().unwrap();
        }

        fn securities(&self, value: Value) {
            fs::write(self.0.join("securities.json"), value.to_string()).unwrap();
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
            json!({"day": DAY, "adjustments": ADJUSTMENTS, "prices": PRICES, "members": "index.json"}),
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
            json!({"day": DAY, "adjustments": ADJUSTMENTS, "prices": PRICES}),
            json!({"day": 9123456, "adjustments": ADJUSTMENTS, "prices": PRICES, "members": null}),
            json!({"day": "invalid-day", "adjustments": ADJUSTMENTS, "prices": PRICES, "members": null}),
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
                json!({"day": DAY, "adjustments": ADJUSTMENTS, "prices": bad, "members": null}),
                json!({"day": DAY, "adjustments": ADJUSTMENTS, "prices": PRICES, "members": bad}),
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

    /// A store with one stock whose company has 100 shares, earned 40 in its year and has an equity of 80.
    fn reported() -> Store {
        let store = Store::new();
        store.publish("00000001", DAY, PRICES);
        store.table(vec![Some(DAY)], vec![Some(NAME)], vec![Some(true)], 4.0, None);
        let words = |words: &[&str]| Arc::new(StringArray::from(words.to_vec())) as ArrayRef;
        let numbers = |numbers: &[f64]| Arc::new(Float64Array::from(numbers.to_vec())) as ArrayRef;
        store.write(
            ADJUSTMENTS,
            vec![
                ("ticker", words(&[NAME, NAME, NAME, UNLISTED])),
                ("day", words(&[DAY; 4])),
                ("kind", words(&["split", "dividend", "split", "split"])),
                ("state", words(&["applied", "applied", "withdrawn", "applied"])),
                ("volume", numbers(&[2.0, 3.0, 5.0, 7.0])),
            ],
        );
        fs::create_dir(store.0.join("filings")).unwrap();
        store.write(
            "filings/0000000007.parquet",
            vec![
                (
                    "concept",
                    words(&[
                        "us-gaap:NetIncomeLoss",
                        "us-gaap:StockholdersEquity",
                        "dei:EntityCommonStockSharesOutstanding",
                        "us-gaap:StockholdersEquity",
                        "us-gaap:Goodwill",
                        "us-gaap:Assets",
                    ]),
                ),
                ("unit", words(&["USD", "USD", "shares", "USD", "USD", "USD"])),
                (
                    "start",
                    Arc::new(StringArray::from(vec![
                        Some("2025-01-01"),
                        None,
                        None,
                        None,
                        None,
                        None,
                    ])),
                ),
                ("end", words(&["2025-12-31"; 6])),
                ("filed", words(&["2026-02-02"; 6])),
                ("accession", words(&["1", "1", "1", "2", "1", "1"])),
                // The last equity is of an offering, and nobody checked it.
                ("form", words(&["10-K", "10-K", "10-K/A", "S-1", "10-K", "10-K"])),
                ("value", numbers(&[40.0, 80.0, 100.0, 1.0, f64::NAN, 900.0])),
            ],
        );
        store.securities(json!([
            {"tickers": {"2025-01-01": "OLD", "2026-01-01": NAME}, "companies": {"2025-01-01": 7}},
            {"tickers": {"2020-01-01": NAME}, "companies": {"2020-01-01": 8}},
            {"tickers": {"2026-01-01": "FUND"}, "companies": {}},
        ]));
        store
    }

    #[test]
    fn figures_of_another_company_of_an_offering_or_in_shares_from_before_a_split() {
        let store = reported();
        let of = |store: &Store| companies(&store.0, &newest(&store.0, DAY).unwrap());
        let all = of(&store).unwrap();
        assert_eq!(all.keys().collect::<Vec<_>>(), [NAME]);
        let figures = &all[NAME];
        assert_eq!(figures["roe_ratio"], 0.5);
        // 3 for each of 200 shares, for a company that earns 40.
        assert_eq!(figures["pe_div30_ratio"], 0.5);
        // Who has a ticker or a company only since after the day.
        let later = json!([
            {"tickers": {"2025-01-01": NAME, "2026-02-12": "NEW"}, "companies": {"2025-01-01": 7, "2026-02-12": 9}},
            {"tickers": {"2025-01-01": "OTHER", "2026-02-12": NAME}, "companies": {"2025-01-01": 8}},
        ]);
        store.securities(later);
        assert_eq!(of(&store).unwrap()[NAME]["roe_ratio"], 0.5);
        for nobody in [
            // A fund has the ticker now.
            json!([
                {"tickers": {"2025-01-01": NAME}, "companies": {"2025-01-01": 7}},
                {"tickers": {"2026-01-01": NAME}, "companies": {}},
            ]),
            json!([{"tickers": {"2025-01-01": NAME}, "companies": {"2026-02-12": 7}}]),
            // The store has no filings of the company.
            json!([{"tickers": {"2026-01-01": NAME}, "companies": {"2026-01-01": 9}}]),
        ] {
            store.securities(nobody);
            assert!(of(&store).unwrap().is_empty());
        }
        let twice = json!({"tickers": {"2025-01-01": NAME}, "companies": {"2025-01-01": 7}});
        store.securities(json!([twice, twice]));
        assert!(of(&store).is_err());
    }

    #[test]
    fn unreadable_filings_are_a_fault_and_not_a_company_without_any() {
        let store = reported();
        fs::write(store.0.join("filings/0000000007.parquet"), "not parquet").unwrap();
        let fault = companies(&store.0, &newest(&store.0, DAY).unwrap())
            .unwrap_err()
            .to_string();
        assert_eq!(fault, "collected filings read: ParquetError");
    }
}
