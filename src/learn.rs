//! What a model may learn from, and a day's scores. Every model has a recipe. Its scores for a day come from what was
//! known at that day's end: a result counts only once it is there.
//!
//! The archive is a folder:
//! - `features/DAY.parquet`: the table of `write-features`, one file for each trading day
//! - `scores/NAME/DAY.json`: what a recipe scored for that day. The file holds the recipe too, so scores of another one
//!   are never taken for its own
//! - `ne-crucible-work`: what goes to the model program and comes back. The next run clears it if this one is interrupted
//!
//! A run makes nothing else. A model and the table it learned from can be made again from the archive at any time, so
//! neither is kept, and no run depends on what an earlier one left behind.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Fault,
    calendar::Date,
    model::{self, Scores},
    recorded,
};

/// How each stock moved in a session, in logarithms, with splits and dividends taken out.
const MOVED: &str = "return_1d_log_return";
const LABEL: &str = "label";
const WORK: &str = "ne-crucible-work";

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
    /// The recipes behind `inputs`, by name.
    #[serde(skip)]
    others: Vec<(String, Recipe)>,
    /// The whole recipe with those that it learns from, as text. Scores are from the same recipe if this is the same.
    #[serde(skip)]
    said: String,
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

/// A recipe that was scored, for the log line: its name, the number of stocks, and the number of rows it learned from.
pub type Scored = (String, usize, usize);

impl Archive {
    pub fn new(folder: &Path, recipes: &Path, program: &Path) -> Self {
        Self {
            folder: folder.into(),
            recipes: recipes.into(),
            program: program.into(),
        }
    }

    /// Scores the day's stocks by this recipe, and before that by those it learns from. Scores that are there already
    /// are made again and must be the same.
    pub fn score(&self, name: &str, day: Date) -> Result<Vec<Scored>, Fault> {
        self.score_alone(name, day).map_err(|found| match found {
            Fault::Input(_) | Fault::Rule(_) | Fault::Solver(_) => found,
            Fault::File(found) => Fault::Input(format!("a file can't be used: {:?}", found.kind())),
            // A library's own words can quote a file.
            Fault::Json(_) | Fault::Yaml(_) | Fault::Parquet(_) | Fault::Arrow(_) => fault("a file can't be read"),
        })
    }

    fn score_alone(&self, name: &str, day: Date) -> Result<Vec<Scored>, Fault> {
        if !day.is_trading_day()? {
            return Err(fault("scores are for a trading day"));
        }
        // The system ends the lock with this run, also if it dies.
        let locked = fs::File::open(&self.folder)?;
        locked
            .try_lock()
            .map_err(|_| fault("the archive can't be locked: another run may use it"))?;
        let recipe = self.recipe(name, &mut Vec::new())?;
        let first = self.first(day)?;
        // Only in a folder that is an archive, and only what is named as ours.
        let work = self.folder.join(WORK);
        if work.try_exists()? {
            fs::remove_dir_all(&work)?;
        }
        let mut done = Vec::new();
        self.score_after(name, &recipe, first, day, &mut done)?;
        Ok(done)
    }

    fn score_after(
        &self,
        name: &str,
        recipe: &Recipe,
        first: Date,
        day: Date,
        done: &mut Vec<Scored>,
    ) -> Result<(), Fault> {
        for (name, other) in &recipe.others {
            self.score_after(name, other, first, day, done)?;
        }
        if done.iter().any(|(other, ..)| other == name) {
            return Ok(());
        }
        let mut rows = self
            .rows(recipe, day)?
            .ok_or_else(|| fault("the day has no features"))?;
        let all = rows.len();
        rows.retain(|_, values| values.iter().all(|value| value.is_finite()));
        enough(all - rows.len(), all, recipe)?;
        let (scores, learned) = if recipe.estimator.kind == "fixed_linear" {
            let alpha = formula(recipe, &rows)?;
            (Scores { alpha, spread: None }, 0)
        } else {
            let (table, learned) = self.table(recipe, first, day)?;
            (self.ask(&table, recipe, &rows)?, learned)
        };
        done.push((name.into(), scores.alpha.len(), learned));
        if let Some(before) = self.scores(name, &recipe.said, day)? {
            if before != scores {
                return Err(fault("the day has other scores already"));
            }
            return Ok(());
        }
        let file = self.scores_of(name, day);
        file.parent().map_or(Ok(()), fs::create_dir_all)?;
        model::write_scores(&file, &day.to_string(), scores, &recipe.said)
    }

