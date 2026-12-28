//! Sums up the result lines runs wrote: how many days each step matched, and each day that differed or was not built.

use std::{collections::BTreeMap, path::Path};

use serde_json::Value;

/// The steps in the order the report prints them.
const STEPS: [&str; 6] = ["compare", "features", "members", "session", "chain", "hard-risk"];

/// What one step found on one day.
enum Result {
    Same,
    Different(String),
    NotBuilt(String),
}

/// The last result line for each day and step.
pub struct Report {
    results: BTreeMap<(String, String), Result>,
}

impl Report {
    /// Reads the JSON lines, skipping lines that are not a result or a day that was not built.
    pub fn from_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Self {
        let mut results = BTreeMap::new();
        for line in lines {
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let fault = value.get("fault").and_then(Value::as_str);
            let step = match value.get("step").and_then(Value::as_str) {
                Some(step) => step,
                None if fault.is_some() && value["message"] == "not built" => "unknown",
                None => continue,
            };
            let Some(day) = value.get("day").and_then(Value::as_str) else {
                continue;
            };
            let outcome = if let Some(fault) = fault {
                Result::NotBuilt(fault.to_string())
            } else if let Some(same) = value.get("same").and_then(Value::as_bool) {
                if same {
                    Result::Same
                } else {
                    let differences = value
                        .get("differences")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    Result::Different(differences)
                }
            } else {
                continue;
            };
            let day = crate::day_name(Path::new(day));
            results.insert((day.to_string(), step.to_string()), outcome);
        }
        Self { results }
    }

    /// The plain-text report: one line per step with results, then each differing or unbuilt day.
    pub fn render(&self) -> String {
        let mut out = String::new();
        let mut steps: Vec<&str> = STEPS.to_vec();
        for (_, step) in self.results.keys() {
            if !steps.contains(&step.as_str()) {
                steps.push(step);
            }
        }
        for step in steps {
            let mut days = 0;
            let mut same = 0;
            let mut different = 0;
            let mut not_built = 0;
            for ((_, result_step), result) in &self.results {
                if result_step != step {
                    continue;
                }
                days += 1;
                match result {
                    Result::Same => same += 1,
                    Result::Different(_) => different += 1,
                    Result::NotBuilt(_) => not_built += 1,
                }
            }
            if days > 0 {
                out.push_str(&format!(
                    "{step}: {days} days, {same} same, {different} different, {not_built} not built\n"
                ));
            }
        }
        for ((day, step), result) in &self.results {
            match result {
                Result::Same => {}
                Result::Different(differences) => {
                    out.push_str(&format!("{day} {step}: {differences}\n"));
                }
                Result::NotBuilt(fault) => {
                    out.push_str(&format!("{day} {step}: {fault}\n"));
                }
            }
        }
        out
    }

    /// Whether any day differed or was not built.
    pub fn failed(&self) -> bool {
        self.results.values().any(|result| !matches!(result, Result::Same))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_unbuilt_day_without_a_step_still_fails_the_report() {
        let report = Report::from_lines([r#"{"day":"2026-01-02","fault":"missing input","message":"not built"}"#]);
        assert_eq!(
            report.render(),
            "unknown: 1 days, 0 same, 0 different, 1 not built\n2026-01-02 unknown: missing input\n"
        );
        assert!(report.failed());
    }

    #[test]
    fn a_successful_retry_replaces_a_fault_logged_with_the_day_path() {
        let report = Report::from_lines([
            r#"{"step":"chain","day":"./2026-01-02","fault":"missing input","message":"not built"}"#,
            r#"{"step":"chain","day":"2026-01-02","same":true,"differences":"","message":"same"}"#,
        ]);
        assert_eq!(report.render(), "chain: 1 days, 1 same, 0 different, 0 not built\n");
        assert!(!report.failed());
    }

    #[test]
    fn a_step_sums_its_days_and_names_the_differing_ones() {
        let lines = [
            r#"{"step":"chain","day":"2026-01-02","same":true,"differences":"","message":"same"}"#,
            r#"{"step":"chain","day":"2026-01-03","same":false,"differences":"AAA 0 not 12","message":"different"}"#,
        ];
        let report = Report::from_lines(lines);
        assert_eq!(
            report.render(),
            "chain: 2 days, 1 same, 1 different, 0 not built\n2026-01-03 chain: AAA 0 not 12\n"
        );
        assert!(report.failed());
    }
}
