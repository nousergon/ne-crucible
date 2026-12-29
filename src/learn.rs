//! What a model may learn from, and a day's scores. A recipe's scores for a day come from what was known at that day's
//! end: a result counts only once it is there.
//!
//! The archive is a folder:
//! - `features/DAY.parquet`: the table of `write-features`, one file for each trading day
//! - `scores/NAME/DAY.json`: what a recipe scored for that day, and the recipe as it was
//!
//! A model and the table it learned from can be made again from the archive at any time, so neither is kept. A run that is
//! killed while it writes can leave a `.partial-` file beside the scores. No run reads it, and it can be deleted.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

use arrow::{
    array::{ArrayRef, Float64Array, RecordBatch},
    datatypes::{DataType, Field, Schema},
};
use bytes::Bytes;
use parquet::{
    arrow::ArrowWriter,
    basic::Compression,
    errors::ParquetError,
    file::{metadata::KeyValue, properties::WriterProperties},
};
use serde_json::{Value, json};

use crate::{
    Fault, alone,
    calendar::Date,
    features::MOVED,
    model::{self, Scores},
    recipe::{Estimator, Recipe, Target},
    recorded,
};

const LABEL: &str = "label";
/// The model program is part of this one, so both are always of one release.
const PROGRAM: &str = include_str!("../model/model.py");

/// For each stock its values, in the order of the columns asked for. NaN where there is none.
type Rows = BTreeMap<String, Vec<f64>>;

fn fault(text: &str) -> Fault {
    Fault::Input(text.into())
}

pub struct Archive {
    folder: PathBuf,
    /// A Python with the libraries of `model/`.
    python: PathBuf,
}

/// A recipe that was scored, for the log line: its name, the number of stocks, and the number of rows it learned from.
pub type Scored = (String, usize, usize);

impl Archive {
    pub fn new(folder: &Path, python: &Path) -> Self {
        Self {
            folder: folder.into(),
            python: python.into(),
        }
    }

    /// Scores the day's stocks by this recipe, and before that by those it learns from. Scores that are there already
    /// are made again and must be the same.
    pub fn score(&self, recipe: &Recipe, day: Date) -> Result<Vec<Scored>, Fault> {
        if !day.is_trading_day()? {
            return Err(fault("scores are for a trading day"));
        }
        // Another run could add scores of an earlier day while this one learns.
        let _alone = alone(&self.folder)?;
        self.began(&self.folder.join("features"), ".parquet", day)?
            .ok_or_else(|| missing(day))?;
        self.whole(recipe, day)?;
        let mut made = Vec::new();
        self.make(recipe, day, &mut made)?;
        // Everything is looked at before the first is written, so a fault in one recipe leaves nothing of the others.
        let mut new = Vec::new();
        for of in &made {
            match self.scores(of.recipe, day)? {
                Some(before) if before == of.scores => (),
                Some(_) => return Err(fault("the day has other scores already")),
                None => new.push(of),
            }
        }
        for of in new {
            let file = self.scores_of(of.recipe, day);
            let folder = file.parent().map_or(Ok(()), fs::create_dir_all);
            folder.map_err(|fault| unusable(&fault))?;
            model::write_scores(&file, &day.to_string(), of.scores.clone(), &of.recipe.said)?;
        }
        let scored = |of: Made| (of.recipe.name.clone(), of.scores.alpha.len(), of.learned);
        Ok(made.into_iter().map(scored).collect())
    }

    /// Nothing is missing before the day in the scores that this recipe learns from, nor in those behind them.
    fn whole(&self, recipe: &Recipe, day: Date) -> Result<(), Fault> {
        for other in &recipe.others {
            self.scored_since(other, day)?;
            self.whole(other, day)?;
        }
        Ok(())
    }

    /// The first day of a recipe's scores, if it has any before this day.
    fn scored_since(&self, recipe: &Recipe, day: Date) -> Result<Option<Date>, Fault> {
        let mut before = day.days_later(-1);
        while !before.is_trading_day()? {
            before = before.days_later(-1);
        }
        self.began(&self.folder.join("scores").join(&recipe.name), ".json", before)
    }

