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
    arrow::{ArrowWriter, arrow_reader::ParquetRecordBatchReaderBuilder},
    basic::Compression,
    errors::ParquetError,
    file::{metadata::KeyValue, properties::WriterProperties},
};
use serde_json::{Value, json};

use crate::{
    Fault, alone,
    calendar::Date,
    features::MOVED,
    folds,
    model::{self, Scores},
    ranked,
    recipe::{Estimator, Folds, Recipe, Target},
    recorded,
};

const LABEL: &str = "label";
const TOO_FEW: &str = "the archive has too few days whose result is there";
/// The model program is part of this one, so both are always of one release.
const PROGRAM: &str = include_str!("../model/model.py");

/// For each stock its values, in the order of the columns asked for. NaN where there is none.
type Rows = BTreeMap<String, Vec<f64>>;

fn fault(text: &str) -> Fault {
    Fault::Input(text.into())
}

pub struct Archive {
    pub(crate) folder: PathBuf,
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
        // Two runs at once would each miss what the other writes.
        let _alone = alone(&self.folder)?;
        self.score_alone(recipe, day)
    }

    /// Scores the days this recipe still lacks, oldest first, reporting its own score for each day.
    pub fn score_missing(&self, recipe: &Recipe, mut report: impl FnMut(Date, Scored)) -> Result<(), Fault> {
        let _alone = alone(&self.folder)?;
        for day in self.to_score(recipe)? {
            let mut scored = self.score_alone(recipe, day)?;
            report(day, scored.pop().ok_or_else(|| fault("no recipe was scored"))?);
        }
        Ok(())
    }

    fn to_score(&self, recipe: &Recipe) -> Result<Vec<Date>, Fault> {
        let features = self.featured()?;
        let last = features.last().ok_or_else(|| fault("the archive has no features"))?;
        let days = unbroken(&features, last.next())?;

        // Even the last day's inputs must be there before the first day is written.
        let checked = |recipe| {
            let scored = self.scored(recipe)?;
            for &day in &scored {
                self.scores(recipe, day)?;
            }
            Ok::<_, Fault>(scored)
        };
        let scored = checked(recipe)?;
        let mut starts = Vec::new();
        let mut recipes = Vec::new();
        in_order(recipe, &mut recipes);
        recipes.pop();
        for other in recipes {
            let given = unbroken(&checked(other)?, last.next())?;
            starts.push(*given.first().ok_or_else(|| missing(days[0]))?);
        }
        let first = first_day(&days, starts.into_iter());
        let wait = match recipe.estimator {
            Estimator::Formula(..) => 0,
            Estimator::Learned { .. } => recipe.days.saturating_add(recipe.ahead).saturating_add(recipe.anew),
        };
        Ok(days
            .into_iter()
            .skip(first)
            .skip(wait)
            .filter(|day| !scored.contains(day))
            .collect())
    }

    /// Scores one day for a caller that already has the archive lock.
    pub(crate) fn score_alone(&self, recipe: &Recipe, day: Date) -> Result<Vec<Scored>, Fault> {
        let mut recipes = Vec::new();
        in_order(recipe, &mut recipes);
        let mut past = self.past(&recipes, day)?;
        let mut done = Vec::new();
        for recipe in &recipes {
            let (scores, learned) = self.make(recipe, &past)?;
            scores.check()?;
            done.push((recipe.name.clone(), scores.alpha.len(), learned));
            past.scores.entry(recipe.name.clone()).or_default().insert(day, scores);
        }
        // Everything is looked at before the first is written, so a fault in one recipe leaves nothing of the others.
        let mut new = Vec::new();
        for recipe in recipes {
            let scores = &past.scores[&recipe.name][&day];
            let file = self.scores_of(recipe, day);
            if !file.try_exists().map_err(|fault| unusable(&fault))? {
                new.push((file, recipe, scores));
            } else if self.scores(recipe, day)? != *scores {
                return Err(fault("the day has other scores already"));
            }
        }
        for (file, recipe, scores) in new {
            let folder = file.parent().map_or(Ok(()), fs::create_dir_all);
            folder.map_err(|fault| unusable(&fault))?;
            model::write_scores(&file, &day.to_string(), scores.clone(), &recipe.said)?;
        }
        Ok(done)
    }

    /// Mean rank agreement on each settled day across the folds that held it out.
    pub fn tried(&self, recipe: &Recipe) -> Result<BTreeMap<Date, f64>, Fault> {
        let Estimator::Learned { kind, params } = &recipe.estimator else {
            return Err(fault("a formula cannot be tried by cross-validation"));
        };
        let folds = recipe.folds.as_ref().ok_or_else(|| fault("the recipe has no cpcv"))?;
        let mut recipes = Vec::new();
        in_order(recipe, &mut recipes);
        let past = self.past(&recipes, None)?;
        past.tried(recipe, folds, |known, rows| self.ask(recipe, kind, params, known, rows))
    }

    /// What each day's stocks earned, for every day whose result is there.
    pub fn results(&self, recipe: &Recipe) -> Result<BTreeMap<Date, BTreeMap<String, f64>>, Fault> {
        let listed = || self.featured();
        steady(listed, |features| {
            let Some(last) = features.last() else {
                return Ok(BTreeMap::new());
            };
            let days = unbroken(features, last.next())?;
            let tables = self.tables(&days, &[MOVED.into()])?;
            let mut results = BTreeMap::new();
            for at in 0..days.len().saturating_sub(recipe.ahead) {
                let earned = |name: &String| result(recipe, &tables[at..], 0, name).map(|value| (name.clone(), value));
                results.insert(days[at], tables[at].keys().filter_map(earned).collect());
            }
            Ok(results)
        })
    }

    /// Reads all that these recipes may need, once and before anything is made of it, so nothing in it that is wrong stays
    /// unseen. If a file came or went meanwhile, nobody knows which archive that was, and it is a fault.
    fn past(&self, recipes: &[&Recipe], day: impl Into<Option<Date>>) -> Result<Past, Fault> {
        let day = day.into();
        let mut columns: Vec<String> = Vec::new();
        for recipe in recipes {
            // A result is made of the daily moves. A formula needs none.
            if let Estimator::Learned { .. } = recipe.estimator {
                columns.push(MOVED.into());
            }
            columns.extend_from_slice(&recipe.columns[..recipe.features]);
        }
        columns.sort();
        columns.dedup();
        // Those of the last recipe aren't learned from.
        let others = &recipes[..recipes.len() - 1];
        let listed = || {
            let of = |recipe: &&Recipe| self.scored(recipe);
            let scores = others.iter().map(of).collect::<Result<Vec<_>, Fault>>()?;
            Ok::<_, Fault>((self.featured()?, scores))
        };
        steady(listed, |(features, given)| {
            let day = day
                .or_else(|| features.last().copied())
                .ok_or_else(|| fault("the archive has no features"))?;
            let days = unbroken(features, day.next())?;
            if days.last() != Some(&day) {
                return Err(missing(day));
            }
            let tables = self.tables(&days, &columns)?;
            let mut scores = BTreeMap::new();
            for (recipe, days) in others.iter().zip(given) {
                let of = unbroken(days, day)?.into_iter();
                let of = of.map(|day| Ok((day, self.scores(recipe, day)?)));
                scores.insert(recipe.name.clone(), of.collect::<Result<_, Fault>>()?);
            }
            Ok(Past {
                days,
                columns: columns.clone(),
                tables,
                scores,
            })
        })
    }

    /// What the recipe says of the day's stocks, and from how many rows it learned that.
    fn make(&self, recipe: &Recipe, past: &Past) -> Result<(Scores, usize), Fault> {
        let mut rows = past.rows(recipe, past.days.len() - 1)?;
        let all = rows.len();
        rows.retain(|_, values| values.iter().all(|value| value.is_finite()));
        enough(all - rows.len(), all, recipe)?;
        Ok(match &recipe.estimator {
            Estimator::Formula(weights, start) => {
                let score = |values: &[f64]| values.iter().zip(weights).map(|(value, by)| value * by).sum::<f64>();
                let alpha = rows.iter().map(|(name, values)| (name.clone(), score(values) + start));
                let alpha = alpha.collect();
                (Scores { alpha, spread: None }, 0)
            }
            Estimator::Learned { kind, params } => {
                let known = past.known(recipe)?;
                (self.ask(recipe, kind, params, &known, &rows)?, known.labels.len())
            }
        })
    }

    /// The days that this recipe has scored.
    pub(crate) fn scored(&self, recipe: &Recipe) -> Result<BTreeSet<Date>, Fault> {
        files(&self.folder.join("scores").join(&recipe.name), ".json")
    }

    /// What this recipe has scored of each day, after a look at the whole archive up to the newest of them. From the first to
    /// the newest day that it scored no trading day may lack its features or its scores by any of these recipes.
    pub(crate) fn whole(&self, recipe: &Recipe) -> Result<BTreeMap<Date, Scores>, Fault> {
        let scored = self.scored(recipe)?;
        let (Some(first), Some(last)) = (scored.first(), scored.last()) else {
            return Ok(BTreeMap::new());
        };
        let whole = |mut days: BTreeSet<Date>| {
            let days = unbroken(&days.split_off(first), last.next())?;
            (days.first() == Some(first))
                .then_some(days)
                .ok_or_else(|| missing(*first))
        };
        whole(self.featured()?)?;
        let mut recipes = Vec::new();
        in_order(recipe, &mut recipes);
        self.past(&recipes, *last)?;
        let mut all = BTreeMap::new();
        for recipe in recipes {
            let days = whole(self.scored(recipe)?)?.into_iter();
            let read = days.map(|day| Ok((day, self.scores(recipe, day)?)));
            all = read.collect::<Result<_, Fault>>()?;
        }
        Ok(all)
    }

    /// The days that the new engine's own book has traded, without gaps.
    pub(crate) fn traded(&self) -> Result<Vec<Date>, Fault> {
        let days = files(&self.folder.join("book"), ".json")?;
        match days.last() {
            Some(last) => unbroken(&days, last.next()),
            None => Ok(Vec::new()),
        }
    }

    pub(crate) fn book_of(&self, day: Date) -> PathBuf {
        self.folder.join("book").join(format!("{day}.json"))
    }

    /// The days that have features.
    pub(crate) fn featured(&self) -> Result<BTreeSet<Date>, Fault> {
        files(&self.folder.join("features"), ".parquet")
    }

    pub(crate) fn features_of(&self, day: Date) -> PathBuf {
        self.folder.join("features").join(format!("{day}.parquet"))
    }

    pub(crate) fn scores_of(&self, recipe: &Recipe, day: Date) -> PathBuf {
        self.folder
            .join("scores")
            .join(&recipe.name)
            .join(format!("{day}.json"))
    }

    pub fn scores(&self, recipe: &Recipe, day: Date) -> Result<Scores, Fault> {
        let scores = model::read_scores_by(&recipe.said, &self.scores_of(recipe, day), &day.to_string());
        scores.map_err(|_| Fault::Input(format!("the scores of {day} can't be used, or are from another recipe")))
    }

    fn tables(&self, days: &[Date], columns: &[String]) -> Result<Vec<Rows>, Fault> {
        days.iter().map(|day| self.features(*day, columns)).collect()
    }

    /// What the recipe and all that it learns from take of the day: each column's values, one for each stock that has
    /// features. A stock without a score by a recipe that another learns from has a gap there, and so have all if that recipe
    /// didn't get to the day.
    pub(crate) fn inputs(&self, recipe: &Recipe, day: Date) -> Result<BTreeMap<String, Vec<f64>>, Fault> {
        let mut recipes = Vec::new();
        in_order(recipe, &mut recipes);
        let columns: BTreeSet<&String> = recipes.iter().flat_map(|of| &of.columns[..of.features]).collect();
        let columns: Vec<String> = columns.into_iter().cloned().collect();
        let rows = self.features(day, &columns)?;
        let values = |at: usize| rows.values().map(|row| row[at]).collect();
        let mut inputs: BTreeMap<String, Vec<f64>> =
            (0..columns.len()).map(|at| (columns[at].clone(), values(at))).collect();
        for of in recipes {
            for (column, other) in of.columns[of.features..].iter().zip(&of.others) {
                let scores = match self.scored(other)?.contains(&day) {
                    true => self.scores(other, day)?.alpha,
                    false => BTreeMap::new(),
                };
                let scored = |name: &String| scores.get(name).copied().unwrap_or(f64::NAN);
                inputs.insert(column.clone(), rows.keys().map(scored).collect());
            }
        }
        Ok(inputs)
    }

    /// These columns of the day's features for each stock.
    fn features(&self, day: Date, columns: &[String]) -> Result<Rows, Fault> {
        let file = self.features_of(day);
        let wrong = |what: &str| Fault::Input(format!("the features of {day} {what}"));
        let columns: Vec<&str> = columns.iter().map(String::as_str).collect();
        let table = fs::File::open(&file).map_err(|fault| unusable(&fault))?;
        // A recipe that takes one of the first two for a feature is refused, because no kind is right for both.
        let right = |name: &str, kind: &DataType| {
            (name != "ticker" || kind.is_string())
                // It is compared as a text, and only a day looks like one.
                && (name != "trading_day" || kind.is_string() || *kind == DataType::Date32)
                && (!columns.contains(&name) || kind.is_numeric())
        };
        let read = recorded::rows_of(table, &["ticker", "trading_day"], &columns, right)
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
        // Isolated, and without our environment, so that no setting of the machine changes a score or makes Python talk.
        let mut program = Command::new(&self.python)
            .args(["-I", "-c", PROGRAM])
            .env_clear()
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
                Some(3) => own_words(&ended.stderr),
                _ => fault("the model program broke off"),
            });
        }
        given.map_err(broken)?;
        let unread = || fault("the model program's scores can't be read");
        let table = Bytes::from(ended.stdout);
        // Which kinds of models know how sure they are, only the model program says.
        let reader = ParquetRecordBatchReaderBuilder::try_new(table.clone()).map_err(|_| unread())?;
        let unsure = reader.schema().field_with_name("spread").is_ok();
        let wanted: &[&str] = if unsure { &["score", "spread"] } else { &["score"] };
        let scores = recorded::rows_of(table, &[], wanted, |_, kind| kind.is_numeric()).map_err(|_| unread())?;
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

