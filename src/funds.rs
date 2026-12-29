//! Counting, from the 13F reports themselves, how many funds raised and cut their holding of each stock.
//!
//! A fund's report for a quarter is its last base report (anything but `NEW HOLDINGS`) plus the `NEW HOLDINGS`
//! reports filed after it. A report filed after the day on which it was due is ignored completely.

use std::collections::{BTreeMap, btree_map::Entry};

use crate::{Fault, calendar::Date, features};

/// The last day for a report of the quarter with this end: 45 days after it, or the next working day of the SEC. Of its
/// holidays only Presidents' Day can come then, and the exchange is closed on it too.
pub(crate) fn due(end: Date) -> Result<Date, Fault> {
    let mut due = end.days_later(45);
    while !due.is_trading_day()? {
        due = due.next();
    }
    Ok(due)
}

const NEW_HOLDINGS: &str = "NEW HOLDINGS";
const SHARE_KIND: &str = "SH";

/// The end of the newest quarter whose reports were all due before this day. The day's own come later in the evening.
pub(crate) fn newest(on: Date) -> Result<Date, Fault> {
    let newest = on.newest_quarter_end();
    if due(newest)? < on {
        return Ok(newest);
    }
    // The one before it was due while this one ran.
    let before = newest.quarter_end_before();
    before.ok_or_else(|| Fault::Input("this is no end of a quarter".into()))
}

/// One row of one report.
#[derive(Clone, Debug)]
pub struct Paper {
    /// All who report together.
    pub holders: Vec<u64>,
    pub accession: String,
    pub amendment: Option<String>,
    pub period: String,
    pub filed: String,
    pub accepted: i64,
    /// Whatever stands for a stock, the same for all its CUSIPs. Nothing for one that isn't counted: the report still
    /// replaces an earlier one of the same fund.
    pub stock: Option<String>,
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

fn add_row<'a>(report: &mut Report<'a>, paper: &'a Paper) {
    let Some(stock) = paper
        .stock
        .as_deref()
        .filter(|_| paper.option.is_none() && paper.kind == SHARE_KIND)
    else {
        return;
    };
    *report.holdings.entry(stock).or_insert(0.0) += paper.amount;
}

/// Counts, by stock, the funds that raised and cut their holding from `before` to `quarter`.
pub fn counts(papers: &[Paper], quarter: &str, before: &str) -> Result<BTreeMap<String, features::Funds>, Fault> {
    let quarter_date = Date::parse(quarter)?;
    let before_date = Date::parse(before)?;
    if quarter_date.quarter_end_before() != Some(before_date) {
        return Err(Fault::Input("these are not the ends of two quarters in a row".into()));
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
                    late: filed_date > due(period_date)?,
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
            for (stock, amount) in &report.holdings {
                *total.entry(stock).or_insert(0.0) += *amount;
            }
        }
        total.retain(|_, amount| *amount > 0.0);
    }

    // Without any of our stocks in what counts for a quarter, it says nothing about the funds.
    let ours = |slot: u8| holdings.iter().any(|(of, held)| of.1 == slot && !held.is_empty());
    if !(ours(0) && ours(1)) {
        return Err(Fault::Input(
            "no report of one of the quarters has any stock of ours".into(),
        ));
    }

    let empty: BTreeMap<&str, f64> = BTreeMap::new();
    let mut moved: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for fund_id in 0..fund_ids.len() {
        let before_held = holdings.get(&(fund_id, 0)).unwrap_or(&empty);
        let quarter_held = holdings.get(&(fund_id, 1)).unwrap_or(&empty);
        for (stock, before_amount) in before_held {
            let count = moved.entry((*stock).to_owned()).or_insert((0.0, 0.0));
            if let Some(quarter_amount) = quarter_held.get(*stock) {
                if *quarter_amount > *before_amount {
                    count.0 += 1.0;
                } else if *quarter_amount < *before_amount {
                    count.1 += 1.0;
                }
            }
        }
        for stock in quarter_held.keys().copied() {
            if !before_held.contains_key(stock) {
                moved.entry(stock.to_owned()).or_insert((0.0, 0.0));
            }
        }
    }
    Ok(moved
        .into_iter()
        .map(|(stock, (increasing, decreasing))| (stock, features::Funds::Counts { increasing, decreasing }))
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
        stock: &str,
        amount: f64,
    ) -> Paper {
        Paper {
            holders: holders.to_vec(),
            accession: accession.to_owned(),
            amendment: amendment.map(str::to_owned),
            period: period.to_owned(),
            filed: filed.to_owned(),
            accepted: 0,
            stock: Some(stock.to_owned()),
            kind: SHARE_KIND.to_owned(),
            option: None,
            amount,
        }
    }

    fn counts_of(result: &BTreeMap<String, features::Funds>, stock: &str) -> (f64, f64) {
        match result.get(stock) {
            Some(features::Funds::Counts { increasing, decreasing }) => (*increasing, *decreasing),
            other => panic!("{stock}: {other:?}"),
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
    fn a_report_that_was_due_after_a_weekend_is_late() {
        // The first is on a Saturday before Presidents' Day.
        for (end, last) in [
            (BEFORE, "2026-02-17"),
            (QUARTER, "2026-05-15"),
            ("2026-09-30", "2026-11-16"),
        ] {
            let (end, last) = (Date::parse(end).unwrap(), Date::parse(last).unwrap());
            assert_eq!(due(end).unwrap(), last);
            // All of its reports are there on the day after.
            assert_eq!(newest(last).unwrap(), end.quarter_end_before().unwrap());
            assert_eq!(newest(last.next()).unwrap(), end);
        }
    }

    #[test]
    fn a_quarter_of_which_nothing_counts_passes_for_one_without_moves() {
        let timely = paper(&[1], "quarter", None, QUARTER, "2026-05-01", "AAA", 100.0);
        let before = |filed| paper(&[1], "before", None, BEFORE, filed, "AAA", 100.0);
        assert!(counts(&[before("2026-02-17"), timely.clone()], QUARTER, BEFORE).is_ok());
        let late = [before("2026-02-18"), timely.clone()];
        for papers in [&late[..], &[timely], &[before("2026-02-10")]] {
            assert!(counts(papers, QUARTER, BEFORE).is_err());
        }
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
        let fault = counts(&[], QUARTER, "2025-09-30").unwrap_err().to_string();
        assert!(!fault.contains("2025"), "{fault}");
        assert!(counts(&[], BEFORE, QUARTER).is_err());
    }
}