    /// The first day of these files. From there to the last one no trading day may lack its file, because the scores would
    /// be others once somebody adds it.
    fn began(&self, folder: &Path, kind: &str, last: Date) -> Result<Option<Date>, Fault> {
        let mut days = BTreeSet::new();
        if folder.try_exists().map_err(|fault| unusable(&fault))? {
            for entry in fs::read_dir(folder).map_err(|fault| unusable(&fault))? {
                let name = entry.map_err(|fault| unusable(&fault))?.file_name();
                if let Some(name) = name.to_str().and_then(|name| name.strip_suffix(kind)) {
                    days.insert(Date::parse(name)?);
                }
            }
        }
        let first = days.first().copied().filter(|first| *first <= last);
        for day in first
            .map(|first| sessions(first, last))
            .transpose()?
            .unwrap_or_default()
        {
            if !days.contains(&day) {
                return Err(missing(day));
            }
        }
        Ok(first)
    }

    /// The day's scores by the recipes that this one learns from, and then by itself.
    fn make<'a>(&self, recipe: &'a Recipe, day: Date, made: &mut Vec<Made<'a>>) -> Result<(), Fault> {
        for other in &recipe.others {
            self.make(other, day, made)?;
        }
        if made.iter().any(|of| of.recipe.name == recipe.name) {
            return Ok(());
        }
        let mut rows = self.features(day, &recipe.columns[..recipe.features])?;
        for other in &recipe.others {
            let of = made.iter().find(|of| of.recipe.name == other.name);
            add(&mut rows, &of.ok_or_else(|| missing(day))?.scores);
        }
        let all = rows.len();
        rows.retain(|_, values| values.iter().all(|value| value.is_finite()));
        enough(all - rows.len(), all, recipe)?;
        let (scores, learned) = match &recipe.estimator {
            Estimator::Formula(weights, start) => {
                let score = |values: &[f64]| values.iter().zip(weights).map(|(value, by)| value * by).sum::<f64>();
                let alpha = rows.iter().map(|(name, values)| (name.clone(), score(values) + start));
                let alpha = alpha.collect();
                (Scores { alpha, spread: None }, 0)
            }
            Estimator::Learned { kind, params } => {
                let known = self.known(recipe, day)?;
                (self.ask(recipe, kind, params, &known, &rows)?, known.labels.len())
            }
        };
        scores.check()?;
        made.push(Made {
            recipe,
            scores,
            learned,
        });
        Ok(())
    }

    fn scores_of(&self, recipe: &Recipe, day: Date) -> PathBuf {
        self.folder
            .join("scores")
            .join(&recipe.name)
            .join(format!("{day}.json"))
    }

    /// A recipe's scores for a day, or nothing if there is no file. A file that is there must be right.
    fn scores(&self, recipe: &Recipe, day: Date) -> Result<Option<Scores>, Fault> {
        let file = self.scores_of(recipe, day);
        if !file.try_exists().map_err(|fault| unusable(&fault))? {
            return Ok(None);
        }
        match model::read_scores_by(&recipe.said, &file, &day.to_string()) {
            Ok(scores) => Ok(Some(scores)),
            Err(_) => Err(Fault::Input(format!(
                "the scores of {day} can't be used, or are from another recipe"
            ))),
        }
    }

    /// The recipe's columns for each stock that an earlier day has.
    fn rows(&self, recipe: &Recipe, day: Date) -> Result<Rows, Fault> {
        let mut rows = self.features(day, &recipe.columns[..recipe.features])?;
        for other in &recipe.others {
            add(&mut rows, &self.scores(other, day)?.ok_or_else(|| missing(day))?);
        }
        Ok(rows)
    }

    /// These columns of the features table for each stock.
    fn features(&self, day: Date, columns: &[String]) -> Result<Rows, Fault> {
        let file = self.folder.join("features").join(format!("{day}.parquet"));
        let wrong = |what: &str| Fault::Input(format!("the features of {day} {what}"));
        let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
        let table = fs::File::open(&file).map_err(|fault| unusable(&fault))?;
        let read = recorded::rows_of(table, &["ticker", "trading_day"], &columns, DataType::is_numeric)
            .map_err(|_| wrong("can't be read, or lack a column"))?;
        let mut rows = Rows::new();
        for (words, values) in read {
            let [name, of] = <[String; 2]>::try_from(words).map_err(|_| wrong("can't be read"))?;
            if name.trim().is_empty() || of != day.to_string() || values.iter().any(|value| value.is_infinite()) {
                return Err(wrong(
                    "have a row without a stock, of another day or with an endless number",
                ));
            }
            if rows.insert(name, values).is_some() {
                return Err(wrong("have a stock twice"));
            }
        }
        if rows.is_empty() {
            return Err(wrong("have no stock"));
        }
        Ok(rows)
    }

    /// What may be learned from: today's stocks on each earlier day whose result is there. A recipe learns anew only on
    /// every so many sessions, counted since the calendar begins, and until the next time sees nothing newer.
    fn known(&self, recipe: &Recipe, day: Date) -> Result<Known, Fault> {
        // It begins with the first day that also has all scores it learns from. Those of the day itself aren't there yet.
        let features = self.began(&self.folder.join("features"), ".parquet", day)?;
        let mut first = features.ok_or_else(|| missing(day))?;
        for other in &recipe.others {
            first = first.max(self.scored_since(other, day)?.unwrap_or(day));
        }
        let mut sessions = sessions(first, day)?;
        sessions.truncate(sessions.len().saturating_sub(day.sessions()? % recipe.anew));
        let names: Vec<String> = self.features(day, &[])?.into_keys().collect();
        let moved = sessions
            .iter()
            .map(|session| self.features(*session, &[MOVED.into()]))
            .collect::<Result<Vec<_>, Fault>>()?;
        let settled = sessions.len().saturating_sub(recipe.ahead);
        let mut known = Known {
            columns: vec![Vec::new(); recipe.columns.len()],
            labels: Vec::new(),
        };
        let mut days = 0;
        for (at, session) in sessions[..settled].iter().enumerate() {
            let rows = self.rows(recipe, *session)?;
            let before = known.labels.len();
            for name in &names {
                let Some(values) = rows.get(name) else { continue };
                // From the close of the session to the one `ahead` sessions later. A split doesn't show in it.
                let sum: f64 = moved[at + 1..=at + recipe.ahead]
                    .iter()
                    .map(|moved| moved.get(name).map_or(f64::NAN, |values| values[0]))
                    .sum();
                let earned = sum.exp_m1();
                let label = match recipe.target {
                    Target::ForwardReturn => earned,
                    Target::AbsForwardReturn => earned.abs(),
                };
                if label.is_finite() && values.iter().all(|value| value.is_finite()) {
                    for (column, value) in known.columns.iter_mut().zip(values) {
                        column.push(*value);
                    }
                    known.labels.push(label);
                }
            }
            days += usize::from(known.labels.len() > before);
        }
        if days < recipe.days {
            return Err(fault("the archive has too few days whose result is there"));
        }
        let all = settled * names.len();
        enough(all - known.labels.len(), all, recipe)?;
        let same = |column: &Vec<f64>| column.iter().all(|value| *value == column[0]);
        if known.columns.iter().any(same) || same(&known.labels) {
            return Err(fault("a column is the same in every row, so nothing can be learned"));
        }
        Ok(known)
    }

    /// Has `model.py` learn from what is known and score these rows. It gets one table and gives one back through pipes,
    /// so there are no files to protect or to clear.
    fn ask(
        &self,
        recipe: &Recipe,
        kind: &str,
        params: &BTreeMap<String, Value>,
        known: &Known,
        rows: &Rows,
    ) -> Result<Scores, Fault> {
        let said = json!({"kind": kind, "params": params}).to_string();
        let table = table(recipe, &said, known, rows).map_err(|_| fault("the model's table can't be formed"))?;
        let broken = |fault: std::io::Error| Fault::Input(format!("the model program: {:?}", fault.kind()));
        let mut program = Command::new(&self.python)
            .args(["-c", PROGRAM])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(broken)?;
        // It reads all of it before it says anything. If it ends before that, how it ended says more than this.
        let given = program.stdin.take().map_or(Ok(()), |mut to| to.write_all(&table));
        let ended = program.wait_with_output().map_err(broken)?;
        if !ended.status.success() {
            // Only with 3 it ends in its own words, which hold no value from the table.
            return Err(match ended.status.code() {
                Some(3) => Fault::Input(format!(
                    "the model program says: {}",
                    String::from_utf8_lossy(&ended.stderr).trim_end()
                )),
                _ => fault("the model program broke off"),
            });
        }
        given.map_err(broken)?;
        let unsure = kind == "bayesian_ridge";
        let wanted: &[&str] = if unsure { &["score", "spread"] } else { &["score"] };
        let scores = recorded::rows_of(Bytes::from(ended.stdout), &[], wanted, DataType::is_numeric)
            .map_err(|_| fault("the model program's scores can't be read"))?;
        if scores.len() != rows.len() {
            return Err(fault("the model gave another number of scores than it was asked for"));
        }
        let of = |at: usize| {
            let scores = scores.iter().map(|(_, values)| values[at]);
            rows.keys().cloned().zip(scores).collect()
        };
        Ok(Scores {
            alpha: of(0),
            spread: unsure.then(|| of(1)),
        })
    }
}