/// The last line, with which the model program ends. What Python itself may have written before that can quote anything.
fn own_words(said: &[u8]) -> Fault {
    let said = String::from_utf8_lossy(said);
    Fault::Input(format!(
        "the model program says: {}",
        said.lines().last().unwrap_or_default()
    ))
}

fn missing(day: Date) -> Fault {
    Fault::Input(format!("the archive lacks a file of {day}"))
}

/// What was in the archive when the run began.
struct Past {
    /// Each trading day from the first to the one that is scored.
    days: Vec<Date>,
    columns: Vec<String>,
    /// For each day its features, in the order of these columns.
    tables: Vec<Rows>,
    /// What each recipe scored for the days before, and for the day itself once that is made.
    scores: BTreeMap<String, BTreeMap<Date, Scores>>,
}

impl Past {
    /// The recipe's columns for each stock of a day.
    fn rows(&self, recipe: &Recipe, at: usize) -> Result<Rows, Fault> {
        let place = |name| self.columns.iter().position(|column| column == name);
        let places: Option<Vec<usize>> = recipe.columns[..recipe.features].iter().map(place).collect();
        let places = places.ok_or_else(|| fault("the features lack a column"))?;
        let of = |other: &Recipe| self.scores.get(&other.name)?.get(&self.days[at]);
        let others: Option<Vec<&Scores>> = recipe.others.iter().map(of).collect();
        let others = others.ok_or_else(|| missing(self.days[at]))?;
        let rows = self.tables[at].iter().map(|(name, all)| {
            let scored = |of: &&Scores| of.alpha.get(name).copied().unwrap_or(f64::NAN);
            let values = places.iter().map(|at| all[*at]).chain(others.iter().map(scored));
            (name.clone(), values.collect())
        });
        Ok(rows.collect())
    }

