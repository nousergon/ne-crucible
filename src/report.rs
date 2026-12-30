//! The last result for each day and step, in the order the files were given.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Write},
    path::Path,
};

use crate::{BUILD_ERROR, BUILD_FAULT, Fault, day_name};

const STEPS: [&str; 5] = ["compare", "features", "members", "session", "chain"];

enum Outcome {
    Same,
    Different(String),
    NotBuilt(String),
}

#[derive(Default)]
struct Report {
    results: BTreeMap<(String, String), Outcome>,
    unattributed: Vec<(String, String)>,
}

impl Report {
    fn read(&mut self, input: impl BufRead) -> Result<(), Fault> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let row: serde_json::Value = serde_json::from_str(&line)?;
            let invalid = || Fault::Input("incomplete comparison result".into());
            if !row.is_object() {
                return Err(invalid());
            }
            let field = |key: &str| {
                row[key]
                    .as_str()
                    .filter(|s| !s.trim().is_empty() && !s.contains(char::is_control))
                    .ok_or_else(invalid)
            };
            let message = row["message"].as_str();
            if !matches!(message, Some("same" | "different" | "not built"))
                && row.get("same").is_none()
                && row.get("differences").is_none()
            {
                continue;
            }
            let step = if message == Some("not built") && row.get("step").is_none() {
                None
            } else {
                let step = field("step")?;
                if !STEPS.contains(&step) {
                    continue;
                }
                Some(step)
            };
            let outcome = match (message, row["same"].as_bool()) {
                (Some("not built"), None) if row.get("same").is_none() => {
                    let fault = row["fault"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(invalid)?;
                    // Older logs held raw errors here. Only print labels the logger can emit today.
                    Outcome::NotBuilt(if fault == BUILD_FAULT { BUILD_FAULT } else { BUILD_ERROR }.into())
                }
                (Some("same"), Some(true)) if row["differences"] == "" => Outcome::Same,
                (Some("different"), Some(false)) => Outcome::Different(field("differences")?.into()),
                _ => return Err(invalid()),
            };
            let day = day_name(Path::new(field("day")?)).ok_or_else(invalid)?;
            match (step, outcome) {
                (Some(step), outcome) => {
                    self.results.insert((day.into(), step.into()), outcome);
                }
                (None, Outcome::NotBuilt(fault)) => self.unattributed.push((day.into(), fault)),
                _ => return Err(invalid()),
            }
        }
        Ok(())
    }

    fn write(&self, mut out: impl Write) -> Result<bool, Fault> {
        if self.results.is_empty() && self.unattributed.is_empty() {
            return Err(Fault::Input("no comparison results".into()));
        }
        for step in STEPS {
            let (mut same, mut different, mut failed) = (0usize, 0usize, 0usize);
            for ((_, name), outcome) in &self.results {
                if name == step {
                    match outcome {
                        Outcome::Same => same += 1,
                        Outcome::Different(_) => different += 1,
                        Outcome::NotBuilt(_) => failed += 1,
                    }
                }
            }
            let days = same + different + failed;
            if days > 0 {
                writeln!(
                    out,
                    "{step}: {days} days, {same} same, {different} different, {failed} not built"
                )?;
            }
        }
        let mut details: Vec<_> = self
            .results
            .iter()
            .filter_map(|((day, step), outcome)| match outcome {
                Outcome::Different(detail) | Outcome::NotBuilt(detail) => Some((day.as_str(), step.as_str(), detail)),
                Outcome::Same => None,
            })
            .chain(
                self.unattributed
                    .iter()
                    .map(|(day, fault)| (day.as_str(), "unknown", fault)),
            )
            .collect();
        details.sort_by_key(|&(day, step, _)| (day, step));
        for (day, step, detail) in &details {
            writeln!(out, "{day} {step}: {detail}")?;
        }
        Ok(details.is_empty())
    }
}

/// Returns whether every reported day matched.
pub fn report(files: &[String], out: impl Write) -> Result<bool, Fault> {
    let mut report = Report::default();
    for file in files {
        report.read(BufReader::new(File::open(file)?))?;
    }
    report.write(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_partial_rerun_cannot_leave_an_old_match_standing() {
        let mut report = Report::default();
        let input = br#"{"step":"chain","day":"2026-01-02","same":true,"differences":"","message":"same"}
{"step":"chain","day":"2026-01-02","differences":"AAA 0 not 12"}"#;
        assert!(report.read(input.as_slice()).is_err());
    }

    #[test]
    fn path_aliases_cannot_leave_stale_build_faults_after_a_retry() {
        let mut report = Report::default();
        let original = br#"{"step":"chain","day":"./2026-01-02","fault":"missing book","message":"not built"}
{"step":"chain","day":"/days/2026-01-02","fault":"missing book","message":"not built"}"#;
        let retry = br#"{"step":"chain","day":"2026-01-02","same":true,"differences":"","message":"same"}"#;
        report.read(original.as_slice()).unwrap();
        report.read(retry.as_slice()).unwrap();
        let mut out = Vec::new();
        assert!(report.write(&mut out).unwrap());
        assert_eq!(out, b"chain: 1 days, 1 same, 0 different, 0 not built\n");
    }

    #[test]
    fn legacy_failures_keep_their_status_without_exposing_raw_faults() {
        let mut report = Report::default();
        let input = br#"{"day":"./2026-01-02","fault":"missing book\nwith path details","message":"not built"}
{"step":"features","day":"2026-01-02","fault":"private path","message":"not built"}
{"step":"features","day":"2026-01-03","fault":"Fault","message":"not built"}
{"message":"done"}
{"step":"chain","day":"2026-01-02","same":true,"differences":"","message":"same"}"#;
        report.read(input.as_slice()).unwrap();
        let mut out = Vec::new();
        assert!(!report.write(&mut out).unwrap());
        assert_eq!(
            out,
            b"features: 2 days, 0 same, 0 different, 2 not built\n\
chain: 1 days, 1 same, 0 different, 0 not built\n\
2026-01-02 features: Error\n2026-01-02 unknown: Error\n2026-01-03 features: Fault\n"
        );
    }

    #[test]
    fn a_chain_difference_names_the_day_and_the_shares_off() {
        let mut report = Report::default();
        report
            .read(
                br#"{"step":"chain","day":"2026-01-02","same":true,"differences":"","message":"same"}
{"step":"chain","day":"2026-01-03","same":false,"differences":"AAA 0 not 12","message":"different"}"#
                    .as_slice(),
            )
            .unwrap();
        let mut out = Vec::new();
        assert!(!report.write(&mut out).unwrap());
        assert_eq!(
            out,
            b"chain: 2 days, 1 same, 1 different, 0 not built\n2026-01-03 chain: AAA 0 not 12\n"
        );
    }
}
