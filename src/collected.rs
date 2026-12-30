//! Reads a finished day's price panel and index members from a local copy of ne-data's store.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fmt, fs, io,
    marker::PhantomData,
    path::{Component, Path, PathBuf},
};

use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, Error, MapAccess, Visitor},
};

use crate::{
    Fault,
    calendar::Date,
    company::{self, Fact, Split},
    features::{self, Bar, Company},
    funds::{self, Paper},
    orders::is_price,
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

/// A file or a folder of the store, by its name in there.
fn inside(store: &Path, name: impl AsRef<Path>, directory: bool) -> Result<PathBuf, Fault> {
    // Whoever calls may have written the store's own path in any way.
    let store = store.canonicalize().map_err(io_fault("collected store resolution"))?;
    let path = store
        .join(name)
        .canonicalize()
        .map_err(io_fault("collected path resolution"))?;
    if !path.starts_with(&store) || path == store {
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
    let folder = inside(store, PUBLICATIONS, true)?;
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
        let path = inside(store, &path, false)?;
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
    let resolve = |path: PathBuf| inside(store, path, false);
    Ok(Published {
        day: record.day,
        prices: resolve(record.prices)?,
        adjustments: resolve(record.adjustments)?,
        members: record.members.map(resolve).transpose()?,
    })
}

/// The listed names' price history, including the publication day. A null, a price that isn't above 0 and a volume below 0 are unknown (NaN), and so
/// are all prices of a day whose low is above its high.
pub fn bars(published: &Published) -> Result<Vec<Bar>, Fault> {
    let last = date(&published.day)?;
    let rows = recorded::panel_rows(&published.prices, Some("listed")).map_err(unreadable("prices"))?;
    let mut found = false;
    let mut seen = BTreeSet::new();
    let mut bars = Vec::new();
    for (mut bar, listed) in rows {
        let on = date(&bar.day)?;
        if on > last || bar.ticker.trim().is_empty() {
            return Err(Fault::Input("collected prices: invalid row identity".into()));
        }
        // A vendor gives 0 for a money fund or a stock without a trade. One such value may not stop the whole day.
        for price in [&mut bar.high, &mut bar.low, &mut bar.close] {
            if !is_price(*price) {
                *price = f64::NAN;
            }
        }
        // Nobody knows which of the two is wrong, or whether the close is right.
        if bar.low > bar.high {
            [bar.high, bar.low, bar.close] = [f64::NAN; 3];
        }
        if !(bar.volume.is_finite() && bar.volume >= 0.0) {
            bar.volume = f64::NAN;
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

/// A symbol's membership in one index as published by ne-data.
#[derive(Debug)]
struct Member {
    symbol: String,
    index: String,
    sector: Option<String>,
}

// Struct variants accept JSON objects, not positional arrays.
#[derive(Deserialize)]
#[serde(untagged)]
enum MemberFile {
    Object { members: Vec<MemberRow> },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MemberRow {
    Object {
        symbol: String,
        index: String,
        sector: Option<String>,
    },
}

/// Reads the published index list in symbol and index order.
fn members(published: &Published) -> Result<Vec<Member>, Fault> {
    let path = published
        .members
        .as_ref()
        .ok_or_else(|| Fault::Input("collected members: no published index list".into()))?;
    let bytes = fs::read(path).map_err(io_fault("collected members read"))?;
    let MemberFile::Object { members: rows } = serde_json::from_slice(&bytes)
        .map_err(|_| Fault::Input("collected members decode: serde_json::Error".into()))?;
    if rows.is_empty() {
        return Err(Fault::Input("collected members: empty index list".into()));
    }
    let mut members = Vec::with_capacity(rows.len());
    for MemberRow::Object { symbol, index, sector } in rows {
        let blank = |text: &String| text.trim().is_empty();
        if blank(&symbol) || blank(&index) {
            return Err(Fault::Input("collected members: invalid row identity".into()));
        }
        let sector = sector.filter(|sector| !blank(sector));
        members.push(Member { symbol, index, sector });
    }
    members.sort_unstable_by(|a, b| (&a.symbol, &a.index).cmp(&(&b.symbol, &b.index)));
    if members
        .windows(2)
        .any(|pair| pair[0].symbol == pair[1].symbol && pair[0].index == pair[1].index)
    {
        return Err(Fault::Input("collected members: repeated symbol in one index".into()));
    }
    Ok(members)
}

/// Each member once, with its sector. One that two lists name differently isn't known.
fn companies(members: &[Member]) -> BTreeMap<String, Company> {
    let mut sectors: BTreeMap<&String, BTreeSet<&String>> = BTreeMap::new();
    for member in members {
        sectors.entry(&member.symbol).or_default().extend(&member.sector);
    }
    let company = |(symbol, sectors): (&String, BTreeSet<&String>)| {
        let sector = sectors.first().filter(|_| sectors.len() == 1);
        let company = Company {
            sector: sector.map(|sector| (*sector).clone()),
            ..Company::default()
        };
        (symbol.clone(), company)
    };
    sectors.into_iter().map(company).collect()
}

/// The rows of a file: first the texts that may not be blank, then those that may be empty. That and the numbers are looked
/// at in every row, also in those that nobody uses, because a file with a gap is a broken one.
fn whole(
    file: &Path,
    what: &'static str,
    texts: &[&str],
    may_be_empty: &[&str],
    numbers: &[&str],
) -> Result<Vec<recorded::Cells>, Fault> {
    let all = [texts, may_be_empty].concat();
    let rows = recorded::rows(file, &all, numbers).map_err(unreadable(what))?;
    if rows.iter().any(|(words, values)| gap(words, texts.len(), values)) {
        return Err(Fault::Input(format!("collected {what}: a row with a gap")));
    }
    Ok(rows)
}

fn gap(words: &[String], required: usize, numbers: &[f64]) -> bool {
    words
        .iter()
        .enumerate()
        .any(|(at, word)| (at < required || !word.is_empty()) && blank(word))
        || !numbers.iter().all(|number| number.is_finite())
}

fn blank(word: &str) -> bool {
    word.trim().is_empty()
}

/// A split, a spin-off or a dividend that is in the prices.
struct Adjusted {
    ticker: String,
    day: Date,
    split: bool,
    /// So many shares one became.
    shares: f64,
    /// What it made of a price of 1.
    price: f64,
}

fn adjusted(published: &Published) -> Result<Vec<Adjusted>, Fault> {
    let wrong = || Fault::Input("collected adjustments: a row that can't be".into());
    let mut all = Vec::new();
    let mut seen = BTreeSet::new();
    let texts = ["ticker", "day", "kind", "state"];
    let rows = whole(&published.adjustments, "adjustments", &texts, &[], &["price", "volume"])?;
    for (words, numbers) in rows {
        let (Ok([ticker, day, kind, state]), [price, volume]) = (<[String; 4]>::try_from(words), numbers.as_slice())
        else {
            return Err(wrong());
        };
        let day = date(&day)?;
        let split = match (kind.as_str(), state.as_str()) {
            ("split", "applied") if *price > 0.0 && *volume > 0.0 => true,
            ("dividend", "applied") if *price > 0.0 && *price <= 1.0 && *volume == 1.0 => false,
            ("split" | "dividend", "unseen" | "withdrawn") => continue,
            _ => return Err(wrong()),
        };
        // The vendor's volumes don't show every change of the number. A stock isn't worth more for it, so a higher price
        // means fewer shares.
        let shares = match split {
            true => volume.min(1.0 / price),
            false => 1.0,
        };
        if !seen.insert((ticker.clone(), day, split)) {
            return Err(Fault::Input(
                "collected adjustments: a stock splits or pays twice in a day".into(),
            ));
        }
        all.push(Adjusted {
            ticker,
            day,
            split,
            shares,
            price: *price,
        });
    }
    Ok(all)
}

/// The splits of each stock.
fn splits(published: &Published) -> Result<BTreeMap<String, Vec<Split>>, Fault> {
    let mut all: BTreeMap<String, Vec<Split>> = BTreeMap::new();
    for row in adjusted(published)?.into_iter().filter(|row| row.split) {
        let split = Split {
            day: row.day,
            shares: row.shares,
        };
        all.entry(row.ticker).or_default().push(split);
    }
    Ok(all)
}

/// One became `to / from` shares.
#[derive(Deserialize)]
#[serde(untagged)]
enum Announced {
    Object { from: f64, to: f64 },
}

#[derive(Deserialize)]
struct Days(#[serde(deserialize_with = "once")] BTreeMap<Date, Announced>);

/// The splits that the vendor has named, also those of the next two weeks.
#[derive(Deserialize)]
#[serde(untagged)]
enum List {
    Object {
        /// The last day on which it was asked.
        through: Option<Date>,
        #[serde(deserialize_with = "once")]
        by_symbol: BTreeMap<String, Days>,
    },
}

/// Puts prices from before `day` into shares of that day, for what splits over night. A broker does the same with a holding
/// before the session. The volume stays, because the vendor also writes a spin-off this way. It is false if the list is too
/// old to say what splits, and then nothing is changed. ne-data keeps only the newest list, so for a day that is over this
/// knows it as it is now.
pub fn in_shares_of(store: &Path, day: Date, bars: &mut [Bar]) -> Result<bool, Fault> {
    let List::Object { through, by_symbol } = json(store, "splits.json", "splits")?;
    let mut today = BTreeMap::new();
    for (ticker, Days(days)) in &by_symbol {
        for (on, Announced::Object { from, to }) in days {
            let shares = to / from;
            if !(is_price(*from) && is_price(*to) && is_price(shares)) {
                return Err(Fault::Input("collected splits: one that can't be".into()));
            }
            if *on == day {
                today.insert(ticker, shares);
            }
        }
    }
    // ne-data says so itself when its list is older than that.
    if through.is_none_or(|asked| asked < day.days_later(-5)) {
        return Ok(false);
    }
    for bar in bars {
        if let Some(shares) = today.get(&bar.ticker) {
            for price in [&mut bar.high, &mut bar.low, &mut bar.close] {
                *price /= shares;
            }
        }
    }
    Ok(true)
}

/// What a share of the session before is on the day.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Night {
    /// So many shares.
    pub shares: f64,
    /// What a split or a spin-off made of a price of 1.
    pub split: f64,
    /// What a dividend then made of it.
    pub dividend: f64,
}

impl Night {
    /// Nothing happened.
    pub const QUIET: Self = Self {
        shares: 1.0,
        split: 1.0,
        dividend: 1.0,
    };

    /// The part of a holding's worth that went to who held it, as money or as shares of another company.
    pub fn paid(&self) -> f64 {
        (1.0 - self.shares * self.split * self.dividend).max(0.0)
    }
}

/// What happened to each stock in the night before `day`. A list of that day says it, so nobody knew all of it before.
pub fn over_night(published: &Published, day: Date) -> Result<BTreeMap<String, Night>, Fault> {
    let mut all = BTreeMap::new();
    for row in adjusted(published)?.into_iter().filter(|row| row.day == day) {
        let night = all.entry(row.ticker).or_insert(Night::QUIET);
        if row.split {
            (night.shares, night.split) = (row.shares, row.price);
        } else {
            night.dividend = row.price;
        }
    }
    Ok(all)
}

/// JSON lets a key be there twice, and then nobody knows which one is right.
pub(crate) fn once<'de, D, K, T>(from: D) -> Result<BTreeMap<K, T>, D::Error>
where
    D: Deserializer<'de>,
    K: Deserialize<'de> + Ord,
    T: Deserialize<'de>,
{
    struct Keys<K, T>(PhantomData<(K, T)>);
    impl<'de, K: Deserialize<'de> + Ord, T: Deserialize<'de>> Visitor<'de> for Keys<K, T> {
        type Value = BTreeMap<K, T>;

        fn expecting(&self, to: &mut fmt::Formatter) -> fmt::Result {
            to.write_str("each key once")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Self::Value, A::Error> {
            let mut all = BTreeMap::new();
            while let Some((key, value)) = from.next_entry()? {
                if all.insert(key, value).is_some() {
                    return Err(A::Error::custom("a key is there twice"));
                }
            }
            Ok(all)
        }
    }
    from.deserialize_map(Keys(PhantomData))
}

/// The last entry until a day of what a stock had since when.
fn at<T>(of: &BTreeMap<Date, T>, day: Date) -> Option<(&Date, &T)> {
    of.range(..=day).next_back()
}

#[derive(Deserialize)]
struct Security {
    /// Each by the day since which it is so.
    #[serde(deserialize_with = "once")]
    tickers: BTreeMap<Date, String>,
    #[serde(deserialize_with = "once")]
    companies: BTreeMap<Date, u64>,
    /// Such as `CUSIP 123456789`, with the day on which it was first seen.
    #[serde(deserialize_with = "once")]
    identifiers: BTreeMap<String, Date>,
}

/// The stock that has each ticker on a day.
fn by_ticker(all: &[Security], day: Date) -> Result<BTreeMap<&String, &Security>, Fault> {
    // Each ticker's stocks, by the day since which they have it.
    let mut by_ticker: BTreeMap<&String, BTreeMap<&Date, &Security>> = BTreeMap::new();
    for of in all {
        let Some((since, ticker)) = at(&of.tickers, day) else {
            continue;
        };
        if by_ticker.entry(ticker).or_default().insert(since, of).is_some() {
            return Err(Fault::Input(
                "collected securities: two have one ticker since the same day".into(),
            ));
        }
    }
    // The last one has it now.
    let last = |(ticker, stocks): (_, BTreeMap<_, _>)| Some((ticker, stocks.into_values().last()?));
    Ok(by_ticker.into_iter().filter_map(last).collect())
}

/// The ticker on a day for each CUSIP that its stock has had. One number of two stocks, whatever they are called now, is a
/// fault, because the holdings of one would count for the other.
fn by_cusip(all: &[Security], day: Date) -> Result<BTreeMap<&str, &String>, Fault> {
    let mut seen = BTreeSet::new();
    let mut ids = all.iter().flat_map(|of| of.identifiers.keys());
    if !ids.all(|id| seen.insert(id)) {
        return Err(Fault::Input("collected securities: two have one identifier".into()));
    }
    let mut cusips = BTreeMap::new();
    for (ticker, of) in by_ticker(all, day)? {
        let ids = of.identifiers.keys().filter_map(|id| id.strip_prefix("CUSIP "));
        cusips.extend(ids.map(|cusip| (cusip, ticker)));
    }
    Ok(cusips)
}

fn register(store: &Path) -> Result<Vec<Security>, Fault> {
    json(store, "securities.json", "securities")
}

fn json<T: DeserializeOwned>(store: &Path, name: &str, what: &str) -> Result<T, Fault> {
    let path = inside(store, name, false)?;
    let bytes = fs::read(path).map_err(io_fault("collected file read"))?;
    serde_json::from_slice(&bytes).map_err(|_| Fault::Input(format!("collected {what} decode: serde_json::Error")))
}

/// The names of all files with the numbers of a company. They are listed, so that a folder or a file that can't be read
/// isn't taken for a company without filings.
fn filings(store: &Path) -> Result<BTreeSet<OsString>, Fault> {
    let folder = inside(store, "filings", true)?;
    let files = fs::read_dir(folder).map_err(io_fault("collected filings folder"))?;
    let names = files.map(|file| file.map(|file| file.file_name()));
    names
        .collect::<Result<_, _>>()
        .map_err(io_fault("collected filings folder"))
}

/// The numbers of a company's reports. Other filings, such as those about an offering, say less checked things.
fn facts(store: &Path, file: &str) -> Result<Vec<Fact>, Fault> {
    let file = inside(store, Path::new("filings").join(file), false)?;
    let texts = ["concept", "unit", "end", "filed", "accession", "form", "start"];
    recorded::batches(&file, &texts, &["value"], |batch, facts| {
        let (Ok([concept, unit, end, filed, accession, form, start]), [values]) =
            (<[_; 7]>::try_from(batch.words), batch.values.as_slice())
        else {
            return Err(Fault::Input("collected filings: eight columns".into()));
        };
        let required = |word: &str| !blank(word);
        let day = |word: &str| date(word).ok();
        let concept = concept.map(|word| required(word).then(|| (word, company::reads(word))));
        let unit = unit.map(|word| required(word).then_some(word));
        let end = end.map(day);
        let filed = filed.map(day);
        let accession = accession.map(|word| required(word).then_some(word));
        let form = form.map(|word| {
            required(word).then(|| {
                let report = word.strip_suffix("/A").unwrap_or(word);
                matches!(report, "10-K" | "10-Q" | "10-KT" | "10-QT" | "10-K405")
            })
        });
        // A balance has no start. A blank but nonempty start is not a day.
        let start = start.map(|word: &str| if word.is_empty() { Some(None) } else { day(word).map(Some) });
        for row in 0..batch.len {
            let value = recorded::number(values, row);
            let (Some((concept, read)), Some(unit), Some(end), Some(filed), Some(accession), Some(report), Some(start)) =
                (concept(row), unit(row), end(row), filed(row), accession(row), form(row), start(row))
            else {
                return Err(Fault::Input("collected filings: a row with a gap or an invalid day".into()));
            };
            if !value.is_finite() {
                return Err(Fault::Input("collected filings: a row with a gap".into()));
            }
            if report && read {
                facts.push(Fact {
                    concept: concept.to_owned(),
                    unit: unit.to_owned(),
                    start,
                    end,
                    value,
                    filed,
                    accession: accession.to_owned(),
                });
            }
        }
        Ok(())
    })
    .map_err(unreadable("filings"))
}

/// The company inputs at the end of the published day of each stock in `bars`. A stock without filings isn't there.
/// `bars` are those of index members: ne-data's register has each of them, but not the funds and other symbols on the list.
fn figures(
    store: &Path,
    published: &Published,
    bars: &[Bar],
) -> Result<BTreeMap<String, BTreeMap<&'static str, f64>>, Fault> {
    let on = date(&published.day)?;
    let register = register(store)?;
    let (securities, splits, filings) = (by_ticker(&register, on)?, splits(published)?, filings(store)?);
    let mut all = BTreeMap::new();
    for bar in bars.iter().filter(|bar| bar.day == published.day) {
        // Of one that isn't in the register nobody knows the company.
        let company = securities.get(&bar.ticker).and_then(|of| at(&of.companies, on));
        let Some((_, number)) = company else {
            continue;
        };
        let file = format!("{number:010}.parquet");
        if !filings.contains(OsStr::new(&file)) {
            continue;
        }
        let facts = facts(store, &file)?;
        // The adjustments have the newest ticker on all days, as the prices do.
        let splits = splits.get(&bar.ticker).map_or(&[][..], Vec::as_slice);
        let figures = company::figures(&facts, on, bar.close, splits);
        // Nothing was filed by that day, or nothing that says anything.
        if figures.values().any(|figure| !figure.is_nan()) {
            all.insert(bar.ticker.clone(), figures);
        }
    }
    Ok(all)
}

/// How many funds raised and cut their holding of each stock over the newest quarter for which all reports are due.
fn funds(store: &Path, published: &Published) -> Result<BTreeMap<String, features::Funds>, Fault> {
    #[derive(Deserialize)]
    struct Collected {
        #[serde(deserialize_with = "once")]
        days: BTreeMap<Date, Day>,
        since: Date,
    }
    // As above, it accepts no positional array.
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Day {
        Listed {
            reports: usize,
            #[serde(default)]
            failed: bool,
        },
    }
    let on = date(&published.day)?;
    let Collected { days, since } = json(store, "holdings.json", "holdings")?;
    let none = || Fault::Input("collected holdings: not all days of two quarters are there".into());
    let quarter = funds::newest(on)?;
    let before = quarter.quarter_end_before().ok_or_else(none)?;

    let register = register(store)?;
    let stocks = by_cusip(&register, on)?;
    let mut papers = Vec::new();
    let mut seen = BTreeSet::new();
    for end in [before, quarter] {
        let last = funds::due(end)?;
        if since > end.next() || !days.keys().next_back().is_some_and(|newest| *newest >= last) {
            return Err(none());
        }
        for day in (1..=last.days_since(end)).map(|after| end.days_later(after)) {
            match days.get(&day) {
                Some(Day::Listed { reports, failed: false }) => {
                    let (of_day, mut accessions) = day_papers(store, day, &stocks)?;
                    // The file is the one that ne-data counted, and it repeats no other day's reports.
                    if accessions.len() != *reports || !seen.is_disjoint(&accessions) {
                        return Err(none());
                    }
                    papers.extend(of_day);
                    seen.append(&mut accessions);
                }
                Some(_) => return Err(none()),
                // Between the first and the newest day, ne-data has each one that has a list at the SEC, loaded or not.
                None => (),
            }
        }
    }
    funds::counts(&papers, &quarter.to_string(), &before.to_string())
}

/// The reports of a day, as far as they are about these stocks, which are named by their CUSIPs, and what all are called.
fn day_papers(
    store: &Path,
    listed: Date,
    stocks: &BTreeMap<&str, &String>,
) -> Result<(Vec<Paper>, BTreeSet<String>), Fault> {
    let file = inside(store, format!("holdings/{listed}.parquet"), false)?;
    let texts = ["holders", "accession", "period", "filed", "cusip", "kind"];
    let mut seen = BTreeSet::new();
    let mut papers = Vec::new();
    for (words, numbers) in whole(
        &file,
        "holdings",
        &texts,
        &["amendment", "option"],
        &["amount", "accepted"],
    )? {
        let (Ok(words), [amount, accepted]) = (<[String; 8]>::try_from(words), numbers.as_slice()) else {
            return Err(Fault::Input("collected holdings: ten columns".into()));
        };
        let [holders, accession, period, filed, cusip, kind, amendment, option] = words;
        // The SEC's list of a day can have reports of the days before.
        if date(&period)? > listed || date(&filed)? > listed {
            return Err(Fault::Input("collected holdings: a report of a later day".into()));
        }
        if *amount < 0.0 {
            return Err(Fault::Input("collected holdings: an amount below 0".into()));
        }
        // A list is written as JSON has it.
        let holders = serde_json::from_str(&holders)
            .ok()
            .filter(|all: &Vec<u64>| !all.is_empty());
        let holders = holders.ok_or_else(|| Fault::Input("collected holdings: a holder that can't be".into()))?;
        let stock = stocks.get(cusip.as_str());
        // A report without any of these stocks still replaces an earlier one of the same fund.
        if !seen.insert(accession.clone()) && stock.is_none() {
            continue;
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
            stock: stock.map(|ticker| (*ticker).clone()),
            kind,
            option: said(option),
            amount: *amount,
        });
    }
    Ok((papers, seen))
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

/// What the features of a published day are built from.
pub struct Day {
    pub bars: Vec<Bar>,
    pub companies: BTreeMap<String, Company>,
}

/// The stocks that are in an index on the day, each with its past. The store has the prices of others too, and the
/// features compare each stock with all of them, so any other would change them all. A stock lacks only what isn't
/// known of itself. If most stocks lack the same, it is a fault.
pub fn day(store: &Path, day: &str) -> Result<Day, Fault> {
    let published = newest(store, day)?;
    let mut companies = companies(&members(&published)?);
    let mut bars = bars(&published)?;
    // One without a price at the end of the day has no features of it. Its past would still be in the market's mean.
    let ends = bars.iter().filter(|bar| bar.day == day && is_price(bar.close));
    let priced: BTreeSet<String> = ends.map(|bar| bar.ticker.clone()).collect();
    bars.retain(|bar| companies.contains_key(&bar.ticker) && priced.contains(&bar.ticker));
    let (mut figures, mut funds) = (figures(store, &published, &bars)?, funds(store, &published)?);
    for (ticker, company) in &mut companies {
        company.values = figures.remove(ticker).unwrap_or_default();
        company.funds = funds.remove(ticker).unwrap_or_default();
    }
    let priced = bars.iter().filter(|bar| bar.day == day);
    let priced: Vec<&Company> = priced.filter_map(|bar| companies.get(&bar.ticker)).collect();
    let count = |there: fn(&Company) -> bool| (priced.iter().filter(|of| there(of)).count(), priced.len());
    let held = |of: &Company| matches!(of.funds, features::Funds::Counts { increasing, .. } if !increasing.is_nan());
    let known = [
        ("price", (priced.len(), companies.len())),
        ("sector", count(|of| of.sector.is_some())),
        ("filing", count(|of| !of.values.is_empty())),
        ("holder", count(held)),
    ];
    if let Some((what, _)) = known.iter().find(|(_, (there, all))| there * 2 < *all) {
        return Err(Fault::Input(format!("collected day: most stocks have no {what}")));
    }
    for company in companies.values_mut() {
        // The sectors are those of the day itself.
        company.values.insert(company::SECTOR_AGE, 0.0);
    }
    Ok(Day { bars, companies })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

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
    const MEMBERS: &str = "index.json";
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

        fn member_file(&self, contents: &str) -> Published {
            fs::write(self.0.join(MEMBERS), contents).unwrap();
            File::create(self.0.join(PRICES)).unwrap();
            self.record(
                "00000001",
                json!({"day": DAY, "adjustments": ADJUSTMENTS, "prices": PRICES, "members": MEMBERS}),
            );
            newest(&self.0, DAY).unwrap()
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

        /// Of company 7. An empty text is no text.
        fn reports(&self, rows: &[([&str; 7], f64)]) {
            let column = |at: usize| {
                let words = rows
                    .iter()
                    .map(|(words, _)| Some(words[at]).filter(|word| !word.is_empty()));
                (TEXTS[at], Arc::new(words.collect::<StringArray>()) as ArrayRef)
            };
            let values = Float64Array::from_iter_values(rows.iter().map(|(_, value)| *value));
            let values = ("value", Arc::new(values) as ArrayRef);
            self.write(
                "filings/0000000007.parquet",
                (0..7).map(column).chain([values]).collect(),
            );
        }

        fn securities(&self, mut value: Value) {
            for of in value.as_array_mut().unwrap() {
                let of = of.as_object_mut().unwrap();
                of.entry("identifiers").or_insert(json!({}));
            }
            fs::write(self.0.join("securities.json"), value.to_string()).unwrap();
        }

        fn figures(&self) -> Result<BTreeMap<String, BTreeMap<&'static str, f64>>, Fault> {
            figures(&self.0, &newest(&self.0, DAY)?, &self.bars()?)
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
            json!({"day": DAY, "adjustments": ADJUSTMENTS, "prices": PRICES, "members": MEMBERS}),
        );
        store.publish("00000002", DAY, "previous.parquet");
        store.publish("00000013", OTHER, "other.parquet");
        for file in [PRICES, MEMBERS] {
            File::create(store.0.join(file)).unwrap();
        }
        let published = newest(&store.0, DAY).unwrap();
        let root = store.0.canonicalize().unwrap();
        assert_eq!(published.day, DAY);
        assert_eq!(published.prices, root.join(PRICES));
        assert_eq!(published.members, Some(root.join(MEMBERS)));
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
    fn memberships_in_two_indexes_are_kept_and_unknown_sectors_stay_unknown() {
        let store = Store::new();
        let published = store.member_file(
            &json!({"as_of": DAY, "members": [
                {"symbol": UNLISTED, "index": "index-a", "sector": null, "ids": []},
                {"symbol": NAME, "index": "index-b", "sector": "Industrials", "ids": []},
                {"symbol": NAME, "index": "index-a", "sector": "Industrials", "weight": 0.12,
                 "ids": ["CUSIP invented-1", "SEDOL invented-2", "invented CUSIP ignored", "CUSIP invented-3"]}
            ]})
            .to_string(),
        );
        let members = members(&published).unwrap();
        assert_eq!(
            members
                .iter()
                .map(|m| (m.symbol.as_str(), m.index.as_str()))
                .collect::<Vec<_>>(),
            [(NAME, "index-a"), (NAME, "index-b"), (UNLISTED, "index-a")]
        );
        let companies = companies(&members);
        assert_eq!(companies.len(), 2);
        assert_eq!(companies[NAME].sector.as_deref(), Some("Industrials"));
        assert_eq!(companies[UNLISTED].sector, None);
        for company in companies.values() {
            assert!(company.values.is_empty());
            assert!(
                matches!(company.funds, crate::features::Funds::Counts { increasing, decreasing }
                if increasing.is_nan() && decreasing.is_nan())
            );
        }
    }

    #[test]
    fn an_absent_or_unreadable_member_file_cannot_return_an_empty_index_or_echo_its_path() {
        let store = Store::new();
        let mut published = store.member_file("{}");
        fs::remove_file(published.members.as_ref().unwrap()).unwrap();
        assert_eq!(
            members(&published).unwrap_err().to_string(),
            "collected members read: io::Error"
        );
        published.members = None;
        assert_eq!(
            members(&published).unwrap_err().to_string(),
            "collected members: no published index list"
        );
    }

    #[test]
    fn missing_empty_or_malformed_members_cannot_be_used_as_an_index() {
        let store = Store::new();
        for contents in [
            "{}",
            "{",
            r#"{"members":[{"symbol":"invented","index":"a","sector":42}]}"#,
            r#"{"members":[{"symbol":"invented"}]}"#,
            r#"[[{"symbol":"invented","index":"a","ids":[]}]]"#,
            r#"{"members":[["invented","a",null,[]]]}"#,
        ] {
            let published = store.member_file(contents);
            assert_eq!(
                members(&published).unwrap_err().to_string(),
                "collected members decode: serde_json::Error"
            );
        }
        let published = store.member_file(r#"{"members":[]}"#);
        assert_eq!(
            members(&published).unwrap_err().to_string(),
            "collected members: empty index list"
        );
    }

    #[test]
    fn a_blank_member_identity_cannot_enter_the_index() {
        let store = Store::new();
        for (symbol, index) in [(" ", "index-a"), (NAME, "")] {
            let row = json!({"symbol": symbol, "index": index, "ids": []});
            let published = store.member_file(&json!({"members": [row]}).to_string());
            assert_eq!(
                members(&published).unwrap_err().to_string(),
                "collected members: invalid row identity"
            );
        }
    }

    #[test]
    fn a_repeated_symbol_in_one_index_cannot_enter_the_index_twice() {
        let store = Store::new();
        let row = json!({"symbol": NAME, "index": "index-a", "ids": []});
        let published = store.member_file(&json!({"members": [row, row]}).to_string());
        assert_eq!(
            members(&published).unwrap_err().to_string(),
            "collected members: repeated symbol in one index"
        );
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
        for (day, ticker, listed) in [
            (Some(DAY), Some(NAME), None),
            (None, Some(NAME), Some(true)),
            (Some("invalid-day"), Some(NAME), Some(true)),
            (Some(OTHER), Some(NAME), Some(true)),
            (Some(DAY), None, Some(true)),
        ] {
            store.table(vec![day], vec![ticker], vec![listed], 4.0, None);
            let fault = store.bars().unwrap_err().to_string();
            assert!(!fault.contains("no rows") && !fault.contains("invalid-day"));
        }
    }

    #[test]
    fn a_price_of_0_or_a_low_above_the_high_enters_history_or_stops_the_day() {
        let store = Store::new();
        store.publish("00000001", DAY, PRICES);
        let of = |numbers: [f64; 4]| {
            let text = |word: &str| Arc::new(StringArray::from(vec![word])) as ArrayRef;
            let names = ["high_raw", "low_raw", "close_raw", "volume_raw"].into_iter();
            let numbers = names.zip(numbers.map(|number| Arc::new(Float64Array::from(vec![number])) as ArrayRef));
            let listed = Arc::new(BooleanArray::from(vec![true])) as ArrayRef;
            let columns = [("trading_day", text(DAY)), ("ticker", text(NAME)), ("listed", listed)];
            store.write(PRICES, columns.into_iter().chain(numbers).collect());
            let bars = store.bars().unwrap();
            let [bar] = bars.as_slice() else { panic!("one row") };
            [bar.high, bar.low, bar.close, bar.volume]
        };
        // Nobody may have traded it.
        assert_eq!(of([4.0, 2.0, 3.0, 0.0]), [4.0, 2.0, 3.0, 0.0]);
        let [prices @ .., volume] = of([2.0, 4.0, 3.0, 5.0]);
        assert!(prices.iter().all(|price| price.is_nan()) && volume == 5.0);
        let bad = [(0, 0.0), (1, 0.0), (2, 0.0), (0, -1.0), (1, -1.0), (2, -1.0), (3, -1.0)];
        for (column, bad) in bad.into_iter().chain((0..4).map(|column| (column, f64::INFINITY))) {
            let mut numbers = [4.0, 2.0, 3.0, 5.0];
            numbers[column] = bad;
            for (place, (read, given)) in of(numbers).into_iter().zip(numbers).enumerate() {
                assert!(
                    if place == column { read.is_nan() } else { read == given },
                    "{numbers:?}"
                );
            }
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
    const TEXTS: [&str; 7] = ["concept", "unit", "start", "end", "filed", "accession", "form"];
    const END: &str = "2025-12-31";
    const FILED: &str = "2026-02-02";
    /// The first is income, the second equity. The last two aren't used: an equity that is of an offering, so that nobody
    /// checked it, and a number that no figure needs.
    const REPORTS: [([&str; 7], f64); 6] = [
        (
            ["us-gaap:NetIncomeLoss", "USD", "2025-01-01", END, FILED, "1", "10-K"],
            40.0,
        ),
        (["us-gaap:StockholdersEquity", "USD", "", END, FILED, "1", "10-K"], 80.0),
        (
            [
                "dei:EntityCommonStockSharesOutstanding",
                "shares",
                "",
                END,
                FILED,
                "1",
                "10-K/A",
            ],
            100.0,
        ),
        (["us-gaap:Assets", "USD", "", END, FILED, "1", "10-K"], 900.0),
        (["us-gaap:StockholdersEquity", "USD", "", END, FILED, "2", "S-1"], 1.0),
        (["us-gaap:Goodwill", "USD", "", END, FILED, "1", "10-K"], 5.0),
    ];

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
                ("price", numbers(&[0.5, 0.25, 0.2, 1.0 / 7.0])),
                ("volume", numbers(&[2.0, 1.0, 5.0, 7.0])),
            ],
        );
        fs::create_dir(store.0.join("filings")).unwrap();
        store.reports(&REPORTS);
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
        let all = store.figures().unwrap();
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
        assert_eq!(store.figures().unwrap()[NAME]["roe_ratio"], 0.5);
        for nobody in [
            // A fund has the ticker now.
            json!([
                {"tickers": {"2025-01-01": NAME}, "companies": {"2025-01-01": 7}},
                {"tickers": {"2026-01-01": NAME}, "companies": {}},
            ]),
            json!([{"tickers": {"2025-01-01": NAME}, "companies": {"2026-02-12": 7}}]),
            // The store has no filings of the company.
            json!([{"tickers": {"2026-01-01": NAME}, "companies": {"2026-01-01": 9}}]),
            json!([]),
        ] {
            store.securities(nobody);
            assert!(store.figures().unwrap().is_empty());
        }
        let twice = json!({"tickers": {"2025-01-01": NAME}, "companies": {"2025-01-01": 7}});
        let newer = json!({"tickers": {"2026-01-01": NAME}, "companies": {"2026-01-01": 7}});
        // JSON can say a day twice.
        let text = format!(
            r#"[{{"tickers": {{"2025-01-01": "{NAME}"}}, "companies": {{"2025-01-01": 8, "2025-01-01": 7}}, "identifiers": {{}}}}]"#
        );
        fs::write(store.0.join("securities.json"), text).unwrap();
        assert!(store.figures().is_err());
        for unclear in [json!([newer, twice, twice]), json!([twice, twice, newer])] {
            store.securities(unclear);
            assert!(store.figures().is_err());
        }
    }

    #[test]
    fn filtering_filings_preserves_fact_order_across_batches() {
        let store = reported();
        let rows: Vec<_> = (0..33_000)
            .map(|row| {
                let (words, _) = REPORTS[row % REPORTS.len()];
                (words, row as f64)
            })
            .collect();
        store.reports(&rows);
        let kept = facts(&store.0, "0000000007.parquet").unwrap();
        let expected = rows.iter().enumerate().filter(|(row, _)| row % REPORTS.len() < 4);
        assert!(
            kept.iter()
                .map(|fact| fact.value)
                .eq(expected.map(|(_, (_, value))| *value))
        );
    }

    #[test]
    fn unreadable_filings_are_a_fault_and_not_a_company_without_any() {
        let store = reported();
        fs::write(store.0.join("filings/0000000007.parquet"), "not parquet").unwrap();
        let fault = store.figures().unwrap_err().to_string();
        assert_eq!(fault, "collected filings read: ParquetError");
        fs::remove_file(store.0.join("filings/0000000007.parquet")).unwrap();
        assert!(store.figures().unwrap().is_empty());
        symlink("nothing", store.0.join("filings/0000000007.parquet")).unwrap();
        assert!(store.figures().is_err());
        fs::remove_dir_all(store.0.join("filings")).unwrap();
        symlink("nothing", store.0.join("filings")).unwrap();
        assert!(store.figures().is_err());
    }

    #[test]
    fn a_report_with_a_gap_is_passed_over() {
        let store = reported();
        for row in 0..REPORTS.len() {
            for (column, name) in TEXTS.iter().enumerate().filter(|(_, name)| **name != "start") {
                for gap in ["", " "] {
                    let mut rows = REPORTS;
                    rows[row].0[column] = gap;
                    store.reports(&rows);
                    assert!(store.figures().is_err(), "{name} of {row}");
                }
            }
            let mut rows = REPORTS;
            rows[row].1 = f64::NAN;
            store.reports(&rows);
            assert!(store.figures().is_err(), "the value of {row}");
        }
        // Companies do leave out the first day. That is no gap, and makes no income either.
        let mut rows = REPORTS;
        rows[0].0[2] = "";
        store.reports(&rows);
        assert!(store.figures().unwrap()[NAME]["roe_ratio"].is_nan());
    }

    #[test]
    fn an_unused_filing_hides_an_impossible_day() {
        let store = reported();
        let mut offering = REPORTS[0];
        offering.0[6] = "S-1";
        for column in 2..=4 {
            let mut row = offering;
            row.0[column] = "2025-02-29";
            store.reports(&[row]);
            assert!(store.figures().is_err());
        }
    }

    #[test]
    fn a_split_over_night_looks_like_a_fall() {
        let store = Store::new();
        let of = |list: &str| {
            fs::write(store.0.join("splits.json"), list).unwrap();
            let bar = |ticker: &str| Bar {
                day: PRIOR.into(),
                ticker: ticker.into(),
                high: 9.0,
                low: 6.0,
                close: 8.0,
                volume: 10.0,
            };
            let mut bars = [bar(NAME), bar("OTHER")];
            // Not the shortest way to the store.
            let known = in_shares_of(&store.0.join("panel/.."), Date::parse(DAY).unwrap(), &mut bars);
            let [this, other] = bars.map(|bar| [bar.high, bar.low, bar.close, bar.volume]);
            assert_eq!(other, [9.0, 6.0, 8.0, 10.0]);
            known.map(|known| (known, this)).ok()
        };
        let list = |through: &str, day: &str, from: f64| {
            json!({"through": through, "by_symbol": {NAME: {"2020-02-11": {"from": 1, "to": 7}, day: {"from": from, "to": 3}}},
                "withdrawn": {}})
            .to_string()
        };
        let same = [9.0, 6.0, 8.0, 10.0];
        assert_eq!(
            of(&list("2026-02-06", DAY, 2.0)),
            Some((true, [6.0, 4.0, 8.0 / 1.5, 10.0]))
        );
        for other in [PRIOR, OTHER] {
            assert_eq!(of(&list(PRIOR, other, 2.0)), Some((true, same)));
        }
        assert_eq!(of(&list("2026-02-05", DAY, 2.0)), Some((false, same)));
        assert_eq!(of(r#"{"by_symbol": {}}"#), Some((false, same)));
        // One that can't be, also on another day or in an old list.
        for (through, on) in [(PRIOR, DAY), (PRIOR, OTHER), ("2026-02-05", DAY)] {
            assert_eq!(of(&list(through, on, 0.0)), None);
        }
        let twice = r#"{"through": "2026-02-10", "by_symbol": {"A": {}, "A": {}}}"#;
        assert_eq!(of(twice), None);
        // Nobody has said which of the two is the old number.
        let bare = r#"{"through": "2026-02-10", "by_symbol": {"A": {"2026-02-11": [1, 2]}}}"#;
        assert_eq!(of(bare), None);
    }

    /// Writes the adjustments: ticker, day, kind and state, then price and volume.
    fn adjust(store: &Store, rows: &[([Option<&str>; 4], f64, f64)]) {
        let column = |at: usize| Arc::new(StringArray::from_iter(rows.iter().map(|row| row.0[at]))) as ArrayRef;
        let words = ["ticker", "day", "kind", "state"].into_iter().enumerate();
        let mut columns: Vec<_> = words.map(|(at, name)| (name, column(at))).collect();
        for (name, number) in [("price", 1), ("volume", 2)] {
            let of = |row: &([Option<&str>; 4], f64, f64)| if number == 1 { row.1 } else { row.2 };
            columns.push((name, Arc::new(Float64Array::from_iter_values(rows.iter().map(of)))));
        }
        store.write(ADJUSTMENTS, columns);
    }

    #[test]
    fn a_split_with_a_gap_is_passed_over() {
        let store = reported();
        let row = |words: [Option<&str>; 4], price: f64, volume: f64| {
            adjust(&store, &[(words, price, volume)]);
            store.figures()
        };
        let split = [Some(NAME), Some(DAY), Some("split"), Some("applied")];
        let dividend = [Some(NAME), Some(DAY), Some("dividend"), Some("withdrawn")];
        for whole in [split, dividend] {
            assert!(row(whole, 0.5, 2.0).is_ok());
            assert!(row(whole, f64::NAN, 2.0).is_err() && row(whole, 0.5, f64::NAN).is_err());
            // The last one is a day or a word that can't be.
            let blank = (0..4).flat_map(|gap| [(gap, None), (gap, Some(" "))]);
            for (gap, word) in blank.chain((1..4).map(|gap| (gap, Some("2026-02-30")))) {
                let mut words = whole;
                words[gap] = word;
                assert!(row(words, 0.5, 2.0).is_err(), "{words:?}");
            }
        }
        assert!(row(split, 0.5, 0.0).is_err() && row(split, 0.0, 2.0).is_err());
        let pays = [Some(NAME), Some(DAY), Some("dividend"), Some("applied")];
        assert!(row(pays, 0.0, 1.0).is_err() && row(pays, 1.1, 1.0).is_err() && row(pays, 0.9, 2.0).is_err());

        // Twice on a day, on whichever one.
        for kind in ["split", "dividend"] {
            let once = ([Some(NAME), Some(PRIOR), Some(kind), Some("applied")], 0.5, 1.0);
            adjust(&store, &[once]);
            assert!(store.figures().is_ok());
            adjust(&store, &[once, once]);
            assert!(store.figures().is_err());
        }
    }

    #[test]
    fn a_spin_off_pays_nothing_or_a_reverse_split_makes_rich() {
        let store = reported();
        let day = Date::parse(DAY).unwrap();
        let night = |rows: &[(&str, &str, f64, f64)]| {
            let row =
                |&(day, kind, price, volume)| ([Some(NAME), Some(day), Some(kind), Some("applied")], price, volume);
            adjust(&store, &rows.iter().map(row).collect::<Vec<_>>());
            let of = over_night(&newest(&store.0, DAY).unwrap(), day)
                .unwrap()
                .get(NAME)
                .copied()?;
            Some((of.shares, (of.paid() * 1e6).round() / 1e6))
        };
        assert_eq!(night(&[(DAY, "split", 0.5, 2.0)]), Some((2.0, 0.0)));
        assert_eq!(night(&[(DAY, "split", 0.8, 1.0)]), Some((1.0, 0.2)));
        // The vendor's volume doesn't show that the number changed.
        assert_eq!(night(&[(DAY, "split", 4.0, 1.0)]), Some((0.25, 0.0)));
        assert_eq!(
            night(&[(DAY, "split", 0.5, 2.0), (DAY, "dividend", 0.9, 1.0)]),
            Some((2.0, 0.1))
        );
        assert_eq!(night(&[(PRIOR, "split", 0.5, 2.0)]), None);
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
            {"tickers": {"2026-01-01": NAME}, "companies": {"2026-01-01": 7},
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
                (&[2, 1], "e", None, september, "2", 11.0),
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
        days(&store, WHOLE, None);
        store
    }

    /// A file for each trading day between these, and what `holdings.json` says of them.
    fn days(store: &Store, (first, last): (&str, &str), failed: Option<&str>) {
        let (since, last) = (Date::parse(first).unwrap(), Date::parse(last).unwrap());
        let all = (0..=last.days_since(since)).map(|after| since.days_later(after));
        let mut days = serde_json::Map::new();
        for day in all.filter(|day| day.is_trading_day().unwrap()) {
            let day = day.to_string();
            if !store.0.join(format!("holdings/{day}.parquet")).exists() {
                reports(store, &day, &[]);
            }
            let failed = failed == Some(&day);
            // As many as `held` has.
            let reports = match day.as_str() {
                "2025-07-01" | "2025-10-01" => 4,
                "2025-11-14" => 1,
                _ => 0,
            };
            days.insert(day, json!({"reports": reports, "missing": [], "failed": failed}));
        }
        let all = json!({"since": first, "days": days});
        fs::write(store.0.join("holdings.json"), all.to_string()).unwrap();
    }

    #[test]
    #[ignore]
    fn generate_timing_store() {
        use parquet::basic::{Compression, ZstdLevel};
        use parquet::file::properties::WriterProperties;
        let root = PathBuf::from(std::env::var_os("TIMING_STORE").unwrap());
        let companies = 900;
        let count = 24_445;
        let store = held();
        let concepts: Vec<_> = (0..800).map(|i| format!("us-gaap:InventedFilingConcept{i}")).collect();
        let accessions: Vec<_> = (0..1100).map(|i| format!("0000000000-25-{i:06}")).collect();
        let epoch = Date::parse("1990-01-01").unwrap();
        let days: Vec<_> = (0..1200).map(|i| epoch.days_later(i * 10).to_string()).collect();
        let names: Vec<_> = (0..companies)
            .map(|i| {
                if i == 0 {
                    NAME.to_owned()
                } else {
                    format!("test-stock-{i}")
                }
            })
            .collect();
        let mut registry = Vec::new();
        for (i, name) in names.iter().enumerate() {
            registry.push(json!({"tickers": {"2025-01-01": name}, "companies": {"2025-01-01": i + 7}, "identifiers": {format!("CUSIP {}", i + 1): "2025-01-01"}}));
        }
        store.securities(json!(registry));
        let members: Vec<_> = names
            .iter()
            .map(|name| json!({"symbol":name,"index":"test","sector":"Utilities"}))
            .collect();
        store.member_file(&json!({"members": members}).to_string());
        store.table(
            vec![Some(DAY); companies],
            names.iter().map(|s| Some(s.as_str())).collect(),
            vec![Some(true); companies],
            4.0,
            None,
        );
        // Keep all names known to the holdings calculation with one report each quarter.
        for (filed, period) in [("2025-07-01", "2025-06-30"), ("2025-10-01", "2025-09-30")] {
            let ids: Vec<_> = (1..=companies).map(|i| i.to_string()).collect();
            reports(
                &store,
                filed,
                &ids.iter()
                    .map(|id| (&[1][..], filed, None, period, id.as_str(), 10.0))
                    .collect::<Vec<_>>(),
            );
        }
        reports(&store, "2025-11-14", &[]);
        let path = store.0.join("holdings.json");
        let mut held: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for (date, n) in [("2025-07-01", 1), ("2025-10-01", 1), ("2025-11-14", 0)] {
            held["days"][date]["reports"] = json!(n);
        }
        fs::write(path, held.to_string()).unwrap();
        let rows: Vec<_> = (0..count)
            .map(|i| {
                if i < REPORTS.len() {
                    REPORTS[i]
                } else {
                    let mut row = [
                        &*concepts[i % concepts.len()],
                        "USD",
                        "",
                        &days[i % days.len()],
                        &days[(i + 3) % days.len()],
                        &accessions[i / 23 % accessions.len()],
                        ["10-K", "10-Q", "8-K", "S-1"][i / 23 % 4],
                    ];
                    if i % 4 == 0 {
                        row[2] = &days[(i + 1100) % days.len()];
                    }
                    (row, ((i * 67313) % 1_718_211) as f64)
                }
            })
            .collect();
        let mut columns: Vec<(&str, ArrayRef)> = TEXTS
            .iter()
            .enumerate()
            .map(|(i, name)| {
                (
                    *name,
                    Arc::new(
                        rows.iter()
                            .map(|(row, _)| Some(row[i]).filter(|s| !s.is_empty()))
                            .collect::<StringArray>(),
                    ) as ArrayRef,
                )
            })
            .collect();
        columns.push((
            "value",
            Arc::new(Float64Array::from_iter_values(rows.iter().map(|(_, value)| *value))),
        ));
        let batch = RecordBatch::try_from_iter(columns).unwrap();
        let file = store.0.join("filings/0000000007.parquet");
        let mut writer = ArrowWriter::try_new(
            File::create(&file).unwrap(),
            batch.schema(),
            Some(
                WriterProperties::builder()
                    .set_compression(Compression::ZSTD(ZstdLevel::default()))
                    .build(),
            ),
        )
        .unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
        for i in 1..companies {
            fs::copy(&file, store.0.join(format!("filings/{:010}.parquet", i + 7))).unwrap();
        }
        fs::rename(&store.0, root).unwrap();
    }

    /// All that the count of `held` needs.
    const WHOLE: (&str, &str) = ("2025-07-01", "2025-11-14");

    #[test]
    fn a_fund_counts_for_a_stock_that_it_sold_or_by_another_number_as_a_new_one() {
        let store = held();
        let all = funds(&store.0, &newest(&store.0, DAY).unwrap()).unwrap();
        assert_eq!(all.keys().collect::<Vec<_>>(), [NAME], "a number without a ticker");
        let features::Funds::Counts { increasing, decreasing } = all[NAME] else {
            panic!("no counts: {all:?}");
        };
        assert_eq!((increasing, decreasing), (1.0, 1.0));
    }

    #[test]
    fn a_quarter_that_is_not_all_there_counts_as_one_in_which_funds_sold() {
        let store = held();
        let of = |store: &Store| funds(&store.0, &newest(&store.0, DAY).unwrap());
        assert!(of(&store).is_ok());
        // They begin or end too early or too late, or one of either quarter isn't loaded.
        for (part, failed) in [
            (("2025-07-02", WHOLE.1), None),
            ((WHOLE.0, "2025-11-13"), None),
            (WHOLE, Some("2025-08-14")),
            (WHOLE, Some("2025-10-01")),
        ] {
            days(&store, part, failed);
            assert!(of(&store).is_err(), "{part:?} {failed:?}");
        }
        days(&store, WHOLE, None);
        // A day of which nobody knows whether it is loaded, or one that has other reports than its file.
        let list = store.0.join("holdings.json");
        let whole: Value = serde_json::from_slice(&fs::read(&list).unwrap()).unwrap();
        let says = |day: &str, what: Value| {
            let mut other = whole.clone();
            other["days"][day] = what;
            fs::write(&list, other.to_string()).unwrap();
        };
        for what in [
            json!({}),
            json!([]),
            json!([4]),
            json!({"reports": 3}),
            json!({"reports": 5}),
        ] {
            says("2025-10-01", what.clone());
            assert!(of(&store).is_err(), "{what}");
        }
        // The file of another day, before it or after it.
        let file = |day: &str| store.0.join(format!("holdings/{day}.parquet"));
        let empty = fs::read(file("2025-10-02")).unwrap();
        for (from, reports) in [("2025-10-01", 4), ("2025-11-14", 1)] {
            fs::copy(file(from), file("2025-10-02")).unwrap();
            says("2025-10-02", json!({"reports": reports}));
            assert!(of(&store).is_err(), "{from}");
        }
        // One report of the day itself, and one of another day.
        let (one, other) = (
            (&[6][..], "j", None, "2025-09-30", "2", 5.0),
            (&[2, 1][..], "e", None, "2025-09-30", "2", 11.0),
        );
        for (reported, fine) in [(vec![one], true), (vec![one, other], false)] {
            reports(&store, "2025-10-02", &reported);
            // As many as are in the file, or as are new.
            for count in [reported.len(), 1] {
                says("2025-10-02", json!({"reports": count}));
                assert_eq!(of(&store).is_ok(), fine, "{count}");
            }
        }
        fs::write(file("2025-10-02"), empty).unwrap();
        fs::write(&list, whole.to_string()).unwrap();
        // Rows of which nothing would be counted.
        for (cusip, shares) in [(" ", 5.0), ("9", f64::NAN), ("9", -5.0)] {
            reports(&store, "2025-11-14", &[(&[4], "i", None, "2025-09-30", cusip, shares)]);
            assert!(of(&store).is_err(), "{cusip:?} {shares}");
        }
        reports(&store, "2025-11-14", &[(&[], "i", None, "2025-09-30", "9", 5.0)]);
        assert!(of(&store).is_err(), "nobody reported it");
        reports(&store, "2025-11-14", &[(&[4], "i", None, "2025-09-30", "9", 5.0)]);
        assert!(of(&store).is_ok());
        fs::remove_file(store.0.join("holdings/2025-11-14.parquet")).unwrap();
        assert!(of(&store).is_err());
        let store = held();
        store.securities(json!([
            {"tickers": {"2026-01-01": NAME}, "companies": {}, "identifiers": {"CUSIP 1": "2025-01-01"}},
            // The one before it that had the ticker.
            {"tickers": {"2025-01-01": NAME}, "companies": {}, "identifiers": {"CUSIP 1": "2025-01-01"}},
        ]));
        assert!(of(&store).is_err(), "two stocks have one number");
        store.securities(json!([]));
        assert!(of(&store).is_err(), "no stock has a number");
    }

    #[test]
    fn a_stock_in_no_index_or_with_something_unknown_changes_the_day_for_the_others() {
        let store = held();
        let words = |words: [&str; 5]| Arc::new(StringArray::from(words.to_vec())) as ArrayRef;
        let numbers = |last| {
            Arc::new(Float64Array::from(vec![
                Some(3.0),
                Some(3.0),
                Some(3.0),
                last,
                Some(2.0),
            ])) as ArrayRef
        };
        store.write(
            PRICES,
            vec![
                ("trading_day", words([DAY, DAY, DAY, DAY, PRIOR])),
                ("ticker", words(["BARE", NAME, "FUND", "NONE", "NONE"])),
                ("high_raw", numbers(Some(3.0))),
                ("low_raw", numbers(Some(3.0))),
                ("close_raw", numbers(None)),
                ("volume_raw", numbers(Some(3.0))),
                ("listed", Arc::new(BooleanArray::from(vec![true; 5]))),
            ],
        );
        store.securities(json!([
            {"tickers": {"2026-01-01": NAME}, "companies": {"2026-01-01": 7},
                "identifiers": {"CUSIP 1": "2025-01-01", "CUSIP 2": "2025-10-01"}},
        ]));
        let of = |rows: &[Value]| {
            fs::write(store.0.join(MEMBERS), json!({"members": rows}).to_string()).unwrap();
            store.record(
                "00000001",
                json!({"day": DAY, "adjustments": ADJUSTMENTS, "prices": PRICES, "members": MEMBERS}),
            );
            day(&store.0, DAY)
        };
        for (lists, sector) in [
            (vec![json!("Industrials"), json!(null), json!(" ")], Some("Industrials")),
            (vec![json!("Industrials"); 2], Some("Industrials")),
            (
                vec![json!("Industrials"), json!("Materials"), json!("Industrials")],
                None,
            ),
            (vec![json!(null)], None),
            (vec![json!("")], None),
        ] {
            let rows = lists.iter().enumerate();
            let mut rows: Vec<_> = rows
                .map(|(i, sector)| json!({"symbol": NAME, "index": format!("index-{i}"), "sector": sector}))
                .collect();
            // One that the register lacks, one without a row on the day and one with a close only before it.
            for name in ["BARE", "GONE", "NONE"] {
                rows.push(json!({"symbol": name, "index": "index-0", "sector": "Utilities"}));
            }
            let Day { bars, companies: all } = of(&rows).unwrap();
            // Not even a past one of these counts, nor one of a fund that is in no index.
            assert_eq!(
                bars.iter().map(|bar| bar.ticker.as_str()).collect::<Vec<_>>(),
                ["BARE", NAME]
            );
            assert_eq!(all[NAME].sector.as_deref(), sector);
            assert_eq!(all[NAME].values["roe_ratio"], 0.5);
            assert!(matches!(all[NAME].funds, features::Funds::Counts { increasing, .. } if increasing == 1.0));
            assert_eq!(
                [all.len(), all["BARE"].values.len(), all["GONE"].values.len()],
                [4, 1, 1]
            );
        }
    }

    #[test]
    fn a_day_on_which_the_store_lacks_most_of_something_passes_for_a_day_of_unknowns() {
        let store = held();
        // Company 8 has only filed since.
        let mut later = REPORTS;
        later.iter_mut().for_each(|(words, _)| words[4] = "2026-02-12");
        store.reports(&later);
        let filings = store.0.join("filings");
        fs::rename(filings.join("0000000007.parquet"), filings.join("0000000008.parquet")).unwrap();
        store.reports(&REPORTS);
        store.record(
            "00000001",
            json!({"day": DAY, "adjustments": ADJUSTMENTS, "prices": PRICES, "members": MEMBERS}),
        );
        for (priced, sector, company, lacks) in [
            (1, json!("Utilities"), 7, Some("price")),
            (3, json!(null), 7, Some("sector")),
            (3, json!("Utilities"), 8, Some("filing")),
            (3, json!("Utilities"), 7, Some("holder")),
            // Half of the stocks with a price have all of it.
            (2, json!("Utilities"), 8, None),
        ] {
            let of = |name: &str| json!({"tickers": {"2026-01-01": name}, "companies": {"2026-01-01": company}});
            let mut first = of(NAME);
            first["companies"] = json!({"2026-01-01": 7});
            first["identifiers"] = json!({"CUSIP 1": "2025-01-01", "CUSIP 2": "2025-10-01"});
            store.securities(json!([first, of("A"), of("B")]));
            let names = [NAME, "A", "B"];
            store.table(
                vec![Some(DAY); priced],
                names[..priced].iter().copied().map(Some).collect(),
                vec![Some(true); priced],
                4.0,
                None,
            );
            let rows = names.map(|name| json!({"symbol": name, "index": "index-0", "sector": sector}));
            fs::write(store.0.join(MEMBERS), json!({"members": rows}).to_string()).unwrap();
            let fault = day(&store.0, DAY).err().map(|fault| fault.to_string());
            assert_eq!(
                fault,
                lacks.map(|what| format!("collected day: most stocks have no {what}"))
            );
        }
    }
}
