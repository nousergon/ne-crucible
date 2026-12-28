//! Counting, from the 13F reports themselves, how many funds raised and cut their holding of each CUSIP.
//!
//! A fund's report for a quarter is its last base report (anything but `NEW HOLDINGS`) plus the `NEW HOLDINGS`
//! reports filed after it. A report filed more than 45 days after its period is ignored completely.

use std::collections::{BTreeMap, btree_map::Entry};

use crate::{Fault, calendar::Date, features};

/// A report is due within this many days of its period's end.
const FILING_DAYS: i64 = 45;
const NEW_HOLDINGS: &str = "NEW HOLDINGS";
const SHARE_KIND: &str = "SH";

/// One row of one report.
#[derive(Clone, Debug)]
pub struct Paper {
    pub holders: Vec<u64>,
    pub accession: String,
    pub amendment: Option<String>,
    pub period: String,
    pub filed: String,
    pub accepted: i64,
    pub cusip: String,
    pub kind: String,
    pub option: Option<String>,
    pub amount: f64,
}

struct Report<'a> {
    filed: &'a str,
    accepted: i64,
    accession: &'a str,
    amendment: Option<&'a str>,
    late: bool,
    holdings: BTreeMap<&'a str, f64>,
}

fn is_quarter_end(text: &str) -> bool {
    ["-03-31", "-06-30", "-09-30", "-12-31"]
        .iter()
        .any(|end| text.ends_with(end))
}

fn quarter_end(text: &str) -> Result<Date, Fault> {
    let date = Date::parse(text)?;
    if !is_quarter_end(text) {
        return Err(Fault::Input(format!("{text} is not the last day of a quarter")));
    }
    Ok(date)
}

fn previous_quarter_end(quarter: &str) -> Result<String, Fault> {
    let year = quarter
        .get(..4)
        .and_then(|y| y.parse::<i64>().ok())
        .ok_or_else(|| Fault::Input(format!("{quarter} is not a date")))?;
    let previous = match quarter.get(5..) {
        Some("03-31") => format!("{:04}-12-31", year - 1),
        Some("06-30") => format!("{year:04}-03-31"),
        Some("09-30") => format!("{year:04}-06-30"),
        Some("12-31") => format!("{year:04}-09-30"),
        _ => {
            return Err(Fault::Input(format!("{quarter} is not the last day of a quarter")));
        }
    };
    Ok(previous)
}

fn filed_late(period: Date, filed: Date) -> bool {
    if filed <= period {
        return false;
    }
    let mut day = period;
    let mut days = 0;
    while day < filed {
        day = day.next();
        days += 1;
        if days > FILING_DAYS {
            return true;
        }
    }
    false
}

fn add_row<'a>(report: &mut Report<'a>, paper: &'a Paper) {
    if paper.option.is_some() || paper.kind != SHARE_KIND {
        return;
    }
    *report.holdings.entry(paper.cusip.as_str()).or_insert(0.0) += paper.amount;
}