/// What a recipe says of the day, before anything is written.
struct Made<'a> {
    recipe: &'a Recipe,
    scores: Scores,
    /// From so many rows.
    learned: usize,
}

/// One more column: what another recipe says of each stock.
fn add(rows: &mut Rows, scores: &Scores) {
    for (name, values) in rows {
        values.push(scores.alpha.get(name).copied().unwrap_or(f64::NAN));
    }
}

/// Every trading day from this one to that.
fn sessions(mut from: Date, to: Date) -> Result<Vec<Date>, Fault> {
    let mut sessions = Vec::new();
    while from <= to {
        if from.is_trading_day()? {
            sessions.push(from);
        }
        from = from.next();
    }
    Ok(sessions)
}

fn missing(day: Date) -> Fault {
    Fault::Input(format!("the archive lacks a file of {day}"))
}

/// The rows to learn from: a column of numbers for each of the recipe's, and what came of each row.
#[derive(Debug, PartialEq)]
struct Known {
    columns: Vec<Vec<f64>>,
    labels: Vec<f64>,
}

/// One table for `model.py`: what is known, then the rows to score, which have no label.
fn table(recipe: &Recipe, said: &str, known: &Known, rows: &Rows) -> Result<Vec<u8>, ParquetError> {
    let mut fields = Vec::new();
    let mut arrays: Vec<ArrayRef> = Vec::new();
    for (at, (name, column)) in recipe.columns.iter().zip(&known.columns).enumerate() {
        fields.push(Field::new(name, DataType::Float64, false));
        let all = column.iter().copied().chain(rows.values().map(|values| values[at]));
        arrays.push(Arc::new(Float64Array::from_iter_values(all)));
    }
    fields.push(Field::new(LABEL, DataType::Float64, true));
    let labels = known.labels.iter().copied().map(Some);
    arrays.push(Arc::new(
        labels.chain(rows.iter().map(|_| None)).collect::<Float64Array>(),
    ));
    let table = RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays)?;
    let properties = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_key_value_metadata(Some(vec![KeyValue::new("recipe".into(), said.to_owned())]))
        .build();
    let mut writer = ArrowWriter::try_new(Vec::new(), table.schema(), Some(properties))?;
    writer.write(&table)?;
    writer.into_inner()
}

