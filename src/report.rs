//! Sums up the result lines runs wrote: how many days each step matched, and each day that differed or was not built.

use std::{
    collections::BTreeMap,
    io::{self, BufRead, Write},
    path::Path,
};

use serde::Deserialize;

/// The steps in the order the report prints them.
const STEPS: &[&str] = &[
    "compare",
    "features",
    "members",
    "session",
    "chain",
    "hard-risk",
    "unknown",
];

/// Fields shared by the runs. Other events, such as "done", have no result.
#[derive(Deserialize)]
struct Line {
    message: Option<String>,
    step: Option<String>,
    day: Option<String>,
    same: Option<bool>,
    differences: Option<String>,
    fault: Option<String>,
}

/// What one step found on one day.
enum Outcome {
    Same,
    Different(String),
    NotBuilt(String),
}

/// The last result line for each day and step.
#[derive(Default)]
pub struct Report {
    results: BTreeMap<(String, String), Outcome>,
}

impl Report {
    /// Read another file in order. A retry replaces the earlier result.
    pub fn read(&mut self, input: impl BufRead) -> io::Result<()> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        for line in input.lines() {
            let line: Line = serde_json::from_str(&line?).map_err(|_| invalid())?;
            let message = line.message.as_deref();
            if line.step.is_none()
                && line.same.is_none()
                && line.fault.is_none()
                && line.differences.is_none()
                && !matches!(message, Some("same" | "different" | "not built"))
            {
                continue;
            }
            let day = crate::day_name(Path::new(line.day.as_deref().ok_or_else(invalid)?));
            // Older runs wrote no step when a day could not be built.
            let step = match line.step.as_deref() {
                None if message == Some("not built") => "unknown",
                Some(step) if STEPS.contains(&step) => step,
                _ => return Err(invalid()),
            };
            if day.trim().is_empty() || day.contains(char::is_control) {
                return Err(invalid());
            }
            let outcome = match (line.same, line.differences.as_deref(), line.fault.as_deref(), message) {
                (Some(true), Some(""), None, None | Some("same")) => Outcome::Same,
                (Some(false), Some(text), None, None | Some("different")) => Outcome::Different(detail(text)?),
                (None, None, Some(text), None | Some("not built")) => Outcome::NotBuilt(detail(text)?),
                _ => return Err(invalid()),
            };
            self.results.insert((day.to_owned(), step.to_owned()), outcome);
        }
        Ok(())
    }

    /// Print counts and exceptions, returning whether every day matched.
    pub fn write(&self, mut out: impl Write) -> io::Result<bool> {
        if self.results.is_empty() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        for &step in STEPS {
            let mut same = 0;
            let mut different = 0;
            let mut not_built = 0;
            for ((_, result_step), result) in &self.results {
                if result_step != step {
                    continue;
                }
                match result {
                    Outcome::Same => same += 1,
                    Outcome::Different(_) => different += 1,
                    Outcome::NotBuilt(_) => not_built += 1,
                }
            }
            let days = same + different + not_built;
            if days > 0 {
                writeln!(
                    out,
                    "{step}: {days} days, {same} same, {different} different, {not_built} not built"
                )?;
            }
        }
        let mut matched = true;
        for ((day, step), outcome) in &self.results {
            if let Outcome::Different(text) | Outcome::NotBuilt(text) = outcome {
                writeln!(out, "{day} {step}: {text}")?;
                matched = false;
            }
        }
        Ok(matched)
    }
}

/// A fault can span several lines in a log field.
fn detail(text: &str) -> io::Result<String> {
    if text.trim().is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(text.replace(['\r', '\n'], " "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(lines: &[&str]) -> (String, bool) {
        let mut report = Report::default();
        report.read(lines.join("\n").as_bytes()).unwrap();
        let mut out = Vec::new();
        let matched = report.write(&mut out).unwrap();
        (String::from_utf8(out).unwrap(), matched)
    }

    #[test]
    fn an_incomplete_retry_cannot_leave_an_old_match_standing() {
        let mut report = Report::default();
        let lines = [
            r#"{"step":"chain","day":"2026-01-02","same":true,"differences":"","message":"same"}"#,
            r#"{"step":"chain","day":"2026-01-02","message":"different"}"#,
        ];
        assert!(report.read(lines.join("\n").as_bytes()).is_err());
    }

    #[test]
    fn an_old_unbuilt_day_without_a_step_still_fails_the_report() {
        let (text, matched) = summary(&[r#"{"day":"2026-01-02","fault":"missing input","message":"not built"}"#]);
        assert_eq!(
            text,
            "unknown: 1 days, 0 same, 0 different, 1 not built\n2026-01-02 unknown: missing input\n"
        );
        assert!(!matched);
    }

    #[test]
    fn a_successful_retry_replaces_a_fault_logged_with_the_day_path() {
        let (text, matched) = summary(&[
            r#"{"step":"chain","day":"./2026-01-02","fault":"missing input","message":"not built"}"#,
            r#"{"step":"chain","day":"2026-01-02","same":true,"differences":"","message":"same"}"#,
        ]);
        assert_eq!(text, "chain: 1 days, 1 same, 0 different, 0 not built\n");
        assert!(matched);
    }

    #[test]
    fn a_step_sums_its_days_and_names_the_differing_ones() {
        let lines = [
            r#"{"step":"chain","day":"2026-01-02","same":true,"differences":"","message":"same"}"#,
            r#"{"step":"chain","day":"2026-01-03","same":false,"differences":"AAA 0 not 12","message":"different"}"#,
        ];
        let (text, matched) = summary(&lines);
        assert_eq!(
            text,
            "chain: 2 days, 1 same, 1 different, 0 not built\n2026-01-03 chain: AAA 0 not 12\n"
        );
        assert!(!matched);
    }
}
