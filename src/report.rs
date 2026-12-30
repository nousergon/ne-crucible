//! The last result for each day and step, in the order the files were given.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Write},
};

use crate::Fault;

const STEPS: [&str; 5] = ["compare", "features", "members", "session", "chain"];

enum Outcome {
    Same,
    Different(String),
    NotBuilt(String),
}

#[derive(Default)]
struct Report(BTreeMap<(String, String), Outcome>);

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
            let step = field("step")?;
            if !STEPS.contains(&step) {
                continue;
            }
            let outcome = match (message, row["same"].as_bool()) {
                (Some("not built"), None) if row.get("same").is_none() => Outcome::NotBuilt(field("fault")?.into()),
                (Some("same"), Some(true)) if row["differences"] == "" => Outcome::Same,
                (Some("different"), Some(false)) => Outcome::Different(field("differences")?.into()),
                _ => return Err(invalid()),
            };
            self.0.insert((field("day")?.into(), step.into()), outcome);
        }
        Ok(())
    }

    fn write(&self, mut out: impl Write) -> Result<bool, Fault> {
        if self.0.is_empty() {
            return Err(Fault::Input("no comparison results".into()));
        }
        for step in STEPS {
            let (mut same, mut different, mut failed) = (0usize, 0usize, 0usize);
            for ((_, name), outcome) in &self.0 {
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
        let mut all_same = true;
        for ((day, step), outcome) in &self.0 {
            if let Outcome::Different(detail) | Outcome::NotBuilt(detail) = outcome {
                writeln!(out, "{day} {step}: {detail}")?;
                all_same = false;
            }
        }
        Ok(all_same)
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
