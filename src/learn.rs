//! What a model may learn from, and a day's scores. Every model has a recipe. Its scores for a day come from what was
//! known at that day's end: a result counts only once it is there.
//!
//! The archive is a folder:
//! - `features/DAY.parquet`: the table of `write-features`, one file for each trading day
//! - `scores/NAME/DAY.json`: what the recipe scored for that day, read by `model::read_scores`, and beside them `recipe.json`, the
//!   `spec` of the recipe that they are from
//! - `learned/NAME/DAY.parquet`: the table that it learns from, from the end of that day until the next one
//!
//! Nothing in it is ever written over. A model is never kept, because `model/model.py` makes the same one from the same
//! table again.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    Fault,
    calendar::Date,
    model::{self, Scores},
    recorded,
};

/// How each stock moved in a session, in logarithms, with splits and dividends taken out.
const MOVED: &str = "return_1d_log_return";
const LABEL: &str = "label";
/// Beside a recipe's scores: the recipe that they are from.
const RECIPE: &str = "recipe.json";

fn fault(text: &str) -> Fault {
    Fault::Input(text.into())
}

/// What a model learns, from what, and how often.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    /// Columns of the features table.
    #[serde(default)]
    features: Vec<String>,
    /// Scores of other recipes, as `predictions[NAME]`.
    #[serde(default)]
    inputs: Vec<String>,
    #[serde(default)]
    target: Target,
    estimator: Estimator,
    label_horizon_trading_days: usize,
    refit_cadence_trading_days: usize,
    training_window: Window,
    #[serde(default = "a_tenth")]
    max_incomplete_row_ratio: f64,
    /// How models are compared. That is no matter of a day's scores.
    #[serde(rename = "cpcv")]
    _compared: Option<Value>,
}

fn a_tenth() -> f64 {
    0.1
}

#[derive(Deserialize, Default, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Target {
    /// What the stock earns over the horizon.
    #[default]
    ForwardReturn,
    /// How far it moves, up or down.
    AbsForwardReturn,
}

#[derive(Deserialize)]
struct Estimator {
    kind: String,
    #[serde(flatten)]
    params: BTreeMap<String, Value>,
}

/// A formula that nothing has to be learned for.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Formula {
    weights: BTreeMap<String, f64>,
    intercept: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    #[serde(rename = "kind")]
    _kind: WindowKind,
    min_trading_days: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WindowKind {
    /// Everything since the archive began.
    Expanding,
}

impl Recipe {
    /// The other recipes that this one learns from.
    fn others(&self) -> Result<Vec<&str>, Fault> {
        fn name(input: &str) -> Option<&str> {
            input.strip_prefix("predictions[")?.strip_suffix(']')
        }
        let names: Option<_> = self.inputs.iter().map(|input| name(input)).collect();
        names.ok_or_else(|| fault("an input isn't predictions[NAME]"))
    }

    fn columns(&self) -> Vec<&str> {
        self.features.iter().chain(&self.inputs).map(String::as_str).collect()
    }
}

/// For each stock its values, in the order of the recipe's columns. NaN where there is none.
type Rows = BTreeMap<String, Vec<f64>>;

pub struct Archive {
    folder: PathBuf,
    recipes: PathBuf,
    /// The folder of `model.py`, with its Python in `.venv`.
    program: PathBuf,
}

/// What came of a run, for its log line.
#[derive(Debug, Default, PartialEq)]
pub struct Done {
    /// The recipes that were scored, with the number of stocks. One whose scores for the day are there isn't scored again.
    pub scored: Vec<(String, usize)>,
    /// The recipes that got a new table to learn from, with its number of rows.
    pub learned: Vec<(String, usize)>,
}

impl Archive {
    pub fn new(folder: &Path, recipes: &Path, program: &Path) -> Self {
        Self {
            folder: folder.into(),
            recipes: recipes.into(),
            program: program.into(),
        }
    }

    /// Scores the day's stocks by this recipe, and before that by those it learns from.
    pub fn score(&self, name: &str, day: Date) -> Result<Done, Fault> {
        self.score_alone(name, day).map_err(|found| match found {
            Fault::Input(_) | Fault::Rule(_) | Fault::Solver(_) => found,
            Fault::File(found) => Fault::Input(format!("a file can't be used: {:?}", found.kind())),
            // A library's own words can quote a file.
            Fault::Json(_) | Fault::Yaml(_) | Fault::Parquet(_) | Fault::Arrow(_) => fault("a file can't be read"),
        })
    }