    /// What may be learned from: today's stocks on each earlier day whose result is there, from the first day that has all
    /// scores it learns from. A recipe learns anew only on every so many sessions, counted since the calendar begins, and
    /// until the next time sees nothing newer.
    fn known(&self, recipe: &Recipe) -> Result<Known, Fault> {
        let today = self.days.len() - 1;
        let end = (today + 1).saturating_sub(self.days[today].sessions()? % recipe.anew);
        self.learn(recipe, self.settled(recipe, end), recipe.days)
    }

    fn settled(&self, recipe: &Recipe, end: usize) -> std::ops::Range<usize> {
        let today = self.days.len() - 1;
        let since = |other: &Recipe| *self.scores[&other.name].keys().next().unwrap_or(&self.days[today]);
        let first = first_day(&self.days, recipe.others.iter().map(since));
        first..end.saturating_sub(recipe.ahead)
    }

    /// Both sides of a fold use today's stocks and count the same gaps, including missing results.
    /// Returns the number of days with a complete row and the number of rows before gaps were removed.
    fn examples(
        &self,
        recipe: &Recipe,
        settled: impl ExactSizeIterator<Item = usize>,
        mut take: impl FnMut(usize, String, Vec<f64>, f64),
    ) -> Result<(usize, usize), Fault> {
        let today = self.days.len() - 1;
        let moved = self.columns.iter().position(|column| column == MOVED);
        let moved = moved.ok_or_else(|| fault("the features lack a column"))?;
        let all = settled.len() * self.tables[today].len();
        let mut days = 0;
        for at in settled {
            let mut used = false;
            for (name, values) in self.rows(recipe, at)? {
                if !self.tables[today].contains_key(&name) {
                    continue;
                }
                let Some(label) = result(recipe, &self.tables[at..], moved, &name) else {
                    continue;
                };
                if values.iter().all(|value| value.is_finite()) {
                    take(at, name, values, label);
                    used = true;
                }
            }
            days += usize::from(used);
        }
        Ok((days, all))
    }

