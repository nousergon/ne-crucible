//! What a model learns, from what, and how often: a recipe, one YAML file each. A recipe can learn from other recipes'
//! scores, and is read together with them.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::Fault;

fn fault(text: &str) -> Fault {
    Fault::Input(text.into())
}

#[derive(Debug)]
pub struct Recipe {
    pub name: String,
    /// The columns to learn from: first those of the features table, then `predictions[NAME]` for each of `others`.
    pub columns: Vec<String>,
    /// How many of `columns` are of the features table.
    pub features: usize,
    /// The recipes whose scores this one learns from.
    pub others: Vec<Recipe>,
    pub target: Target,
    pub estimator: Estimator,
    /// How many sessions after a day its result is there.
    pub ahead: usize,
    /// It learns anew on every so many sessions.
    pub anew: usize,
    /// It learns from at least so many days.
    pub days: usize,
    /// The largest part of the rows that may have a gap.
    pub gaps: f64,
    pub folds: Option<Folds>,
    /// The whole recipe, with those that it learns from, as text. Two recipes are the same if their texts are.
    pub said: String,
    /// What it says, and what each one behind it says, however far. Each is there once, so the text stays small.
    all: BTreeMap<String, Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Folds {
    #[serde(rename = "n_groups")]
    pub groups: usize,
    #[serde(rename = "k_test")]
    pub tested: usize,
    #[serde(rename = "embargo_trading_days")]
    pub embargo: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Target {
    /// What the stock earns over the horizon.
    ForwardReturn,
    /// How far it moves, up or down.
    AbsForwardReturn,
}

#[derive(Debug, PartialEq)]
pub enum Estimator {
    /// A formula that nothing has to be learned for: a weight for each column, and what is added.
    Formula(Vec<f64>, f64),
    /// What `model/model.py` learns. It knows the kinds and their settings, and says so when one is wrong.
    Learned {
        kind: String,
        params: BTreeMap<String, Value>,
    },
}

/// The file. What only people read is named here too, so that a setting in the wrong place is a fault.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    spec: Value,
    #[serde(rename = "slot")]
    _slot: Option<Value>,
    #[serde(rename = "notes")]
    _notes: Option<Value>,
    #[serde(rename = "supersedes")]
    _supersedes: Option<Value>,
    #[serde(rename = "supersedes_v1")]
    _supersedes_v1: Option<Value>,
    #[serde(rename = "registered_at")]
    _registered_at: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    #[serde(default)]
    features: Vec<String>,
    #[serde(default)]
    inputs: Vec<String>,
    #[serde(default = "earned")]
    target: String,
    estimator: BTreeMap<String, Value>,
    label_horizon_trading_days: usize,
    refit_cadence_trading_days: usize,
    training_window: Value,
    #[serde(default = "a_tenth")]
    max_incomplete_row_ratio: f64,
    #[serde(default, deserialize_with = "present")]
    cpcv: Option<Value>,
}

// Only an absent setting means None. An explicit null must pass the same checks as any other value.
fn present<'de, D: serde::Deserializer<'de>>(given: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(given).map(Some)
}

fn earned() -> String {
    "forward_return".into()
}

fn a_tenth() -> f64 {
    0.1
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    kind: String,
    min_trading_days: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Formula {
    #[serde(rename = "kind")]
    _kind: Value,
    weights: BTreeMap<String, f64>,
    intercept: f64,
}

/// Serde would also take the bare values in the right order, and then nobody has said which is which. The library's own words
/// can quote the file.
fn named<T: DeserializeOwned>(said: Value) -> Result<T, Fault> {
    let known = said.is_object().then(|| serde_json::from_value(said).ok()).flatten();
    known.ok_or_else(|| fault("a recipe says something that isn't built, or doesn't say what it is"))
}

/// More recipes than this, one behind the other, are a mistake. Those in use are two deep.
const DEEPEST: usize = 8;

impl Recipe {
    /// Reads `NAME.yaml` in this folder, and those of the recipes that it learns from.
    pub fn read(folder: &Path, name: &str) -> Result<Self, Fault> {
        Self::read_for(folder, name, &mut Vec::new())
    }

    /// `asking` are the recipes that ask for this one.
    fn read_for(folder: &Path, name: &str, asking: &mut Vec<String>) -> Result<Self, Fault> {
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_') {
            return Err(fault("a recipe's name has only letters, digits and _"));
        }
        if asking.iter().any(|other| other == name) {
            return Err(fault("a recipe learns from itself"));
        }
        if asking.len() == DEEPEST {
            return Err(fault("too many recipes learn one from the other"));
        }
        let text = fs::read(folder.join(format!("{name}.yaml")))
            .map_err(|fault| Fault::Input(format!("a recipe can't be read: {:?}", fault.kind())))?;
        // YAML's own value refuses a key that is there twice.
        let text: Value = serde_yaml_ng::from_slice::<serde_yaml_ng::Value>(&text)
            .and_then(serde_yaml_ng::from_value)
            .map_err(|_| fault("a recipe isn't YAML, or says a thing twice"))?;
        let file: File = named(text)?;
        let spec: Spec = named(file.spec.clone())?;
        let window: Window = named(spec.training_window)?;
        let target = match spec.target.as_str() {
            "forward_return" => Target::ForwardReturn,
            "abs_forward_return" => Target::AbsForwardReturn,
            _ => return Err(fault("a recipe foresees something that isn't built")),
        };
        if window.kind != "expanding" {
            return Err(fault("a recipe doesn't learn from everything since the first day"));
        }
        if file.name != name {
            return Err(fault("a recipe has another name than its file"));
        }
        let gaps = spec.max_incomplete_row_ratio;
        if spec.label_horizon_trading_days == 0
            || spec.refit_cadence_trading_days == 0
            || window.min_trading_days == 0
            || !(0.0..1.0).contains(&gaps)
        {
            return Err(fault("a recipe has a number that it can't have"));
        }
        let mut others = Vec::new();
        asking.push(name.into());
        for input in &spec.inputs {
            let other = input
                .strip_prefix("predictions[")
                .and_then(|input| input.strip_suffix(']'));
            let other = other.ok_or_else(|| fault("an input isn't predictions[NAME]"))?;
            others.push(Self::read_for(folder, other, asking)?);
        }
        asking.pop();
        let features = spec.features.len();
        let columns = [spec.features, spec.inputs].concat();
        if columns.is_empty() || columns.iter().collect::<BTreeSet<_>>().len() != columns.len() {
            return Err(fault("a recipe has nothing to learn from, or a thing twice"));
        }
        let mut all = BTreeMap::from([(name.to_owned(), file.spec)]);
        for other in &others {
            all.extend(other.all.clone());
        }
        Ok(Self {
            said: json!({"name": name, "says": all}).to_string(),
            all,
            estimator: estimator(spec.estimator, &columns)?,
            name: name.into(),
            columns,
            features,
            others,
            target,
            ahead: spec.label_horizon_trading_days,
            anew: spec.refit_cadence_trading_days,
            days: window.min_trading_days,
            gaps,
            folds: spec.cpcv.map(named).transpose()?,
        })
    }
}

fn estimator(mut said: BTreeMap<String, Value>, columns: &[String]) -> Result<Estimator, Fault> {
    if said.get("kind").and_then(Value::as_str) == Some("fixed_linear") {
        let formula: Formula = named(said.into_iter().collect())?;
        let weights: Option<Vec<f64>> = columns.iter().map(|name| formula.weights.get(name).copied()).collect();
        return match weights {
            Some(weights) if formula.weights.len() == columns.len() => {
                Ok(Estimator::Formula(weights, formula.intercept))
            }
            _ => Err(fault("a formula's weights aren't those of its columns")),
        };
    }
    match said.remove("kind") {
        Some(Value::String(kind)) => Ok(Estimator::Learned { kind, params: said }),
        _ => Err(fault("a recipe doesn't say what kind of model it is")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "{features: [size, age], estimator: {kind: ridge, alpha: 1.0}, label_horizon_trading_days: 21, \
         refit_cadence_trading_days: 5, training_window: {kind: expanding, min_trading_days: 504}}";
    const FORMULA: &str = "{features: [size, age], estimator: {kind: fixed_linear, weights: {age: 0.5, size: 2.0}, \
         intercept: 1.0}, label_horizon_trading_days: 21, refit_cadence_trading_days: 5, \
         training_window: {kind: expanding, min_trading_days: 1}}";

    /// Reads the first of these recipes: each its name and what follows it in the file.
    fn read(files: &[(&str, &str)]) -> Result<Recipe, String> {
        let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&folder).unwrap();
        for (name, spec) in files {
            fs::write(
                folder.join(format!("{name}.yaml")),
                format!("name: {name}\nspec: {spec}\n"),
            )
            .unwrap();
        }
        let recipe = Recipe::read(&folder, files[0].0).map_err(|fault| fault.to_string());
        fs::remove_dir_all(folder).unwrap();
        recipe
    }

    fn on(other: &str) -> String {
        LINE.replace("[size, age]", &format!("[size], inputs: ['predictions[{other}]']"))
    }

    #[test]
    fn a_recipe_is_read_as_another_one() {
        let recipe = read(&[("stack", &on("rank")), ("rank", FORMULA)]).unwrap();
        assert_eq!(recipe.columns, ["size", "predictions[rank]"]);
        assert_eq!(
            (recipe.features, recipe.ahead, recipe.anew, recipe.days),
            (1, 21, 5, 504)
        );
        assert_eq!((recipe.gaps, recipe.target), (0.1, Target::ForwardReturn));
        let params = BTreeMap::from([("alpha".to_owned(), json!(1.0))]);
        let kind = "ridge".to_owned();
        assert_eq!(recipe.estimator, Estimator::Learned { kind, params });
        // In the order of the columns.
        assert_eq!(recipe.others[0].estimator, Estimator::Formula(vec![2.0, 0.5], 1.0));
        let far = read(&[(
            "line",
            &LINE.replace("{features", "{target: abs_forward_return, features"),
        )])
        .unwrap();
        assert_eq!(far.target, Target::AbsForwardReturn);
    }

    #[test]
    fn a_recipe_asks_for_what_is_not_built_or_can_not_be() {
        assert!(read(&[("line", LINE)]).is_ok() && read(&[("rank", FORMULA)]).is_ok());
        for (from, to) in [
            ("expanding", "rolling"),
            ("{features", "{target: another, features"),
            ("{features", "{surprise: 1, features"),
            ("{features", "{cpcv: null, features"),
            ("{features", "{cpcv: [4, 1, 0], features"),
            ("{features", "{cpcv: {n_groups: 4, k_test: 1}, features"),
            (
                "{features",
                "{cpcv: {n_groups: 4, k_test: 1, embargo_trading_days: 0, extra: 1}, features",
            ),
            ("{features", "{max_incomplete_row_ratio: 1.0, features"),
            ("[size, age]", "[]"),
            ("[size, age]", "[size, size]"),
            ("[size, age]", "[size], inputs: [rank]"),
            ("horizon_trading_days: 21", "horizon_trading_days: 0"),
            ("cadence_trading_days: 5", "cadence_trading_days: 0"),
            ("min_trading_days: 504", "min_trading_days: 0"),
            ("kind: ridge, ", ""),
            // The right values in the right order, but nobody says which is which.
            ("{kind: expanding, min_trading_days: 504}", "[expanding, 504]"),
            ("kind: expanding", "kind: {expanding: null}"),
            ("alpha: 1.0", "alpha: 1.0, alpha: 2.0"),
            // A setting that isn't in `spec` would be passed over.
            ("504}}", "504}}\ntarget: abs_forward_return"),
        ] {
            assert!(
                LINE.contains(from) && read(&[("line", &LINE.replace(from, to))]).is_err(),
                "{to}"
            );
        }
        // A list of the same values, in the right order, is no recipe, and a file that is one neither.
        let values =
            "[[size], [], forward_return, {kind: ridge}, 21, 5, {kind: expanding, min_trading_days: 5}, 0.1, 1]";
        assert!(read(&[("line", values)]).is_err());
        let file = std::env::temp_dir().join(format!("r{}.yaml", uuid::Uuid::new_v4().simple()));
        let name = file.file_stem().unwrap().to_str().unwrap();
        fs::write(&file, format!("[{name}, {LINE}, 1, 1, 1, 1, 1]")).unwrap();
        assert!(Recipe::read(&std::env::temp_dir(), name).is_err());
        fs::write(&file, format!("{{name: {name}, spec: {LINE}}}")).unwrap();
        assert!(Recipe::read(&std::env::temp_dir(), name).is_ok());
        fs::remove_file(&file).unwrap();
        for (from, to) in [
            ("age: 0.5, ", ""),
            ("age: 0.5", "age: 0.5, year: 1.0"),
            ("intercept: 1.0", "start: 1.0"),
        ] {
            assert!(
                FORMULA.contains(from) && read(&[("rank", &FORMULA.replace(from, to))]).is_err(),
                "{to}"
            );
        }
    }

    #[test]
    fn a_recipe_far_behind_changes_and_nobody_sees_it() {
        let said = |far: &str| read(&[("a", &on("b")), ("b", &on("c")), ("c", far)]).unwrap().said;
        assert_eq!(said(FORMULA), said(&format!("{FORMULA} # only words")));
        assert_ne!(said(FORMULA), said(&FORMULA.replace("2.0", "3.0")));
        // The same under another name is another one, because each has its own past.
        assert_ne!(read(&[("a", LINE)]).unwrap().said, read(&[("b", LINE)]).unwrap().said);
    }

    #[test]
    fn a_long_chain_of_recipes_has_no_end_of_text() {
        let names: Vec<String> = (0..=DEEPEST).map(|n| format!("r{n}")).collect();
        let spec = |n: usize| names.get(n + 1).map_or(LINE.to_owned(), |next| on(next));
        let specs: Vec<String> = (0..names.len()).map(spec).collect();
        let files: Vec<(&str, &str)> = names
            .iter()
            .zip(&specs)
            .map(|(n, s)| (n.as_str(), s.as_str()))
            .collect();
        assert!(read(&files).is_err());
        // Each recipe is in the text once, so it is hardly longer than the files.
        let long = read(&files[1..]).unwrap().said.len();
        assert!(long < 2 * specs.concat().len(), "{long}");
    }

    #[test]
    fn a_recipe_that_learns_from_itself_is_read_for_ever() {
        let fault = read(&[("a", &on("b")), ("b", &on("a"))]).unwrap_err();
        assert!(fault.contains("itself"), "{fault}");
    }

    #[test]
    fn a_fault_quotes_the_recipe() {
        for wrong in ["{secret: 1}", "{secret", "secret"] {
            let fault = read(&[("line", wrong)]).unwrap_err();
            assert!(!fault.contains("secret"), "{fault}");
        }
        assert!(Recipe::read(Path::new("/"), "../secret").is_err());
    }
}