    fn score_alone(&self, name: &str, day: Date) -> Result<Done, Fault> {
        if !day.is_trading_day()? {
            return Err(fault("scores are for a trading day"));
        }
        // Two runs at a time could both learn anew. The system ends the lock with this run, also if it dies.
        let locked = fs::File::open(&self.folder)?;
        locked
            .try_lock()
            .map_err(|_| fault("the archive can't be locked: another run may use it"))?;
        let mut done = Done::default();
        self.score_after(name, day, &mut Vec::new(), &mut done)?;
        Ok(done)
    }

    fn score_after(&self, name: &str, day: Date, asking: &mut Vec<String>, done: &mut Done) -> Result<(), Fault> {
        if asking.iter().any(|other| other == name) {
            return Err(fault("a recipe learns from itself"));
        }
        let (recipe, spec) = self.recipe(name)?;
        asking.push(name.into());
        for other in recipe.others()? {
            self.score_after(other, day, asking, done)?;
        }
        asking.pop();
        if self.is_scored(name, day)? {
            self.scores(name, day)?;
            return Ok(());
        }

        let mut rows = self.rows(&recipe, day)?;
        let all = rows.len();
        rows.retain(|_, values| values.iter().all(|value| value.is_finite()));
        enough(all - rows.len(), all, &recipe)?;
        let (scores, table) = if recipe.estimator.kind == "fixed_linear" {
            let alpha = formula(&recipe, &rows)?;
            (Scores { alpha, spread: None }, None)
        } else {
            let (table, learned) = self.learned(name, &recipe, day)?;
            (self.ask(&table, &recipe, &rows)?, learned.map(|rows| (table, rows)))
        };

        scores.check()?;
        // Only what worked is kept, so a recipe that doesn't can still be corrected under its name.
        let folder = self.of("scores", name);
        fs::create_dir_all(&folder)?;
        if !folder.join(RECIPE).try_exists()? {
            model::save(&folder.join(RECIPE), &serde_json::to_vec(&spec)?)?;
        }
        if let Some((table, rows)) = table {
            let folder = self.of("learned", name);
            fs::create_dir_all(&folder)?;
            model::save(&folder.join(format!("{day}.parquet")), &table)?;
            done.learned.push((name.into(), rows));
        }
        done.scored.push((name.into(), scores.alpha.len()));
        model::write_scores(&folder.join(format!("{day}.json")), &day.to_string(), scores)
    }

    fn of(&self, what: &str, name: &str) -> PathBuf {
        self.folder.join(what).join(name)
    }

    fn is_scored(&self, name: &str, day: Date) -> Result<bool, Fault> {
        Ok(self.of("scores", name).join(format!("{day}.json")).try_exists()?)
    }

    fn scores(&self, name: &str, day: Date) -> Result<BTreeMap<String, f64>, Fault> {
        let file = self.of("scores", name).join(format!("{day}.json"));
        let scores = model::read_scores(&file, &day.to_string());
        Ok(scores
            .map_err(|_| Fault::Input(format!("the scores of {day} can't be used")))?
            .alpha)
    }