    fn learn(
        &self,
        recipe: &Recipe,
        settled: impl ExactSizeIterator<Item = usize>,
        least: usize,
    ) -> Result<Known, Fault> {
        let mut known = Known {
            columns: vec![Vec::new(); recipe.columns.len()],
            labels: Vec::new(),
        };
        let (days, all) = self.examples(recipe, settled, |_, _, values, label| {
            for (column, value) in known.columns.iter_mut().zip(values) {
                column.push(value);
            }
            known.labels.push(label);
        })?;
        if days < least {
            return Err(fault(TOO_FEW));
        }
        enough(all - known.labels.len(), all, recipe)?;
        let same = |column: &Vec<f64>| column.iter().all(|value| *value == column[0]);
        if known.columns.iter().any(same) || same(&known.labels) {
            return Err(fault("a column is the same in every row, so nothing can be learned"));
        }
        Ok(known)
    }

    fn tried(
        &self,
        recipe: &Recipe,
        folds: &Folds,
        mut ask: impl FnMut(&Known, &Rows) -> Result<Scores, Fault>,
    ) -> Result<BTreeMap<Date, f64>, Fault> {
        let settled = self.settled(recipe, self.days.len());
        // A fold learns from only a part of the days, so the recipe's least number is asked of all of them.
        if settled.len() < recipe.days {
            return Err(fault(TOO_FEW));
        }
        let choices = folds::purged(settled.len(), folds.groups, folds.tested, recipe.ahead, folds.embargo)?;
        let at = |i: &usize| settled.start + i;
        let mut totals = vec![(0.0, 0usize); settled.len()];
        let missing = |day: Date| Fault::Input(format!("no rank agreement for {day}"));
        for fold in choices {
            let known = self.learn(recipe, fold.learn.iter().map(at), 1)?;
            let mut rows = Rows::new();
            let mut results = BTreeMap::<usize, BTreeMap<String, f64>>::new();
            let (_, all) = self.examples(recipe, fold.test.iter().map(at), |i, name, values, label| {
                // A stock can occur on several tested days in the one table.
                let key = format!("{i}:{name}");
                rows.insert(key.clone(), values);
                results.entry(i).or_default().insert(key, label);
            })?;
            if let Some(i) = fold.test.iter().map(at).find(|i| !results.contains_key(i)) {
                return Err(missing(self.days[i]));
            }
            enough(all - rows.len(), all, recipe)?;
            let mut scores = ask(&known, &rows)?;
            scores.check()?;
            for (index, labels) in results {
                let i = index - settled.start;
                let day = self.days[index];
                let alpha = labels
                    .keys()
                    .map(|key| scores.alpha.remove_entry(key))
                    .collect::<Option<_>>();
                let alpha = alpha.ok_or_else(|| missing(day))?;
                let agreement = ranked::agreement(&alpha, &labels)?.ok_or_else(|| missing(day))?;
                totals[i].0 += agreement;
                totals[i].1 += 1;
            }
        }
        settled
            .zip(totals)
            .map(|(i, (sum, count))| {
                let day = self.days[i];
                if count == 0 {
                    return Err(missing(day));
                }
                Ok((day, sum / count as f64))
            })
            .collect()
    }
}