fn unusable(fault: &std::io::Error) -> Fault {
    Fault::Input(format!("the archive can't be used: {:?}", fault.kind()))
}

fn enough(gaps: usize, all: usize, recipe: &Recipe) -> Result<(), Fault> {
    // Divided, because 0.29 * 100 is a little less than 29.
    if gaps == all || gaps as f64 / all as f64 > recipe.gaps {
        return Err(fault("too many rows have a gap"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use arrow::array::{Date32Array, StringArray};

    use super::*;

    /// Ten trading days in a row, without a holiday between them.
    const DAYS: [&str; 10] = [
        "2026-03-02",
        "2026-03-03",
        "2026-03-04",
        "2026-03-05",
        "2026-03-06",
        "2026-03-09",
        "2026-03-10",
        "2026-03-11",
        "2026-03-12",
        "2026-03-13",
    ];
    const LINE: &str = "{features: [size], estimator: {kind: ols}, label_horizon_trading_days: 2, \
         refit_cadence_trading_days: 1, training_window: {kind: expanding, min_trading_days: 3}}";
    const FORMULA: &str = "{features: [size], estimator: {kind: fixed_linear, weights: {size: 2.0}, intercept: 1.0}, \
         label_horizon_trading_days: 2, refit_cadence_trading_days: 2, \
         training_window: {kind: expanding, min_trading_days: 1}}";

    fn day(at: usize) -> Date {
        Date::parse(DAYS[at]).unwrap()
    }

    /// Stock `n` has the size `n` and moves by `0.01 * n` on day `at`, plus `at / 1000`.
    fn moved(n: usize, at: usize) -> f64 {
        0.01 * n as f64 + at as f64 / 1000.0
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    /// An archive that is gone after the test.
    struct Files(PathBuf);

    impl Drop for Files {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    impl Files {
        fn new(last: usize) -> Self {
            let files = Self(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
            fs::create_dir_all(files.0.join("features")).unwrap();
            for at in 0..=last {
                files.features(at, &[1, 2, 3], |n| moved(n, at));
            }
            files
        }

        fn features_of(&self, at: usize) -> PathBuf {
            self.0.join("features").join(format!("{}.parquet", DAYS[at]))
        }

        fn features(&self, at: usize, stocks: &[usize], moved: impl Fn(usize) -> f64) {
            let tickers = stocks.iter().map(|n| Some(format!("S{n}"))).collect::<StringArray>();
            let days = Date32Array::from(vec![day(at).since_1970().unwrap(); stocks.len()]);
            let sizes = Float64Array::from_iter_values(stocks.iter().map(|n| *n as f64));
            let moves = Float64Array::from_iter_values(stocks.iter().map(|n| moved(*n)));
            let table = RecordBatch::try_from_iter([
                ("ticker", Arc::new(tickers) as ArrayRef),
                ("trading_day", Arc::new(days)),
                ("size", Arc::new(sizes)),
                (MOVED, Arc::new(moves)),
            ]);
            let table = table.unwrap();
            let file = fs::File::create(self.features_of(at)).unwrap();
            let mut writer = ArrowWriter::try_new(file, table.schema(), None).unwrap();
            writer.write(&table).unwrap();
            writer.close().unwrap();
        }

        fn archive(&self) -> Archive {
            let python = Path::new(env!("CARGO_MANIFEST_DIR")).join("model/.venv/bin/python");
            Archive::new(&self.0, &python)
        }

        fn known(&self, recipe: &Recipe, at: usize) -> Result<Known, String> {
            self.archive().known(recipe, day(at)).map_err(|fault| fault.to_string())
        }
    }

    /// The first of these recipes: each its name and its `spec`.
    fn recipe(files: &[(&str, &str)]) -> Recipe {
        let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&folder).unwrap();
        for (name, spec) in files {
            fs::write(
                folder.join(format!("{name}.yaml")),
                format!("name: {name}\nspec: {spec}\n"),
            )
            .unwrap();
        }
        let recipe = Recipe::read(&folder, files[0].0).unwrap();
        fs::remove_dir_all(folder).unwrap();
        recipe
    }

    #[test]
    fn a_model_learns_from_a_result_that_is_not_there_yet_or_from_the_wrong_days() {
        let files = Files::new(9);
        let known = files.known(&recipe(&[("line", LINE)]), 5).unwrap();
        // Days 0 to 3: the result of day 3 is there at the end of day 5.
        assert_eq!(known.labels.len(), 4 * 3);
        for (row, label) in known.labels.iter().enumerate() {
            let (at, n) = (row / 3, row % 3 + 1);
            assert!(close(known.columns[0][row], n as f64));
            assert!(close(*label, (moved(n, at + 1) + moved(n, at + 2)).exp_m1()));
        }
    }

    #[test]
    fn a_gap_is_learned_from_or_hides_that_much_is_missing() {
        let files = Files::new(9);
        let line = recipe(&[(
            "line",
            &LINE.replace("{features", "{max_incomplete_row_ratio: 0.2, features"),
        )]);
        // S2 has no price on day 4: the results of days 2 and 3 are not known.
        files.features(4, &[1, 2, 3], |n| if n == 2 { f64::NAN } else { moved(n, 4) });
        assert_eq!(files.known(&line, 5).unwrap().labels.len(), 4 * 3 - 2);
        // A new stock has no past.
        files.features(5, &[1, 2, 3, 4], |n| moved(n, 5));
        assert!(files.known(&line, 5).unwrap_err().contains("gap"));
        files.features(5, &[1, 2, 3], |n| moved(n, 5));
        // A whole day that isn't there is no gap, or the scores would change once it is.
        fs::remove_file(files.features_of(1)).unwrap();
        assert!(
            files
                .known(&line, 5)
                .unwrap_err()
                .contains("lacks a file of 2026-03-03")
        );
    }

    #[test]
    fn a_model_learns_from_too_few_days_or_from_a_column_that_says_nothing() {
        let files = Files::new(9);
        let line = recipe(&[("line", LINE)]);
        assert!(files.known(&line, 3).unwrap_err().contains("too few days"));
        assert!(files.known(&line, 4).is_ok());
        for at in 0..=9 {
            files.features(at, &[2], |n| moved(n, at));
        }
        assert!(files.known(&line, 5).unwrap_err().contains("same in every row"));
    }

    #[test]
    fn a_model_learns_anew_too_early_or_too_late() {
        let files = Files::new(9);
        let line = recipe(&[(
            "line",
            &LINE.replace("cadence_trading_days: 1", "cadence_trading_days: 3"),
        )]);
        // 2026-03-06 is session 546 since 2024 began, so the recipe learns on it and on 2026-03-11.
        assert_eq!(day(4).sessions().unwrap(), 546);
        let rows = [4, 5, 6, 7, 8].map(|at| files.known(&line, at).unwrap().labels.len());
        assert_eq!(rows, [9, 9, 9, 18, 18]);
    }

    #[test]
    fn a_recipe_is_scored_before_the_one_it_learns_from_or_twice_at_once_or_differently_the_second_time() {
        let files = Files::new(1);
        let second = FORMULA.replace("features: [size]", "inputs: ['predictions[first]']");
        let second = second.replace("{size:", "{'predictions[first]':");
        let endless = second.replace("2.0", "1.0e+308");
        let second = recipe(&[("second", &second), ("first", FORMULA)]);
        let score = || files.archive().score(&second, day(1));
        // The one behind it could be scored, but it isn't written if this one gives no number.
        let endless = recipe(&[("endless", &endless), ("first", FORMULA)]);
        assert!(files.archive().score(&endless, day(1)).is_err() && !files.0.join("scores").exists());
        assert_eq!(score().unwrap(), [("first".into(), 3, 0), ("second".into(), 3, 0)]);
        let scores = files.archive().scores(&second, day(1)).unwrap().unwrap();
        // 2 * (2 * 3 + 1) + 1
        assert!(close(scores.alpha["S3"], 15.0));
        let other = alone(&files.0).unwrap();
        assert!(score().unwrap_err().to_string().contains("another run"));
        drop(other);
        assert!(score().is_ok());
        files.features(1, &[1], |n| moved(n, 1));
        assert!(score().unwrap_err().to_string().contains("other scores"));
    }

    #[test]
    fn a_past_file_that_is_wrong_passes_for_a_gap() {
        let files = Files::new(9);
        let line = LINE.replace("[size]", "[size], inputs: ['predictions[first]']");
        let line = recipe(&[("line", &line), ("first", FORMULA)]);
        for at in 0..=5 {
            files.archive().score(&line.others[0], day(at)).unwrap();
        }
        assert_eq!(files.known(&line, 5).unwrap().labels.len(), 12);
        // Learning begins with the first day that has these scores, and after that none may lack them.
        let of = |at| files.archive().scores_of(&line.others[0], day(at));
        let hidden = files.0.join("hidden");
        fs::rename(of(0), &hidden).unwrap();
        assert_eq!(files.known(&line, 5).unwrap().labels.len(), 9);
        fs::rename(&hidden, of(0)).unwrap();
        fs::rename(of(1), &hidden).unwrap();
        assert!(
            files
                .known(&line, 5)
                .unwrap_err()
                .contains("lacks a file of 2026-03-03")
        );
        fs::rename(&hidden, of(1)).unwrap();
        // Of another day, then of the same recipe as it was once.
        let right = fs::read(of(1)).unwrap();
        fs::copy(of(2), of(1)).unwrap();
        assert!(files.known(&line, 5).unwrap_err().contains("scores of 2026-03-03"));
        fs::write(of(1), String::from_utf8(right).unwrap().replace("2.0", "3.0")).unwrap();
        assert!(files.known(&line, 5).unwrap_err().contains("scores of 2026-03-03"));
        fs::copy(files.features_of(2), files.features_of(1)).unwrap();
        assert!(files.known(&line, 5).unwrap_err().contains("features of 2026-03-03"));
    }

    #[test]
    fn a_missing_file_passes_unseen_because_nothing_is_learned_from_it() {
        let files = Files::new(9);
        let line = LINE.replace("[size]", "[size], inputs: ['predictions[first]']");
        let line = recipe(&[("line", &line), ("first", FORMULA)]);
        for at in 0..=5 {
            files.archive().score(&line.others[0], day(at)).unwrap();
        }
        let lacks = |recipe: &Recipe, file: PathBuf, day_of: &str| {
            let hidden = files.0.join("hidden");
            fs::rename(&file, &hidden).unwrap();
            let fault = files.archive().score(recipe, day(5)).unwrap_err().to_string();
            assert!(fault.contains(&format!("lacks a file of {day_of}")), "{fault}");
            fs::rename(&hidden, &file).unwrap();
        };
        // The result of 2026-03-06 isn't there yet, and a formula learns from no day.
        lacks(&line, files.archive().scores_of(&line.others[0], day(4)), DAYS[4]);
        lacks(&line.others[0], files.features_of(3), DAYS[3]);
        lacks(&line.others[0], files.features_of(5), DAYS[5]);
        assert!(files.archive().score(&line.others[0], day(5)).is_ok());
    }

    #[test]
    fn an_endless_number_passes_for_a_gap_or_a_day_for_a_number_or_as_many_gaps_as_allowed_are_too_many() {
        let files = Files::new(1);
        files.features(1, &[1, 2, 3], |n| if n == 2 { f64::NEG_INFINITY } else { 0.0 });
        assert!(files.archive().features(day(1), &[MOVED.into()]).is_err());
        // Read as numbers these would be days since 1970.
        assert!(files.archive().features(day(1), &["trading_day".into()]).is_err());
        let line = LINE.replace("{features", "{max_incomplete_row_ratio: 0.29, features");
        let line = recipe(&[("line", &line)]);
        assert!(enough(29, 100, &line).is_ok() && enough(30, 100, &line).is_err());
    }

    #[test]
    #[ignore = "needs the Python of model/, as `make check-model` sets it up"]
    fn the_two_programs_understand_each_other_no_more() {
        let files = Files::new(9);
        let unsure = LINE.replace("kind: ols", "kind: bayesian_ridge, max_iter: 300, tol: 0.001");
        for (name, spec, spread) in [("line", LINE, false), ("unsure", unsure.as_str(), true)] {
            let recipe = recipe(&[(name, spec)]);
            let done = files.archive().score(&recipe, day(9)).unwrap();
            assert_eq!(done, [(name.into(), 3, 8 * 3)]);
            let scores = files.archive().scores(&recipe, day(9)).unwrap().unwrap();
            // Over the days each stock earned `0.02 * n` and a little, and the line goes through that.
            assert!(scores.alpha["S3"] > scores.alpha["S2"] && scores.alpha["S2"] > scores.alpha["S1"]);
            assert!((scores.alpha["S2"] - 0.05).abs() < 0.01, "{}", scores.alpha["S2"]);
            assert_eq!(scores.spread.is_some(), spread);
        }
        let wrong = recipe(&[("wrong", &LINE.replace("kind: ols", "kind: ols, alpha: 1.0"))]);
        let fault = files.archive().score(&wrong, day(9)).unwrap_err().to_string();
        assert!(fault.contains("the model program says: the recipe"), "{fault}");
    }
}