    fn scores_of(&self, name: &str, day: Date) -> PathBuf {
        self.folder.join("scores").join(name).join(format!("{day}.json"))
    }

    /// A recipe's scores for a day, or nothing if there is no file. A file that is there must be right.
    fn scores(&self, name: &str, said: &str, day: Date) -> Result<Option<Scores>, Fault> {
        let file = self.scores_of(name, day);
        if !file.try_exists()? {
            return Ok(None);
        }
        let scores = model::read_scores_by(said, &file, &day.to_string());
        Ok(Some(scores.map_err(|_| {
            Fault::Input(format!("the scores of {day} can't be used, or are from another recipe"))
        })?))
    }

    /// Reads a recipe and those that it learns from. `asking` are the ones that ask for it.
    fn recipe(&self, name: &str, asking: &mut Vec<String>) -> Result<Recipe, Fault> {
        #[derive(Deserialize)]
        struct File {
            name: String,
            spec: Value,
        }
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
            return Err(fault("a recipe's name has only letters, digits and _"));
        }
        if asking.iter().any(|other| other == name) {
            return Err(fault("a recipe learns from itself"));
        }
        // By way of a value, which refuses a key that is there twice.
        let text: serde_yaml_ng::Value =
            serde_yaml_ng::from_slice(&fs::read(self.recipes.join(format!("{name}.yaml")))?)
                .map_err(|_| fault("a recipe isn't YAML"))?;
        let file: File = serde_yaml_ng::from_value(text).map_err(|_| fault("a recipe has no name and spec"))?;
        if file.name != name {
            return Err(fault("a recipe has another name than its file"));
        }
        let mut recipe: Recipe =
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
        asking.push(name.into());
        for input in &recipe.inputs {
            let other = input
                .strip_prefix("predictions[")
                .and_then(|input| input.strip_suffix(']'));
            let other = other.ok_or_else(|| fault("an input isn't predictions[NAME]"))?;
            recipe.others.push((other.into(), self.recipe(other, asking)?));
        }
        asking.pop();
        let others: BTreeMap<_, _> = recipe.others.iter().map(|(name, other)| (name, &other.said)).collect();
        recipe.said = json!({"spec": file.spec, "learns from": others}).to_string();
        Ok(recipe)
    }

    /// The recipe's columns for each stock that the day has. Nothing if a file of the day isn't there, but every file
    /// that is there must be right.
    fn rows(&self, recipe: &Recipe, day: Date) -> Result<Option<Rows>, Fault> {
        let mut rows = self.features(day, &recipe.features)?;
        for (name, other) in &recipe.others {
            let scores = self.scores(name, &other.said, day)?;
            if let (Some(rows), Some(scores)) = (&mut rows, &scores) {
                for (ticker, values) in rows {
                    values.push(scores.alpha.get(ticker).copied().unwrap_or(f64::NAN));
                }
            } else {
                rows = None;
            }
        }
        Ok(rows)
    }

    /// These columns for each stock, or nothing if the day has no file.
    fn features(&self, day: Date, columns: &[String]) -> Result<Option<Rows>, Fault> {
        let file = self.features_of(day);
        if !file.try_exists()? {
            return Ok(None);
        }
        let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
        // The fault of this one names a column, which the recipe chose.
        let read = recorded::rows(&file, &["ticker", "trading_day"], &columns)
            .map_err(|_| Fault::Input(format!("the features of {day} can't be read, or lack a column")))?;
        let all = read.len();
        if read
            .iter()
            .any(|(words, _)| words[0].trim().is_empty() || words[1] != day.to_string())
        {
            return Err(Fault::Input(format!(
                "the features of {day} have a row without a stock or of another day"
            )));
        }
        if read
            .iter()
            .any(|(_, values)| values.iter().any(|value| value.is_infinite()))
        {
            return Err(Fault::Input(format!("the features of {day} have an endless number")));
        }
        let rows: Rows = read
            .into_iter()
            .map(|(mut words, values)| (words.remove(0), values))
            .collect();
        if rows.len() != all || rows.is_empty() {
            return Err(Fault::Input(format!(
                "the features of {day} have no stock, or one twice"
            )));
        }
        Ok(Some(rows))
    }

    fn features_of(&self, day: Date) -> PathBuf {
        self.folder.join("features").join(format!("{day}.parquet"))
    }

    /// The rows that a model may learn from: today's stocks on each earlier day whose result is there. A recipe learns
    /// anew only on every so many sessions, counted since the calendar begins, and until then sees nothing newer.
    fn table(&self, recipe: &Recipe, first: Date, day: Date) -> Result<(Vec<u8>, usize), Fault> {
        let count = day.sessions()?;
        let mut sessions = Vec::new();
        let mut at = first;
        while at <= day {
            if at.is_trading_day()? {
                sessions.push(at);
            }
            at = at.next();
        }
        sessions.truncate(sessions.len().saturating_sub(count % recipe.refit_cadence_trading_days));
        let today = self
            .features(day, &[])?
            .ok_or_else(|| fault("the day has no features"))?;
        let names: Vec<String> = today.into_keys().collect();
        let moved = sessions
            .iter()
            .map(|session| Ok(self.features(*session, &[MOVED.into()])?.unwrap_or_default()))
            .collect::<Result<Vec<_>, Fault>>()?;
        let ahead = recipe.label_horizon_trading_days;
        let settled = sessions.len().saturating_sub(ahead);
        let mut columns = vec![Vec::new(); recipe.columns().len() + 1];
        let mut days = 0;
        for (at, session) in sessions[..settled].iter().enumerate() {
            // A day that isn't in the archive has no rows, and that counts as rows with a gap.
            let rows = self.rows(recipe, *session)?.unwrap_or_default();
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

    /// The first day in the archive.
    fn first(&self, day: Date) -> Result<Date, Fault> {
        let mut first = day;
        for entry in fs::read_dir(self.folder.join("features"))? {
            let name = entry?.file_name();
            if let Some(name) = name.to_str().and_then(|name| name.strip_suffix(".parquet")) {
                first = first.min(Date::parse(name)?);
            }
        }
        Ok(first)
    }

    /// Has `model.py` learn from a table and score these rows.
    fn ask(&self, table: &[u8], recipe: &Recipe, rows: &Rows) -> Result<Scores, Fault> {
        let work = self.folder.join(WORK);
        fs::create_dir(&work)?;
        let [asked, learn, ask, out] = ["recipe", "learn", "ask", "scores"].map(|name| work.join(name));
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
        fs::remove_dir_all(&work)?;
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

fn enough(gaps: usize, all: usize, recipe: &Recipe) -> Result<(), Fault> {
    // Divided, because 0.29 * 100 is a little less than 29.
    if gaps == all || gaps as f64 / all as f64 > recipe.max_incomplete_row_ratio {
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
         refit_cadence_trading_days: 1, training_window: {kind: expanding, min_trading_days: 3}}";

    fn day(at: usize) -> Date {
        Date::parse(DAYS[at]).unwrap()
    }

    /// Stock `n` has the size `n` and moves by `0.01 * n` on day `at`, plus `at / 1000`.
    fn moved(n: usize, at: usize) -> f64 {
        0.01 * n as f64 + at as f64 / 1000.0
    }

    struct Files(PathBuf);

    impl Drop for Files {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    impl Files {
        fn new(last: usize) -> Self {
            let files = Self(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
            for folder in ["features", "yaml"] {
                fs::create_dir_all(files.0.join(folder)).unwrap();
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
                        .map(|n| Some(of(*n)).filter(|v| !v.is_nan()))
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
            let file = self.0.join("features").join(format!("{}.parquet", DAYS[at]));
            fs::write(file, model::parquet(fields, arrays).unwrap()).unwrap();
        }

        fn recipe(&self, name: &str, spec: &str) {
            let file = self.0.join("yaml").join(format!("{name}.yaml"));
            fs::write(file, format!("name: {name}\nspec: {spec}\n")).unwrap();
        }

        fn archive(&self) -> Archive {
            let program = Path::new(env!("CARGO_MANIFEST_DIR")).join("model");
            Archive::new(&self.0, &self.0.join("yaml"), &program)
        }

        fn table(&self, at: usize) -> Result<Vec<Vec<f64>>, Fault> {
            let archive = self.archive();
            let (table, rows) = archive.table(&archive.recipe("line", &mut Vec::new())?, day(0), day(at))?;
            let file = self.0.join("read");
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
        files.recipe(
            "line",
            &LINE.replace("cadence_trading_days: 1", "cadence_trading_days: 3"),
        );
        // 2026-03-06 is session 546 since 2024 began, so the recipe learns on it and on 2026-03-11.
        assert_eq!(day(4).sessions().unwrap(), 546);
        let rows = [4, 5, 6, 7, 8].map(|at| files.table(at).unwrap().len());
        assert_eq!(rows, [9, 9, 9, 18, 18]);
    }

    #[test]
    fn scores_of_another_recipe_or_day_are_taken_for_its_own() {
        let files = Files::new(2);
        files.recipe("first", FORMULA);
        files.archive().score("first", day(1)).unwrap();
        files.recipe("first", &format!("{FORMULA} # only words"));
        files.archive().score("first", day(1)).unwrap();
        // Another one with the same scores is still another one.
        files.recipe(
            "first",
            &FORMULA.replace("cadence_trading_days: 2", "cadence_trading_days: 3"),
        );
        assert!(files.archive().score("first", day(1)).is_err());
        files.recipe("first", FORMULA);
        fs::copy(
            files.archive().scores_of("first", day(1)),
            files.archive().scores_of("first", day(2)),
        )
        .unwrap();
        assert!(files.archive().score("first", day(2)).is_err());
    }

    #[test]
    fn a_past_file_that_is_wrong_passes_for_a_gap() {
        let files = Files::new(9);
        files.recipe("first", FORMULA);
        files.recipe(
            "line",
            &LINE.replace("[size]", "[size], inputs: ['predictions[first]']"),
        );
        for at in 0..=5 {
            files.archive().score("first", day(at)).unwrap();
        }
        let archive = files.archive();
        let table = || {
            archive
                .table(&archive.recipe("line", &mut Vec::new()).unwrap(), day(0), day(5))
                .map(|(_, rows)| rows)
        };
        // `first` says the same as `size`, but for the line that they lie on.
        assert_eq!(table().unwrap(), 12);
        // The day has no features any more, so its scores are of no use. They are looked at all the same.
        fs::remove_file(archive.features_of(day(1))).unwrap();
        let gap = table().unwrap_err().to_string();
        assert!(gap.contains("too few days"), "{gap}");
        fs::write(archive.scores_of("first", day(1)), "{}").unwrap();
        assert!(table().unwrap_err().to_string().contains("scores of 2026-03-03"));
        fs::copy(archive.features_of(day(2)), archive.features_of(day(1))).unwrap();
        assert!(table().unwrap_err().to_string().contains("features of 2026-03-03"));
    }

    #[test]
    fn scores_stay_good_when_a_recipe_far_behind_them_changes() {
        let files = Files::new(1);
        files.recipe("first", FORMULA);
        let on = |name: &str| {
            FORMULA
                .replace("features: [size]", &format!("inputs: ['predictions[{name}]']"))
                .replace("{size:", &format!("{{'predictions[{name}]':"))
        };
        files.recipe("second", &on("first"));
        files.recipe("third", &on("second"));
        files.archive().score("third", day(1)).unwrap();
        files.recipe("first", &FORMULA.replace("2.0", "3.0"));
        let archive = files.archive();
        let third = archive.recipe("third", &mut Vec::new()).unwrap();
        fs::remove_dir_all(files.0.join("scores/first")).unwrap();
        assert!(archive.rows(&third, day(1)).is_err());
    }

    #[test]
    fn a_folder_that_is_no_archive_loses_something() {
        let files = Files::new(1);
        files.recipe("first", FORMULA);
        let ours = files.0.join(WORK);
        fs::create_dir(&ours).unwrap();
        fs::rename(files.0.join("features"), files.0.join("another")).unwrap();
        assert!(files.archive().score("first", day(1)).is_err() && ours.exists());
        fs::rename(files.0.join("another"), files.0.join("features")).unwrap();
        // What an interrupted run left there goes.
        assert!(files.archive().score("first", day(1)).is_ok() && !ours.exists());
    }

    #[test]
    fn an_endless_number_passes_for_a_gap_or_as_many_gaps_as_allowed_are_too_many() {
        let files = Files::new(1);
        files.features(1, &[1, 2, 3], |n| if n == 2 { f64::NEG_INFINITY } else { 0.0 });
        assert!(files.archive().features(day(1), &[MOVED.into()]).is_err());
        files.recipe(
            "line",
            &LINE.replace("{features", "{max_incomplete_row_ratio: 0.29, features"),
        );
        let recipe = files.archive().recipe("line", &mut Vec::new()).unwrap();
        assert!(enough(29, 100, &recipe).is_ok() && enough(30, 100, &recipe).is_err());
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
    fn two_runs_clear_the_folder_of_each_other() {
        let files = Files::new(1);
        files.recipe("first", FORMULA);
        let other = fs::File::open(&files.0).unwrap();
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
            assert!(files.archive().recipe(&name, &mut Vec::new()).is_err(), "{to}");
        }
    }

    const FORMULA: &str = "{features: [size], estimator: {kind: fixed_linear, weights: {size: 2.0}, intercept: 1.0}, \
         label_horizon_trading_days: 2, refit_cadence_trading_days: 2, \
         training_window: {kind: expanding, min_trading_days: 1}}";

    #[test]
    fn a_recipe_is_scored_after_the_ones_that_learn_from_it_or_differently_the_second_time() {
        let files = Files::new(1);
        files.recipe("first", FORMULA);
        let second = FORMULA.replace("features: [size]", "inputs: ['predictions[first]']");
        files.recipe("second", &second.replace("{size:", "{'predictions[first]':"));
        let score = || files.archive().score("second", day(1));
        assert_eq!(score().unwrap(), [("first".into(), 3, 0), ("second".into(), 3, 0)]);
        let scores = model::read_scores(&files.archive().scores_of("second", day(1)), DAYS[1]).unwrap();
        // 2 * (2 * 3 + 1) + 1
        assert!(close(scores.alpha["S3"], 15.0));
        assert!(score().is_ok());
        files.features(1, &[1], |n| moved(n, 1));
        assert!(score().unwrap_err().to_string().contains("other scores"));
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
            assert_eq!(done, [(name.into(), 3, 8 * 3)]);
            assert!(!files.0.join(WORK).exists());
            let scores = model::read_scores(&files.archive().scores_of(name, day(9)), DAYS[9]).unwrap();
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