/// From the close of the first session to the one `ahead` sessions later. A split doesn't show in it.
fn result(recipe: &Recipe, tables: &[Rows], moved: usize, name: &str) -> Option<f64> {
    let sum: f64 = tables[1..=recipe.ahead]
        .iter()
        .map(|table| table.get(name).map(|values| values[moved]))
        .sum::<Option<f64>>()?;
    let earned = sum.exp_m1();
    let label = match recipe.target {
        Target::ForwardReturn => earned,
        Target::AbsForwardReturn => earned.abs(),
    };
    label.is_finite().then_some(label)
}

/// The first day with features and scores by every recipe this one learns from.
fn first_day(days: &[Date], starts: impl Iterator<Item = Date>) -> usize {
    let since = starts.max().unwrap_or(days[0]);
    days.partition_point(|day| *day < since)
}

/// The recipes that this one learns from, each after those behind it, and then itself.
fn in_order<'a>(recipe: &'a Recipe, all: &mut Vec<&'a Recipe>) {
    for other in &recipe.others {
        in_order(other, all);
    }
    if all.iter().all(|of| of.name != recipe.name) {
        all.push(recipe);
    }
}

/// Reads what is listed. Afterwards the list must still be the same. As no file is ever replaced, all of it was there then
/// at one moment.
fn steady<L: PartialEq, R>(
    list: impl Fn() -> Result<L, Fault>,
    read: impl FnOnce(&L) -> Result<R, Fault>,
) -> Result<R, Fault> {
    let before = list()?;
    let done = read(&before)?;
    if list()? != before {
        return Err(fault("the archive changed while it was read"));
    }
    Ok(done)
}

/// The days that a folder has a file for. A folder that isn't there has none.
fn files(folder: &Path, kind: &str) -> Result<BTreeSet<Date>, Fault> {
    let mut days = BTreeSet::new();
    if folder.try_exists().map_err(|fault| unusable(&fault))? {
        for entry in fs::read_dir(folder).map_err(|fault| unusable(&fault))? {
            let name = entry.map_err(|fault| unusable(&fault))?.file_name();
            // A name that is no text becomes one that is no day.
            if let Some(name) = name.to_string_lossy().strip_suffix(kind) {
                days.insert(Date::parse(name)?);
            }
        }
    }
    Ok(days)
}

