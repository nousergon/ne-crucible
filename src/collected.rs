//! Reads the price panel of a finished day from a local copy of ne-data's store.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde::{Deserialize, de::DeserializeOwned};

use crate::{
    Fault,
    calendar::Date,
    company::{self, Fact, Split},
    features::{self, Bar},
    funds::{self, Paper},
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

#[derive(Deserialize)]
struct Security {
    /// Each by the day since which it is so.
    tickers: BTreeMap<String, String>,
    companies: BTreeMap<String, u64>,
    /// Such as `CUSIP 123456789`, with the day on which it was first seen.
    identifiers: BTreeMap<String, String>,
}

/// What a stock had on a day, and since when. Before the first day that we know of it had the first one.
fn at<'a, T>(of: &'a BTreeMap<String, T>, day: &str) -> Option<(&'a str, &'a T)> {
    let known = of.range(..=day.to_owned()).next_back();
    let known = known.map(|(since, what)| (since.as_str(), what));
    known.or_else(|| of.values().next().map(|what| ("", what)))
}

/// The stock that had each ticker on a day.
fn securities(store: &Path, day: &str) -> Result<BTreeMap<String, Security>, Fault> {
    let all: Vec<Security> = json(store, "securities.json", "securities")?;
    let mut by_ticker: BTreeMap<String, (String, Security)> = BTreeMap::new();
    for of in all {
        let Some((since, ticker)) = at(&of.tickers, day) else {
            continue;
        };
        let (since, ticker) = (since.to_owned(), ticker.clone());
        // It can have been another stock's before.
        if by_ticker.get(&ticker).is_none_or(|(had, _)| since > *had) {
            by_ticker.insert(ticker, (since, of));
        }
    }
    Ok(by_ticker.into_iter().map(|(ticker, (_, of))| (ticker, of)).collect())
}

fn json<T: DeserializeOwned>(store: &Path, name: &str, what: &str) -> Result<T, Fault> {
    let path = inside(store, &store.join(name), false)?;
    let bytes = fs::read(path).map_err(io_fault("collected file read"))?;
    serde_json::from_slice(&bytes).map_err(|_| Fault::Input(format!("collected {what} decode: serde_json::Error")))
}

/// The numbers of a company's reports. Other filings, such as those about an offering, say less checked things.
fn facts(store: &Path, number: u64) -> Result<Vec<Fact>, Fault> {
    let file = inside(store, &store.join(format!("filings/{number:010}.parquet")), false)?;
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
    Ok(facts)
}

/// The company inputs of every listed stock at the end of the published day. A stock without filings, such as a fund,
/// isn't there.
pub fn companies(store: &Path, published: &Published) -> Result<BTreeMap<String, BTreeMap<&'static str, f64>>, Fault> {
    let store = store.canonicalize().map_err(io_fault("collected store resolution"))?;
    let on = date(&published.day)?;
    let (securities, splits) = (securities(&store, &published.day)?, splits(published)?);
    let mut all = BTreeMap::new();
    for bar in bars(published)?.into_iter().filter(|bar| bar.day == published.day) {
        let company = securities.get(&bar.ticker);
        let Some((_, number)) = company.and_then(|of| at(&of.companies, &published.day)) else {
            continue;
        };
        if !store.join(format!("filings/{number:010}.parquet")).exists() {
            continue;
        }
        let splits = splits.get(&bar.ticker).map_or(&[][..], Vec::as_slice);
        all.insert(
            bar.ticker,
            company::figures(&facts(&store, *number)?, on, bar.close, splits),
        );
    }
    Ok(all)
}

/// How many funds raised and cut their holding of each stock over the newest quarter for which all reports are due.
pub fn funds(store: &Path, published: &Published) -> Result<BTreeMap<String, features::Funds>, Fault> {
    #[derive(Deserialize)]
    struct Collected {
        days: BTreeMap<String, Day>,
    }
    #[derive(Deserialize)]
    struct Day {
        #[serde(default)]
        failed: bool,
    }
    let store = store.canonicalize().map_err(io_fault("collected store resolution"))?;
    let on = date(&published.day)?;
    let collected: Collected = json(&store, "holdings.json", "holdings")?;
    let mut days = BTreeMap::new();
    for (day, state) in collected.days {
        days.insert(date(&day)?, state.failed);
    }
    let none = || Fault::Input("collected holdings: not all days of two quarters are there".into());
    let last = days.range(..=on).next_back().ok_or_else(none)?.0;
    let quarter = last.days_later(-funds::FILING_DAYS).newest_quarter_end();
    let before = quarter.quarter_end_before().ok_or_else(none)?;
    if days
        .first_key_value()
        .is_none_or(|(first, _)| *first > before.days_later(1))
    {
        return Err(none());
    }

    let mut stocks = BTreeMap::new();
    for (ticker, of) in securities(&store, &published.day)? {
        let cusips = of.identifiers.into_keys();
        stocks.extend(cusips.filter_map(|id| Some((id.strip_prefix("CUSIP ")?.to_owned(), ticker.clone()))));
    }
    let mut papers = Vec::new();
    for end in [before, quarter] {
        for (day, failed) in days.range(end.next()..=end.days_later(funds::FILING_DAYS)) {
            if *failed {
                return Err(none());
            }
            papers.extend(day_papers(&store, *day, &stocks)?);
        }
    }
    funds::counts(&papers, &quarter.to_string(), &before.to_string())
}