/// Counts, by CUSIP, the funds that raised and cut their holding from `before` to `quarter`.
pub fn counts(papers: &[Paper], quarter: &str, before: &str) -> Result<BTreeMap<String, features::Funds>, Fault> {
    let quarter_date = quarter_end(quarter)?;
    let before_date = quarter_end(before)?;
    if before != previous_quarter_end(quarter)? {
        return Err(Fault::Input(format!("{before} is not the quarter before {quarter}")));
    }

    let mut fund_ids: BTreeMap<Vec<u64>, usize> = BTreeMap::new();
    let mut reports: BTreeMap<(usize, u8, &str), Report<'_>> = BTreeMap::new();
    for paper in papers {
        let slot = if paper.period == quarter {
            1
        } else if paper.period == before {
            0
        } else {
            continue;
        };
        let mut holders = paper.holders.clone();
        holders.sort_unstable();
        let next_id = fund_ids.len();
        let fund_id = *fund_ids.entry(holders).or_insert(next_id);
        let key = (fund_id, slot, paper.accession.as_str());
        match reports.entry(key) {
            Entry::Occupied(mut report) => add_row(report.get_mut(), paper),
            Entry::Vacant(vacant) => {
                let period_date = if slot == 1 { quarter_date } else { before_date };
                let filed_date = Date::parse(&paper.filed)?;
                let mut report = Report {
                    filed: paper.filed.as_str(),
                    accepted: paper.accepted,
                    accession: paper.accession.as_str(),
                    amendment: paper.amendment.as_deref(),
                    late: filed_late(period_date, filed_date),
                    holdings: BTreeMap::new(),
                };
                add_row(&mut report, paper);
                vacant.insert(report);
            }
        }
    }

    let mut grouped: BTreeMap<(usize, u8), Vec<&Report<'_>>> = BTreeMap::new();
    for ((fund_id, slot, _), report) in &reports {
        if !report.late {
            grouped.entry((*fund_id, *slot)).or_default().push(report);
        }
    }

    let mut holdings: BTreeMap<(usize, u8), BTreeMap<&str, f64>> = BTreeMap::new();
    for ((fund_id, slot), group) in grouped {
        let base = group
            .iter()
            .copied()
            .filter(|report| report.amendment != Some(NEW_HOLDINGS))
            .max_by_key(|report| (report.filed, report.accepted, report.accession));
        let selected: Vec<&Report<'_>> = if let Some(base) = base {
            let base_order = (base.filed, base.accepted, base.accession);
            let mut selected = vec![base];
            selected.extend(group.iter().copied().filter(|report| {
                report.amendment == Some(NEW_HOLDINGS) && (report.filed, report.accepted, report.accession) > base_order
            }));
            selected
        } else {
            group
        };
        let total = holdings.entry((fund_id, slot)).or_default();
        for report in selected {
            for (cusip, amount) in &report.holdings {
                *total.entry(cusip).or_insert(0.0) += *amount;
            }
        }
        total.retain(|_, amount| *amount > 0.0);
    }

    let empty: BTreeMap<&str, f64> = BTreeMap::new();
    let mut moved: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for fund_id in 0..fund_ids.len() {
        let before_held = holdings.get(&(fund_id, 0)).unwrap_or(&empty);
        let quarter_held = holdings.get(&(fund_id, 1)).unwrap_or(&empty);
        for (cusip, before_amount) in before_held {
            let count = moved.entry((*cusip).to_owned()).or_insert((0.0, 0.0));
            if let Some(quarter_amount) = quarter_held.get(*cusip) {
                if *quarter_amount > *before_amount {
                    count.0 += 1.0;
                } else if *quarter_amount < *before_amount {
                    count.1 += 1.0;
                }
            }
        }
        for cusip in quarter_held.keys().copied() {
            if !before_held.contains_key(cusip) {
                moved.entry(cusip.to_owned()).or_insert((0.0, 0.0));
            }
        }
    }
    Ok(moved
        .into_iter()
        .map(|(cusip, (increasing, decreasing))| (cusip, features::Funds::Counts { increasing, decreasing }))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = "2025-12-31";
    const QUARTER: &str = "2026-03-31";

    #[allow(clippy::too_many_arguments)]
    fn paper(
        holders: &[u64],
        accession: &str,
        amendment: Option<&str>,
        period: &str,
        filed: &str,
        cusip: &str,
        amount: f64,
    ) -> Paper {
        Paper {
            holders: holders.to_vec(),
            accession: accession.to_owned(),
            amendment: amendment.map(str::to_owned),
            period: period.to_owned(),
            filed: filed.to_owned(),
            accepted: 0,
            cusip: cusip.to_owned(),
            kind: SHARE_KIND.to_owned(),
            option: None,
            amount,
        }
    }

    fn counts_of(result: &BTreeMap<String, features::Funds>, cusip: &str) -> (f64, f64) {
        match result.get(cusip) {
            Some(features::Funds::Counts { increasing, decreasing }) => (*increasing, *decreasing),
            other => panic!("{cusip}: {other:?}"),
        }
    }

    #[test]
    fn a_restatement_that_is_ignored_and_leaves_the_earlier_report_counting() {
        let papers = [
            paper(&[1], "before", None, BEFORE, "2026-02-10", "AAA", 100.0),
            paper(&[1], "original", None, QUARTER, "2026-05-01", "AAA", 120.0),
            paper(
                &[1],
                "restated",
                Some("RESTATEMENT"),
                QUARTER,
                "2026-05-05",
                "AAA",
                80.0,
            ),
        ];
        let result = counts(&papers, QUARTER, BEFORE).unwrap();
        assert_eq!(counts_of(&result, "AAA"), (0.0, 1.0));
    }

    #[test]
    fn new_holdings_that_are_ignored_instead_of_added() {
        let papers = [
            paper(&[1], "before", None, BEFORE, "2026-02-10", "AAA", 100.0),
            paper(&[1], "base", None, QUARTER, "2026-05-01", "AAA", 100.0),
            paper(&[1], "added", Some("NEW HOLDINGS"), QUARTER, "2026-05-05", "AAA", 50.0),
        ];
        let result = counts(&papers, QUARTER, BEFORE).unwrap();
        assert_eq!(counts_of(&result, "AAA"), (1.0, 0.0));
    }

    #[test]
    fn a_late_report_that_replaces_a_timely_one() {
        let papers = [
            paper(&[1], "before", None, BEFORE, "2026-02-10", "AAA", 100.0),
            paper(&[1], "timely", None, QUARTER, "2026-05-01", "AAA", 120.0),
            paper(&[1], "late", Some("RESTATEMENT"), QUARTER, "2026-05-16", "AAA", 80.0),
        ];
        let result = counts(&papers, QUARTER, BEFORE).unwrap();
        assert_eq!(counts_of(&result, "AAA"), (1.0, 0.0));
    }

    #[test]
    fn an_option_row_that_counts_toward_a_holding() {
        let mut option = paper(&[1], "quarter", None, QUARTER, "2026-05-01", "AAA", 50.0);
        option.option = Some("Call".to_owned());
        let mut other_kind = paper(&[1], "quarter", None, QUARTER, "2026-05-01", "BBB", 50.0);
        other_kind.kind = "PRN".to_owned();
        let papers = [
            paper(&[1], "before", None, BEFORE, "2026-02-10", "AAA", 100.0),
            paper(&[1], "quarter", None, QUARTER, "2026-05-01", "AAA", 100.0),
            option,
            other_kind,
        ];
        let result = counts(&papers, QUARTER, BEFORE).unwrap();
        assert_eq!(counts_of(&result, "AAA"), (0.0, 0.0));
        assert!(!result.contains_key("BBB"));
    }

    #[test]
    fn two_rows_of_one_paper_in_one_report_that_overwrite_instead_of_add() {
        let papers = [
            paper(&[1], "before", None, BEFORE, "2026-02-10", "AAA", 100.0),
            paper(&[1], "quarter", None, QUARTER, "2026-05-01", "AAA", 60.0),
            paper(&[1], "quarter", None, QUARTER, "2026-05-01", "AAA", 60.0),
        ];
        let result = counts(&papers, QUARTER, BEFORE).unwrap();
        assert_eq!(counts_of(&result, "AAA"), (1.0, 0.0));
    }

    #[test]
    fn a_fund_that_is_new_counts_as_a_rise() {
        let papers = [
            paper(&[1], "before", None, BEFORE, "2026-02-10", "AAA", 100.0),
            paper(&[1], "quarter", None, QUARTER, "2026-05-01", "AAA", 100.0),
            paper(&[2], "new-quarter", None, QUARTER, "2026-05-01", "AAA", 50.0),
            paper(&[2], "new-quarter", None, QUARTER, "2026-05-01", "BBB", 50.0),
        ];
        let result = counts(&papers, QUARTER, BEFORE).unwrap();
        assert_eq!(counts_of(&result, "AAA"), (0.0, 0.0));
        assert_eq!(counts_of(&result, "BBB"), (0.0, 0.0));
    }

    #[test]
    fn a_zero_share_total_that_counts_as_a_holding() {
        let papers = [
            paper(&[1], "before", None, BEFORE, "2026-02-10", "AAA", 0.0),
            paper(&[1], "quarter", None, QUARTER, "2026-05-01", "AAA", 100.0),
            paper(&[2], "before", None, BEFORE, "2026-02-10", "BBB", 100.0),
            paper(&[2], "quarter", None, QUARTER, "2026-05-01", "BBB", 0.0),
            paper(&[3], "before", None, BEFORE, "2026-02-10", "CCC", 0.0),
            paper(&[3], "quarter", None, QUARTER, "2026-05-01", "CCC", 0.0),
        ];
        let result = counts(&papers, QUARTER, BEFORE).unwrap();
        assert_eq!(counts_of(&result, "AAA"), (0.0, 0.0));
        assert_eq!(counts_of(&result, "BBB"), (0.0, 0.0));
        assert!(!result.contains_key("CCC"));
    }

    #[test]
    fn a_quarter_pair_that_is_not_two_neighbouring_quarter_ends() {
        assert!(counts(&[], "2026-04-30", BEFORE).is_err());
        assert!(counts(&[], QUARTER, "2025-09-30").is_err());
        assert!(counts(&[], BEFORE, QUARTER).is_err());
    }
}