/// The days before `end`. From the first of them no trading day may be missing, because the scores would be others once
/// somebody adds it, and none may be another day.
fn unbroken(days: &BTreeSet<Date>, end: Date) -> Result<Vec<Date>, Fault> {
    let days: BTreeSet<Date> = days.range(..end).copied().collect();
    let mut all = Vec::new();
    let mut at = days.first().copied().unwrap_or(end);
    while at < end {
        if at.is_trading_day()? {
            all.push(at);
        }
        at = at.next();
    }
    match all.iter().find(|day| !days.contains(day)) {
        Some(day) => Err(missing(*day)),
        None if all.len() != days.len() => Err(fault("the archive has a day without trading")),
        None => Ok(all),
    }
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

pub(crate) fn unusable(fault: &std::io::Error) -> Fault {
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
pub(crate) mod tests {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _};

    use arrow::array::{Date32Array, StringArray};

    use super::*;

    /// Thirteen trading days in a row, without a holiday between them.
    const DAYS: [&str; 13] = [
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
        "2026-03-16",
        "2026-03-17",
        "2026-03-18",
    ];
    const LINE: &str = "{features: [size], estimator: {kind: ols}, label_horizon_trading_days: 2, \
         refit_cadence_trading_days: 1, training_window: {kind: expanding, min_trading_days: 3}}";
    pub(crate) const FORMULA: &str = "{features: [size], estimator: {kind: fixed_linear, weights: {size: 2.0}, intercept: 1.0}, \
         label_horizon_trading_days: 2, refit_cadence_trading_days: 2, \
         training_window: {kind: expanding, min_trading_days: 1}}";

    /// The same formula of the scores by `first`.
    pub(crate) fn behind_first() -> String {
        let text = FORMULA.replace("features: [size]", "inputs: ['predictions[first]']");
        text.replace("{size:", "{'predictions[first]':")
    }

    pub(crate) fn day(at: usize) -> Date {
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
    pub(crate) struct Files(pub(crate) PathBuf);

    impl Drop for Files {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    impl Files {
        pub(crate) fn new(last: usize) -> Self {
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

        pub(crate) fn features(&self, at: usize, stocks: &[usize], moved: impl Fn(usize) -> f64) {
            fs::write(self.features_of(at), self.table(at, stocks, moved)).unwrap();
        }

        pub(crate) fn table(&self, at: usize, stocks: &[usize], moved: impl Fn(usize) -> f64) -> Vec<u8> {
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
            let mut writer = ArrowWriter::try_new(Vec::new(), table.schema(), None).unwrap();
            writer.write(&table).unwrap();
            writer.into_inner().unwrap()
        }

        pub(crate) fn archive(&self) -> Archive {
            let python = Path::new(env!("CARGO_MANIFEST_DIR")).join("model/.venv/bin/python");
            Archive::new(&self.0, &python)
        }

        fn known(&self, recipe: &Recipe, at: usize) -> Result<Known, String> {
            let mut recipes = Vec::new();
            in_order(recipe, &mut recipes);
            let past = self.archive().past(&recipes, day(at));
            past.and_then(|past| past.known(recipe))
                .map_err(|fault| fault.to_string())
        }
    }

    /// The first of these recipes: each its name and its `spec`.
    pub(crate) fn recipe(files: &[(&str, &str)]) -> Recipe {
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
    fn a_formula_skips_a_day_or_scores_it_twice() {
        let files = Files::new(5);
        let archive = files.archive();
        let first = recipe(&[("first", FORMULA)]);
        let run = || {
            let mut made = Vec::new();
            archive.score_missing(&first, |day, _| made.push(day)).unwrap();
            made
        };
        assert_eq!(run(), (0..=5).map(day).collect::<Vec<_>>());
        assert_eq!(archive.scored(&first).unwrap(), archive.featured().unwrap());
        assert!(run().is_empty());
    }

    #[test]
    fn an_overlapping_run_can_score_while_the_archive_is_locked() {
        let files = Files::new(1);
        let archive = files.archive();
        let first = recipe(&[("first", FORMULA)]);
        archive
            .score_missing(&first, |_, _| {
                let fault = archive.score_missing(&first, |_, _| unreachable!()).unwrap_err();
                assert!(fault.to_string().contains("another run"));
            })
            .unwrap();
    }

    #[test]
    fn a_run_starts_after_a_hole_or_scores_the_days_around_it_again() {
        let files = Files::new(2);
        let archive = files.archive();
        let first = recipe(&[("first", FORMULA)]);
        archive.score_missing(&first, |_, _| {}).unwrap();
        fs::remove_file(archive.scores_of(&first, day(1))).unwrap();
        let mut made = Vec::new();
        archive.score_missing(&first, |day, _| made.push(day)).unwrap();
        assert_eq!(made, [day(1)]);
        assert!(archive.scores(&first, day(1)).is_ok());
    }

    #[test]
    fn a_model_is_asked_to_score_before_it_can_have_learned() {
        let files = Files::new(6);
        let line = LINE
            .replace("min_trading_days: 3", "min_trading_days: 1")
            .replace("cadence_trading_days: 1", "cadence_trading_days: 2");
        let line = recipe(&[("line", &line)]);
        assert_eq!(files.archive().to_score(&line).unwrap(), [day(5), day(6)]);
    }

    #[test]
    fn a_score_from_an_old_recipe_passes_for_a_finished_day_before_the_learned_start() {
        let files = Files::new(6);
        let archive = files.archive();
        archive.score(&recipe(&[("line", FORMULA)]), day(0)).unwrap();
        let line = recipe(&[("line", LINE)]);
        let fault = archive.score_missing(&line, |_, _| unreachable!()).unwrap_err();
        assert!(fault.to_string().contains(DAYS[0]));
        assert_eq!(archive.scored(&line).unwrap(), BTreeSet::from([day(0)]));
    }

    #[test]
    fn a_run_writes_before_it_finds_a_day_without_usable_input_scores() {
        let files = Files::new(3);
        let archive = files.archive();
        let second = recipe(&[("second", &behind_first()), ("first", FORMULA)]);
        let first = &second.others[0];
        for at in 1..=2 {
            archive.score(first, day(at)).unwrap();
        }
        let reject = || {
            let fault = archive.score_missing(&second, |_, _| unreachable!()).unwrap_err();
            assert!(fault.to_string().contains(DAYS[3]));
            assert!(archive.scored(&second).unwrap().is_empty());
        };
        reject();
        let last = archive.scores_of(first, day(3));
        fs::write(&last, "{}").unwrap();
        reject();
        fs::remove_file(last).unwrap();
        archive.score(first, day(3)).unwrap();
        archive.score_missing(&second, |_, _| {}).unwrap();
        assert_eq!(archive.scored(&second).unwrap(), (1..=3).map(day).collect());
    }

    #[test]
    fn a_result_uses_the_wrong_closes_or_is_given_before_the_last_close() {
        let files = Files::new(2);
        for at in 1..=2 {
            files.features(at, &[1, 2], |n| if n == 1 { 1.1_f64.ln() } else { 0.9_f64.ln() });
        }
        let mut line = recipe(&[("line", LINE)]);
        let results = files.archive().results(&line).unwrap();
        assert_eq!(results.keys().copied().collect::<Vec<_>>(), [day(0)]);
        assert!(close(results[&day(0)]["S1"], 0.21));
        assert!(close(results[&day(0)]["S2"], -0.19));
        line.target = Target::AbsForwardReturn;
        assert!(close(files.archive().results(&line).unwrap()[&day(0)]["S2"], 0.19));
    }

    #[test]
    fn a_missing_move_gives_a_result_or_costs_other_stocks_theirs() {
        let files = Files::new(3);
        files.features(1, &[1, 3], |n| moved(n, 1));
        files.features(3, &[1, 2], |n| moved(n, 3));
        let results = files.archive().results(&recipe(&[("line", LINE)])).unwrap();
        assert_eq!(results[&day(0)].keys().collect::<Vec<_>>(), ["S1", "S3"]);
        assert_eq!(results[&day(1)].keys().collect::<Vec<_>>(), ["S1"]);
    }

    #[test]
    fn a_result_skips_a_missing_trading_day() {
        let files = Files::new(3);
        fs::remove_file(files.features_of(1)).unwrap();
        let fault = files.archive().results(&recipe(&[("line", LINE)])).unwrap_err();
        assert!(fault.to_string().contains(DAYS[1]));
    }

    fn compared(groups: usize, tested: usize) -> Recipe {
        let folds = format!("cpcv: {{n_groups: {groups}, k_test: {tested}, embargo_trading_days: 0}}");
        let line = LINE
            .replace("{features", &format!("{{{folds}, features"))
            .replace("horizon_trading_days: 2", "horizon_trading_days: 1");
        recipe(&[("line", &line)])
    }

    fn by_size(rows: &Rows) -> Scores {
        let alpha = rows.iter().map(|(key, values)| (key.clone(), values[0])).collect();
        Scores { alpha, spread: None }
    }

    #[test]
    fn a_fold_learns_from_a_test_day_or_its_neighbours() {
        let files = Files::new(12);
        let line = compared(4, 1);
        let all = files.known(&line, 12).unwrap();
        let past = files.archive().past(&[&line], None).unwrap();
        let mut calls = 0;
        past.tried(&line, line.folds.as_ref().unwrap(), |known, rows| {
            calls += 1;
            assert_eq!(rows.len(), 3 * 3);
            if calls == 2 {
                // Days 1, 2 and 8 through 12, three stocks each. Each day's labels differ.
                assert_eq!(known.labels, [&all.labels[..6], &all.labels[21..]].concat());
            }
            Ok(by_size(rows))
        })
        .unwrap();
        assert_eq!(calls, 4);
    }

    #[test]
    fn a_day_is_not_tested_five_times_or_only_its_last_ranking_counts() {
        let files = Files::new(12);
        let mut line = compared(6, 2);
        line.anew = 1000;
        let past = files.archive().past(&[&line], None).unwrap();
        let mut times = [0; 12];
        let means = past
            .tried(&line, line.folds.as_ref().unwrap(), |_, rows| {
                assert_eq!(rows.len(), 4 * 3);
                let mut alpha = BTreeMap::new();
                for (key, values) in rows {
                    let (at, _) = key.split_once(':').unwrap();
                    let count = &mut times[at.parse::<usize>().unwrap()];
                    // Reverse the ranking the first time this day is tested.
                    alpha.insert(key.clone(), if *count < 3 { -values[0] } else { values[0] });
                    *count += 1;
                }
                Ok(Scores { alpha, spread: None })
            })
            .unwrap();
        assert_eq!(times, [5 * 3; 12]);
        assert_eq!(means, (0..12).map(|at| (day(at), 0.6)).collect());
    }

    #[test]
    fn a_recipe_waits_until_even_a_fold_has_its_least_number_of_days_or_is_tried_on_fewer() {
        let files = Files::new(12);
        let mut line = compared(4, 1);
        let past = files.archive().past(&[&line], None).unwrap();
        for (least, enough) in [(12, true), (13, false)] {
            line.days = least;
            let tried = past.tried(&line, line.folds.as_ref().unwrap(), |_, rows| Ok(by_size(rows)));
            assert_eq!(tried.is_ok(), enough);
        }
    }

    #[test]
    fn a_gap_in_a_test_fold_is_not_counted_or_a_day_without_agreement_is_skipped() {
        let files = Files::new(12);
        let mut line = compared(4, 1);
        // One result missing out of nine in the first test fold.
        files.features(2, &[1, 2, 3], |n| if n == 2 { f64::NAN } else { moved(n, 2) });
        let archive = files.archive();
        assert!(archive.tried(&line).unwrap_err().to_string().contains("gap"));
        line.gaps = 0.2;
        let past = archive.past(&[&line], None).unwrap();
        let failure = past
            .tried(&line, line.folds.as_ref().unwrap(), |_, rows| {
                assert_eq!(rows.len(), 8);
                Ok(by_size(rows))
            })
            .unwrap_err();
        assert!(failure.to_string().contains(DAYS[1]));
    }

    #[test]
    fn a_recipe_without_cpcv_or_a_formula_is_tried() {
        let files = Files::new(0);
        for (spec, why) in [(LINE, "cpcv"), (FORMULA, "formula")] {
            let line = recipe(&[("line", spec)]);
            assert!(line.folds.is_none());
            assert!(files.archive().tried(&line).unwrap_err().to_string().contains(why));
        }
        assert!(!files.0.join("scores").exists());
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
        let second = behind_first();
        let endless = second.replace("2.0", "1.0e+308");
        let second = recipe(&[("second", &second), ("first", FORMULA)]);
        let score = || files.archive().score(&second, day(1));
        // The scores of the day before are of no use without its features, but they must be right too.
        let before = files.archive().scores_of(&second.others[0], day(0));
        fs::create_dir_all(before.parent().unwrap()).unwrap();
        fs::write(&before, "{}").unwrap();
        fs::rename(files.features_of(0), files.0.join("hidden")).unwrap();
        assert!(score().unwrap_err().to_string().contains("scores of 2026-03-02"));
        fs::rename(files.0.join("hidden"), files.features_of(0)).unwrap();
        fs::remove_dir_all(files.0.join("scores")).unwrap();
        // The one behind it could be scored, but it isn't written if this one gives no number.
        let endless = recipe(&[("endless", &endless), ("first", FORMULA)]);
        assert!(files.archive().score(&endless, day(1)).is_err() && !files.0.join("scores").exists());
        assert_eq!(score().unwrap(), [("first".into(), 3, 0), ("second".into(), 3, 0)]);
        let scores = files.archive().scores(&second, day(1)).unwrap();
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
    fn a_missing_or_broken_file_passes_unseen_because_nothing_is_learned_from_it() {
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
        // Nor does it need the column that results are made of.
        assert_eq!(
            files.archive().past(&[&line.others[0]], day(5)).unwrap().columns,
            ["size"]
        );
        // The archive may have later days, and none that isn't a trading day.
        fs::copy(files.features_of(5), files.0.join("features/2026-03-07.parquet")).unwrap();
        assert!(files.archive().score(&line.others[0], day(4)).is_ok());
        assert!(files.archive().score(&line.others[0], day(5)).is_err());
        fs::write(files.features_of(0), "").unwrap();
        assert!(files.archive().score(&line.others[0], day(4)).is_err());
        let other = files.0.join("no text");
        fs::create_dir(&other).unwrap();
        fs::write(other.join(OsStr::from_bytes(b"2026-03-0\xff.json")), "").unwrap();
        assert!(super::files(&other, ".json").is_err());
    }

    #[test]
    fn a_model_learns_from_an_archive_that_never_was() {
        let there = std::cell::Cell::new(1);
        let list = || Ok(there.get());
        assert_eq!(steady(list, |of| Ok(*of)).unwrap(), 1);
        let added = steady(list, |_| {
            there.set(2);
            Ok(())
        });
        assert!(added.is_err());
    }

    #[test]
    fn an_endless_number_passes_for_a_gap_or_a_day_for_a_number_or_as_many_gaps_as_allowed_are_too_many() {
        let files = Files::new(1);
        files.features(1, &[1, 2, 3], |n| if n == 2 { f64::NEG_INFINITY } else { 0.0 });
        assert!(files.archive().features(day(1), &[MOVED.into()]).is_err());
        // Read as numbers these would be days since 1970.
        assert!(files.archive().features(day(1), &["trading_day".into()]).is_err());
        // Read as names these would be stocks that nobody has.
        let table = |tickers: ArrayRef| {
            let days = Date32Array::from(vec![day(1).since_1970().unwrap()]);
            let table = RecordBatch::try_from_iter([("ticker", tickers), ("trading_day", Arc::new(days))]).unwrap();
            let file = fs::File::create(files.features_of(1)).unwrap();
            let mut writer = ArrowWriter::try_new(file, table.schema(), None).unwrap();
            writer.write(&table).unwrap();
            writer.close().unwrap();
            files.archive().features(day(1), &[])
        };
        assert!(table(Arc::new(StringArray::from(vec!["S1"]))).is_ok());
        assert!(table(Arc::new(Float64Array::from(vec![1.0]))).is_err());
        assert!(files.archive().features(day(1), &["ticker".into()]).is_err());
        let line = LINE.replace("{features", "{max_incomplete_row_ratio: 0.29, features");
        let line = recipe(&[("line", &line)]);
        assert!(enough(29, 100, &line).is_ok() && enough(30, 100, &line).is_err());
    }

    #[test]
    fn a_warning_of_python_itself_gets_into_the_log() {
        let said = own_words(b"Invalid -W option ignored: 'secret'\nthe recipe has no kind\n").to_string();
        assert_eq!(said, "the model program says: the recipe has no kind");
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
            let scores = files.archive().scores(&recipe, day(9)).unwrap();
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