    /// Reads a recipe. A recipe that changes is another one and needs another name, or its past scores wouldn't be its own.
    fn recipe(&self, name: &str) -> Result<(Recipe, Value), Fault> {
        #[derive(Deserialize)]
        struct File {
            name: String,
            spec: Value,
        }
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
            return Err(fault("a recipe's name has only letters, digits and _"));
        }
        // By way of a value, which refuses a key that is there twice.
        let text: serde_yaml_ng::Value =
            serde_yaml_ng::from_slice(&fs::read(self.recipes.join(format!("{name}.yaml")))?)
                .map_err(|_| fault("a recipe isn't YAML"))?;
        let file: File = serde_yaml_ng::from_value(text).map_err(|_| fault("a recipe has no name and spec"))?;
        if file.name != name {
            return Err(fault("a recipe has another name than its file"));
        }
        let past = self.of("scores", name);
        if past.try_exists()? {
            let first = fs::read(past.join(RECIPE)).map_err(|_| fault("past scores don't have their recipe"))?;
            if serde_json::from_slice::<Value>(&first).ok().as_ref() != Some(&file.spec) {
                return Err(fault("past scores are from another recipe: give this one another name"));
            }
        }
        let recipe: Recipe =
            serde_json::from_value(file.spec.clone()).map_err(|_| fault("a recipe says something that isn't built"))?;
        let columns = recipe.columns();
        if columns.is_empty() || columns.iter().collect::<BTreeSet<_>>().len() != columns.len() {
            return Err(fault("a recipe has no columns, or one twice"));
        }
        if recipe.label_horizon_trading_days == 0
            || recipe.refit_cadence_trading_days == 0
            || !(0.0..1.0).contains(&recipe.max_incomplete_row_ratio)
        {
            return Err(fault("a recipe has a number that it can't have"));
        }
        Ok((recipe, file.spec))
    }

    /// The recipe's columns for each stock that the day has.
    fn rows(&self, recipe: &Recipe, day: Date) -> Result<Rows, Fault> {
        let mut rows = self.features(day, &recipe.features)?;
        for other in recipe.others()? {
            let scores = self.scores(other, day)?;
            for (ticker, values) in &mut rows {
                values.push(scores.get(ticker).copied().unwrap_or(f64::NAN));
            }
        }
        Ok(rows)
    }

    fn features(&self, day: Date, columns: &[String]) -> Result<Rows, Fault> {
        let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
        // The fault of this one names a column, which the recipe chose.
        let read = recorded::rows(&self.features_of(day), &["ticker", "trading_day"], &columns)
            .map_err(|_| Fault::Input(format!("the features of {day} can't be read, or lack a column")))?;
        let all = read.len();
        if read.iter().any(|(words, _)| words[1] != day.to_string()) {
            return Err(fault("a day's features are of another day"));
        }
        let rows: Rows = read
            .into_iter()
            .map(|(mut words, values)| (words.remove(0), values))
            .collect();
        if rows.len() != all || rows.is_empty() {
            return Err(fault("a day's features have no stock, or one twice"));
        }
        Ok(rows)
    }

    fn features_of(&self, day: Date) -> PathBuf {
        self.folder.join("features").join(format!("{day}.parquet"))
    }

    /// What the day's model learns from: the newest table, unless the recipe says that it is time for another. Then also
    /// the number of its rows.
    fn learned(&self, name: &str, recipe: &Recipe, day: Date) -> Result<(Vec<u8>, Option<usize>), Fault> {
        let folder = self.of("learned", name);
        for at in self.sessions(day)?.iter().rev().take(recipe.refit_cadence_trading_days) {
            let table = folder.join(format!("{at}.parquet"));
            if table.try_exists()? {
                return Ok((fs::read(table)?, None));
            }
        }
        let (table, rows) = self.table(recipe, day)?;
        Ok((table, Some(rows)))
    }

    /// The rows that a model may learn from at the end of `day`: today's stocks on each earlier day whose result is there.
    fn table(&self, recipe: &Recipe, day: Date) -> Result<(Vec<u8>, usize), Fault> {
        let sessions = self.sessions(day)?;
        let names: Vec<String> = self.features(day, &[])?.into_keys().collect();
        let moved = sessions
            .iter()
            .map(|session| match self.features_of(*session).try_exists()? {
                true => self.features(*session, &[MOVED.into()]),
                false => Ok(Rows::new()),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let ahead = recipe.label_horizon_trading_days;
        let settled = sessions.len().saturating_sub(ahead);
        let mut columns = vec![Vec::new(); recipe.columns().len() + 1];
        let mut days = 0;
        for (at, session) in sessions[..settled].iter().enumerate() {
            // A day that isn't in the archive has no rows, and that counts as rows with a gap.
            let there = !moved[at].is_empty() && self.scored(recipe, *session)?;
            let rows = if there {
                self.rows(recipe, *session)?
            } else {
                Rows::new()
            };
            let before = columns[0].len();
            for name in &names {
                let Some(values) = rows.get(name) else { continue };
                // From the close of the session to the one `ahead` sessions later. A split doesn't show in it.
                let sum: f64 = moved[at + 1..=at + ahead]
                    .iter()
                    .map(|moved| moved.get(name).map_or(f64::NAN, |values| values[0]))
                    .sum();
                let earned = sum.exp_m1();
                let label = match recipe.target {
                    Target::ForwardReturn => earned,
                    Target::AbsForwardReturn => earned.abs(),
                };
                if label.is_finite() && values.iter().all(|value| value.is_finite()) {
                    for (column, value) in columns.iter_mut().zip(values.iter().chain([&label])) {
                        column.push(*value);
                    }
                }
            }
            days += usize::from(columns[0].len() > before);
        }
        if days < recipe.training_window.min_trading_days {
            return Err(fault("the archive has too few days whose result is there"));
        }
        let rows = columns[0].len();
        enough(settled * names.len() - rows, settled * names.len(), recipe)?;
        if columns
            .iter()
            .any(|column| column.iter().all(|value| *value == column[0]))
        {
            return Err(fault(
                "a column is the same in every row, so nothing can be learned from it",
            ));
        }
        let named: Vec<(&str, Vec<f64>)> = recipe.columns().into_iter().chain([LABEL]).zip(columns).collect();
        Ok((model::numbers(&named)?, rows))
    }

    fn scored(&self, recipe: &Recipe, day: Date) -> Result<bool, Fault> {
        for other in recipe.others()? {
            if !self.is_scored(other, day)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Every trading day from the first in the archive to this one.
    fn sessions(&self, day: Date) -> Result<Vec<Date>, Fault> {
        let mut first = day;
        for entry in fs::read_dir(self.folder.join("features"))? {
            let name = entry?.file_name();
            if let Some(name) = name.to_str().and_then(|name| name.strip_suffix(".parquet")) {
                first = first.min(Date::parse(name)?);
            }
        }
        let mut sessions = Vec::new();
        while first <= day {
            if first.is_trading_day()? {
                sessions.push(first);
            }
            first = first.next();
        }
        Ok(sessions)
    }

    /// Has `model.py` learn from a table and score these rows.
    fn ask(&self, table: &[u8], recipe: &Recipe, rows: &Rows) -> Result<Scores, Fault> {
        let work = Work::new()?;
        let [asked, learn, ask, out] = ["recipe", "learn", "ask", "scores"].map(|name| work.0.join(name));
        let said = json!({
            "kind": recipe.estimator.kind,
            "params": recipe.estimator.params,
            "columns": recipe.columns(),
        });
        model::save(&asked, &serde_json::to_vec(&said)?)?;
        model::save(&learn, table)?;
        let columns = recipe.columns().into_iter().enumerate();
        let columns: Vec<(&str, Vec<f64>)> = columns
            .map(|(at, column)| (column, rows.values().map(|values| values[at]).collect()))
            .collect();
        model::save(&ask, &model::numbers(&columns)?)?;
        let ended = Command::new(self.program.join(".venv/bin/python"))
            .arg(self.program.join("model.py"))
            .args([&asked, &learn, &ask, &out])
            .output()
            .map_err(|fault| Fault::Input(format!("the model program can't be started: {:?}", fault.kind())))?;
        if !ended.status.success() {
            // Only with 3 it ends in its own words, which hold no value from a file.
            let words = String::from_utf8_lossy(&ended.stderr);
            return Err(match words.lines().collect::<Vec<_>>()[..] {
                [line] if ended.status.code() == Some(3) => Fault::Input(format!("the model program says: {line}")),
                _ => fault("the model program broke off"),
            });
        }
        let unsure = recipe.estimator.kind == "bayesian_ridge";
        let wanted: &[&str] = if unsure { &["score", "spread"] } else { &["score"] };
        let scores =
            recorded::rows(&out, &[], wanted).map_err(|_| fault("the model program's scores can't be read"))?;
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

/// A folder for the files that go to the model program and come back. It goes away with this value.
struct Work(PathBuf);

impl Work {
    fn new() -> Result<Self, Fault> {
        let folder = std::env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&folder)?;
        Ok(Self(folder))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        // What is left behind is only in the folder for temporary files.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn enough(gaps: usize, all: usize, recipe: &Recipe) -> Result<(), Fault> {
    if gaps == all || gaps as f64 > recipe.max_incomplete_row_ratio * all as f64 {
        return Err(fault("too many rows have a gap"));
    }
    Ok(())
}

fn formula(recipe: &Recipe, rows: &Rows) -> Result<BTreeMap<String, f64>, Fault> {
    let formula: Formula = serde_json::to_value(&recipe.estimator.params)
        .and_then(serde_json::from_value)
        .map_err(|_| fault("a formula is weights and an intercept"))?;
    let columns = recipe.columns();
    if !columns
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .eq(formula.weights.keys().map(String::as_str))
    {
        return Err(fault("a formula's weights aren't those of its columns"));
    }
    let score = |values: &Vec<f64>| {
        let parts = columns
            .iter()
            .zip(values)
            .map(|(column, value)| formula.weights[*column] * value);
        parts.sum::<f64>() + formula.intercept
    };
    Ok(rows
        .iter()
        .map(|(ticker, values)| (ticker.clone(), score(values)))
        .collect())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow::{
        array::{ArrayRef, Date32Array, Float64Array, StringArray},
        datatypes::{DataType, Field},
    };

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
         refit_cadence_trading_days: 2, training_window: {kind: expanding, min_trading_days: 3}}";

    fn day(at: usize) -> Date {
        Date::parse(DAYS[at]).unwrap()
    }

    /// Stock `n` has the size `n` and moves by `0.01 * n` on day `at`, plus `at / 1000`.
    fn moved(n: usize, at: usize) -> f64 {
        0.01 * n as f64 + at as f64 / 1000.0
    }

    struct Files(Work);

    impl Files {
        fn new(last: usize) -> Self {
            let files = Self(Work::new().unwrap());
            for folder in ["features", "yaml"] {
                fs::create_dir(files.0.0.join(folder)).unwrap();
            }
            for at in 0..=last {
                files.features(at, &[1, 2, 3], |n| moved(n, at));
            }
            files
        }

        fn features(&self, at: usize, stocks: &[usize], moved: impl Fn(usize) -> f64) {
            let number = |of: &dyn Fn(usize) -> f64| -> ArrayRef {
                Arc::new(
                    stocks
                        .iter()
                        .map(|n| Some(of(*n)).filter(|v| v.is_finite()))
                        .collect::<Float64Array>(),
                )
            };
            let tickers: StringArray = stocks.iter().map(|n| Some(format!("S{n}"))).collect();
            let fields = vec![
                Field::new("ticker", DataType::Utf8, false),
                Field::new("trading_day", DataType::Date32, false),
                Field::new("size", DataType::Float64, true),
                Field::new(MOVED, DataType::Float64, true),
            ];
            let days = Date32Array::from(vec![day(at).since_1970().unwrap(); stocks.len()]);
            let arrays = vec![
                Arc::new(tickers) as ArrayRef,
                Arc::new(days),
                number(&|n| n as f64),
                number(&moved),
            ];
            let file = self.0.0.join("features").join(format!("{}.parquet", DAYS[at]));
            fs::write(file, model::parquet(fields, arrays).unwrap()).unwrap();
        }

        fn recipe(&self, name: &str, spec: &str) {
            let file = self.0.0.join("yaml").join(format!("{name}.yaml"));
            fs::write(file, format!("name: {name}\nspec: {spec}\n")).unwrap();
        }

        fn archive(&self) -> Archive {
            let program = Path::new(env!("CARGO_MANIFEST_DIR")).join("model");
            Archive::new(&self.0.0, &self.0.0.join("yaml"), &program)
        }

        fn table(&self, at: usize) -> Result<Vec<Vec<f64>>, Fault> {
            let archive = self.archive();
            let (table, rows) = archive.table(&archive.recipe("line")?.0, day(at))?;
            let file = self.0.0.join("read");
            fs::write(&file, table)?;
            let read: Vec<Vec<f64>> = recorded::rows(&file, &[], &["size", LABEL])?
                .into_iter()
                .map(|row| row.1)
                .collect();
            assert_eq!(read.len(), rows);
            Ok(read)
        }
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-12
    }

    #[test]
    fn a_model_learns_from_a_result_that_is_not_there_yet_or_from_the_wrong_days() {
        let files = Files::new(9);
        files.recipe("line", LINE);
        let table = files.table(5).unwrap();
        // Days 0 to 3: the result of day 3 is there at the end of day 5.
        assert_eq!(table.len(), 4 * 3);
        for (row, values) in table.iter().enumerate() {
            let (at, n) = (row / 3, row % 3 + 1);
            assert!(close(values[0], n as f64));
            assert!(close(values[1], (moved(n, at + 1) + moved(n, at + 2)).exp_m1()));
        }
    }

    #[test]
    fn a_gap_is_learned_from_or_hides_that_much_is_missing() {
        let files = Files::new(9);
        files.recipe(
            "line",
            &LINE.replace("{features", "{max_incomplete_row_ratio: 0.2, features"),
        );
        // S2 has no price on day 4: the results of days 2 and 3 are not known.
        files.features(4, &[1, 2, 3], |n| if n == 2 { f64::NAN } else { moved(n, 4) });
        assert_eq!(files.table(5).unwrap().len(), 4 * 3 - 2);
        // A new stock has no past.
        files.features(5, &[1, 2, 3, 4], |n| moved(n, 5));
        assert!(files.table(5).unwrap_err().to_string().contains("gap"));
        files.features(5, &[1, 2, 3], |n| moved(n, 5));
        // A whole day that isn't there counts as well.
        fs::remove_file(files.archive().features_of(day(1))).unwrap();
        assert!(files.table(5).is_err());
    }

    #[test]
    fn a_model_learns_from_too_few_days_or_from_a_column_that_says_nothing() {
        let files = Files::new(9);
        files.recipe("line", LINE);
        assert!(files.table(3).unwrap_err().to_string().contains("too few days"));
        assert!(files.table(4).is_ok());
        for at in 0..=9 {
            files.features(at, &[2], |n| moved(n, at));
        }
        assert!(files.table(5).unwrap_err().to_string().contains("same in every row"));
    }

    #[test]
    fn a_model_learns_anew_too_early_or_too_late() {
        let files = Files::new(9);
        files.recipe("line", LINE);
        let archive = files.archive();
        let (recipe, _) = archive.recipe("line").unwrap();
        let learned = |at| archive.learned("line", &recipe, day(at)).unwrap();
        let (table, rows) = learned(4);
        assert_eq!(rows, Some(9));
        let folder = archive.of("learned", "line");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("2026-03-06.parquet"), &table).unwrap();
        // The next session is after a weekend. The one after that is as late as the recipe says.
        assert_eq!(learned(5), (table, None));
        assert_eq!(learned(6).1, Some(15));
        // And never from a table of a later day.
        assert!(archive.learned("line", &recipe, day(3)).is_err());
    }

    #[test]
    fn a_recipe_changes_and_keeps_the_past_of_its_name() {
        let files = Files::new(2);
        files.recipe("first", FORMULA);
        files.archive().score("first", day(1)).unwrap();
        files.recipe("first", &format!("{FORMULA} # only words"));
        files.archive().score("first", day(2)).unwrap();
        files.recipe("first", &FORMULA.replace("2.0", "3.0"));
        assert!(files.archive().score("first", day(2)).is_err());
        // Scores from elsewhere that don't say which recipe they are from.
        fs::create_dir_all(files.archive().of("scores", "line")).unwrap();
        files.recipe("line", LINE);
        assert!(files.archive().score("line", day(2)).is_err());
    }

    #[test]
    fn a_run_that_failed_leaves_something_behind() {
        let files = Files::new(1);
        // Both numbers are finite, but not what comes of them.
        files.recipe(
            "first",
            &FORMULA.replace("2.0", "1.0e+308").replace("1.0}", "1.0e+308}"),
        );
        assert!(files.archive().score("first", day(1)).is_err());
        files.recipe("first", FORMULA);
        assert!(files.archive().score("first", day(1)).is_ok());
    }

    #[test]
    fn files_of_another_day_are_taken_for_this_one() {
        let files = Files::new(2);
        files.recipe("first", FORMULA);
        files.archive().score("first", day(1)).unwrap();
        let scores = files.archive().of("scores", "first");
        fs::copy(scores.join("2026-03-03.json"), scores.join("2026-03-04.json")).unwrap();
        assert!(files.archive().score("first", day(2)).is_err());
        fs::copy(files.archive().features_of(day(2)), files.archive().features_of(day(0))).unwrap();
        assert!(files.archive().score("first", day(0)).is_err());
    }

    #[test]
    fn two_runs_learn_at_the_same_time() {
        let files = Files::new(1);
        files.recipe("first", FORMULA);
        let other = fs::File::open(&files.0.0).unwrap();
        other.lock().unwrap();
        assert!(files.archive().score("first", day(1)).is_err());
        other.unlock().unwrap();
        assert!(files.archive().score("first", day(1)).is_ok());
    }

    #[test]
    fn a_recipe_asks_for_what_is_not_built() {
        let files = Files::new(0);
        for (at, (from, to)) in [
            ("expanding", "rolling"),
            ("{features", "{target: another, features"),
            ("{features", "{surprise: 1, features"),
            ("[size]", "[]"),
            ("[size]", "[size, size]"),
            ("horizon_trading_days: 2", "horizon_trading_days: 0"),
            ("[size]", "[size], inputs: [other]"),
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("r{at}");
            files.recipe(&name, &LINE.replace(from, to));
            let recipe = files.archive().recipe(&name);
            assert!(recipe.is_err() || recipe.unwrap().0.others().is_err(), "{to}");
        }
    }

    const FORMULA: &str = "{features: [size], estimator: {kind: fixed_linear, weights: {size: 2.0}, intercept: 1.0}, \
         label_horizon_trading_days: 2, refit_cadence_trading_days: 2, \
         training_window: {kind: expanding, min_trading_days: 1}}";

    #[test]
    fn a_recipe_is_scored_before_the_ones_it_learns_from_or_twice() {
        let files = Files::new(1);
        files.recipe("first", FORMULA);
        let second = FORMULA.replace("features: [size]", "inputs: ['predictions[first]']");
        files.recipe("second", &second.replace("{size:", "{'predictions[first]':"));
        let done = files.archive().score("second", day(1)).unwrap();
        assert_eq!(done.scored, [("first".into(), 3), ("second".into(), 3)]);
        let read = || files.archive().scores("second", day(1)).unwrap();
        // 2 * (2 * 3 + 1) + 1
        assert!(close(read()["S3"], 15.0));
        files.features(1, &[1], |n| moved(n, 1));
        assert_eq!(files.archive().score("second", day(1)).unwrap(), Done::default());
        assert_eq!(read().len(), 3);
    }

    #[test]
    fn a_recipe_that_learns_from_itself_never_ends() {
        let files = Files::new(1);
        files.recipe("a", &FORMULA.replace("features: [size]", "inputs: ['predictions[b]']"));
        files.recipe("b", &FORMULA.replace("features: [size]", "inputs: ['predictions[a]']"));
        let fault = files.archive().score("a", day(1)).unwrap_err();
        assert!(fault.to_string().contains("itself"));
    }

    #[test]
    #[ignore = "needs the Python of model/, as `make check-model` sets it up"]
    fn the_two_programs_understand_each_other_no_more() {
        let files = Files::new(9);
        files.recipe("line", LINE);
        let unsure = LINE.replace("kind: ols", "kind: bayesian_ridge, max_iter: 300, tol: 0.001");
        files.recipe("unsure", &unsure);
        for (name, spread) in [("line", false), ("unsure", true)] {
            let done = files.archive().score(name, day(9)).unwrap();
            assert_eq!(done.learned, [(name.into(), 8 * 3)]);
            let scores = {
                let file = files.archive().of("scores", name).join("2026-03-13.json");
                model::read_scores(&file, DAYS[9]).unwrap()
            };
            // Over the days each stock earned `0.02 * n` and a little, and the line goes through that.
            assert!(scores.alpha["S3"] > scores.alpha["S2"] && scores.alpha["S2"] > scores.alpha["S1"]);
            assert!((scores.alpha["S2"] - 0.05).abs() < 0.01, "{}", scores.alpha["S2"]);
            assert_eq!(scores.spread.is_some(), spread);
        }
        files.recipe("wrong", &LINE.replace("kind: ols", "kind: ols, alpha: 1.0"));
        let fault = files.archive().score("wrong", day(9)).unwrap_err().to_string();
        assert!(fault.contains("the recipe lacks a setting"), "{fault}");
    }
}