/// The reports of a day, as far as they are about these stocks, which are named by their CUSIPs.
fn day_papers(store: &Path, day: Date, stocks: &BTreeMap<String, String>) -> Result<Vec<Paper>, Fault> {
    let file = inside(store, &store.join(format!("holdings/{day}.parquet")), false)?;
    let texts = "holders accession amendment period filed cusip kind option";
    let texts: Vec<&str> = texts.split(' ').collect();
    let mut seen = BTreeSet::new();
    let mut papers = Vec::new();
    for (words, numbers) in recorded::rows(&file, &texts, &["amount", "accepted"]).map_err(unreadable("holdings"))? {
        let words = <[String; 8]>::try_from(words);
        let (Ok(words), [amount, accepted]) = (words, numbers.as_slice()) else {
            return Err(Fault::Input("collected holdings: ten columns".into()));
        };
        let [holders, accession, amendment, period, filed, cusip, kind, option] = words;
        let stock = stocks.get(&cusip);
        // A report without any of these stocks still replaces an earlier one of the same fund.
        if !seen.insert(accession.clone()) && stock.is_none() {
            continue;
        }
        if !(amount.is_finite() && accepted.is_finite()) {
            return Err(Fault::Input(
                "collected holdings: an amount or a time isn't a number".into(),
            ));
        }
        let said = |text: String| Some(text).filter(|text| !text.is_empty());
        papers.push(Paper {
            holders,
            accession,
            amendment: said(amendment),
            period,
            filed,
            // Thousandths of a second, which a float holds exactly.
            accepted: *accepted as i64,
            stock: stock.cloned().unwrap_or(cusip),
            kind,
            option: said(option),
            amount: *amount,
        });
    }
    Ok(papers)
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
        array::{
            ArrayRef, BooleanArray, Date32Array, Float64Array, ListBuilder, RecordBatch, StringArray,
            TimestampMillisecondArray, UInt64Builder,
        },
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
                    ]),
                ),
                ("unit", words(&["USD", "USD", "shares", "USD", "USD"])),
                (
                    "start",
                    Arc::new(StringArray::from(vec![Some("2025-01-01"), None, None, None, None])),
                ),
                ("end", words(&["2025-12-31"; 5])),
                ("filed", words(&["2026-02-02"; 5])),
                ("accession", words(&["1", "1", "1", "2", "1"])),
                // The last equity is of an offering, and nobody checked it.
                ("form", words(&["10-K", "10-K", "10-K/A", "S-1", "10-K"])),
                ("value", numbers(&[40.0, 80.0, 100.0, 1.0, f64::NAN])),
            ],
        );
        store.securities(json!([
            {"tickers": {"2025-01-01": "OLD", "2026-01-01": NAME}, "companies": {"2025-01-01": 7}, "identifiers": {}},
            {"tickers": {"2020-01-01": NAME}, "companies": {"2020-01-01": 8}, "identifiers": {}},
            {"tickers": {"2026-01-01": "FUND"}, "companies": {}, "identifiers": {}},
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
        // Who has a ticker only since after the day, and who had it before under another company.
        store.securities(json!([
            {"tickers": {"2025-01-01": NAME, "2026-02-12": "NEW"}, "companies": {"2025-01-01": 7, "2026-02-12": 9}, "identifiers": {}},
            {"tickers": {"2025-01-01": "OTHER", "2026-02-12": NAME}, "companies": {"2025-01-01": 8}, "identifiers": {}},
        ]));
        let then = of(&store).unwrap();
        assert_eq!(then.keys().collect::<Vec<_>>(), [NAME]);
        assert_eq!(then[NAME]["roe_ratio"], 0.5);
        // A company that ne-data has nothing of is absent, not empty.
        store.securities(json!([{"tickers": {"2026-01-01": NAME}, "companies": {"2026-01-01": 9}, "identifiers": {}}]));
        assert!(of(&store).unwrap().is_empty());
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

    /// Holders, report, amendment, quarter, CUSIP and shares.
    type Reported<'a> = (&'a [u64], &'a str, Option<&'a str>, &'a str, &'a str, f64);

    fn reports(store: &Store, day: &str, rows: &[Reported]) {
        let days = |text: &str| Date::parse(text).unwrap().since_1970().unwrap();
        let mut holders = ListBuilder::new(UInt64Builder::new());
        for row in rows {
            holders.append_value(row.0.iter().copied().map(Some));
        }
        let words = |pick: &dyn Fn(usize) -> Option<String>| {
            Arc::new((0..rows.len()).map(pick).collect::<StringArray>()) as ArrayRef
        };
        let quarters = rows.iter().map(|row| days(row.3));
        let filed = vec![days(day); rows.len()];
        let accepted = TimestampMillisecondArray::from(vec![i64::from(days(day)) * 86_400_000; rows.len()]);
        store.write(
            &format!("holdings/{day}.parquet"),
            vec![
                ("holders", Arc::new(holders.finish())),
                ("accession", words(&|i| Some(rows[i].1.to_owned()))),
                ("amendment", words(&|i| rows[i].2.map(str::to_owned))),
                ("period", Arc::new(Date32Array::from_iter_values(quarters))),
                ("filed", Arc::new(Date32Array::from(filed))),
                ("accepted", Arc::new(accepted.with_timezone("UTC"))),
                ("cusip", words(&|i| Some(rows[i].4.to_owned()))),
                ("kind", words(&|_| Some("SH".to_owned()))),
                ("option", words(&|_| None)),
                (
                    "amount",
                    Arc::new(Float64Array::from_iter_values(rows.iter().map(|row| row.5))),
                ),
            ],
        );
    }

    /// Two quarters. All reports of the newer one are due two weeks before the published day.
    fn held() -> Store {
        let store = reported();
        store.securities(json!([
            {"tickers": {"2026-01-01": NAME}, "companies": {},
                "identifiers": {"CUSIP 1": "2025-01-01", "SEDOL 1": "2025-01-01", "CUSIP 2": "2025-10-01"}},
            {"tickers": {"2020-01-01": NAME}, "companies": {}, "identifiers": {"CUSIP 3": "2020-01-01"}},
        ]));
        fs::create_dir(store.0.join("holdings")).unwrap();
        let (june, september) = ("2025-06-30", "2025-09-30");
        reports(
            &store,
            "2025-07-01",
            &[
                (&[1, 2], "a", None, june, "1", 10.0),
                (&[3], "b", None, june, "1", 10.0),
                (&[4], "c", None, june, "1", 10.0),
                (&[5], "d", None, june, "1", 10.0),
            ],
        );
        reports(
            &store,
            "2025-10-01",
            &[
                // Under the stock's new number.
                (&[1, 2], "e", None, september, "2", 11.0),
                (&[3], "f", None, september, "2", 9.0),
                (&[4], "g", None, september, "2", 11.0),
                // The stock that had the ticker before.
                (&[5], "h", None, september, "3", 11.0),
            ],
        );
        // Without the stock.
        reports(
            &store,
            "2025-11-14",
            &[(&[4], "i", Some("RESTATEMENT"), september, "9", 5.0)],
        );
        days(&store, "2025-07-01", false);
        store
    }

    fn days(store: &Store, first: &str, failed: bool) {
        let whole = json!({"reports": 1, "missing": []});
        let days = json!({first: whole, "2025-10-01": {"reports": 1, "missing": [], "failed": failed},
            "2025-11-14": whole, "2026-02-10": whole});
        fs::write(store.0.join("holdings.json"), json!({"days": days}).to_string()).unwrap();
    }

    #[test]
    fn a_fund_counts_for_a_stock_that_it_sold_or_by_another_number_as_a_new_one() {
        let store = held();
        let all = funds(&store.0, &newest(&store.0, DAY).unwrap()).unwrap();
        let Some(features::Funds::Counts { increasing, decreasing }) = all.get(NAME) else {
            panic!("nobody holds it: {all:?}");
        };
        assert_eq!((*increasing, *decreasing), (1.0, 1.0));
    }

    #[test]
    fn a_quarter_that_is_not_all_there_counts_as_one_in_which_funds_sold() {
        let store = held();
        let of = |store: &Store| funds(&store.0, &newest(&store.0, DAY).unwrap());
        for (first, failed) in [("2025-07-02", false), ("2025-07-01", true)] {
            days(&store, first, failed);
            assert!(of(&store).is_err());
        }
        days(&store, "2025-07-01", false);
        assert!(of(&store).is_ok());
        fs::remove_file(store.0.join("holdings/2025-11-14.parquet")).unwrap();
        assert!(of(&store).is_err());
    }
}
