//! Which of the day's features have more gaps or have stopped varying across stocks.

use std::collections::{BTreeMap, BTreeSet};

use crate::Fault;

/// The share of each column that isn't finite. An empty column is all gaps.
pub fn of(columns: &BTreeMap<String, Vec<f64>>) -> Result<BTreeMap<String, f64>, Fault> {
    let rows = columns.values().next().map_or(0, Vec::len);
    let mut gaps = BTreeMap::new();
    for (name, values) in columns {
        if values.len() != rows {
            return Err(Fault::Input("feature columns have different lengths".into()));
        }
        let share = if rows == 0 {
            1.0
        } else {
            values.iter().filter(|x| !x.is_finite()).count() as f64 / rows as f64
        };
        gaps.insert(name.clone(), share);
    }
    Ok(gaps)
}

#[derive(Debug, PartialEq)]
pub struct Worse {
    pub column: String,
    pub before: f64,
    pub today: f64,
}

impl Worse {
    fn rise(&self) -> f64 {
        self.today - self.before
    }
}

/// The largest rises first. A new column starts at zero gaps and a lost one is all gaps.
/// A non-finite threshold or gap share is a fault, not a column to skip.
pub fn worse(before: &BTreeMap<String, f64>, today: &BTreeMap<String, f64>, more: f64) -> Result<Vec<Worse>, Fault> {
    if !more.is_finite() {
        return Err(Fault::Input("the gap threshold isn't finite".into()));
    }
    let names: BTreeSet<_> = before.keys().chain(today.keys()).collect();
    let mut rises = Vec::new();
    for name in names {
        let change = Worse {
            column: name.clone(),
            before: before.get(name).copied().unwrap_or(0.0),
            today: today.get(name).copied().unwrap_or(1.0),
        };
        let rise = change.rise();
        // A finite rise requires both shares to be finite.
        if !rise.is_finite() {
            return Err(Fault::Input("the change in gap shares isn't finite".into()));
        }
        if rise > more {
            rises.push(change);
        }
    }
    // The stable sort keeps equal rises in name order.
    rises.sort_by(|a, b| b.rise().total_cmp(&a.rise()));
    Ok(rises)
}

/// One finite number across all stocks today, where there were at least two distinct finite numbers before.
pub fn stuck(before: &BTreeMap<String, Vec<f64>>, today: &BTreeMap<String, Vec<f64>>) -> Vec<String> {
    let mut stuck = Vec::new();
    for (name, values) in today {
        let Some((&first, rest)) = values.split_first() else {
            continue;
        };
        if !first.is_finite() || rest.iter().any(|&x| x != first) {
            continue;
        }
        let mut known = before.get(name).into_iter().flatten().filter(|x| x.is_finite());
        if let Some(old) = known.next()
            && known.any(|x| x != old)
        {
            stuck.push(name.clone());
        }
    }
    stuck
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_a_rise_from_one_gap_in_four_to_three() {
        let before = of(&BTreeMap::from([("a".into(), vec![f64::NAN, 1.0, 2.0, 3.0])])).unwrap();
        let today = of(&BTreeMap::from([(
            "a".into(),
            vec![f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 3.0],
        )]))
        .unwrap();
        assert_eq!(
            worse(&before, &today, 0.1).unwrap(),
            [Worse {
                column: "a".into(),
                before: 0.25,
                today: 0.75,
            }]
        );
    }

    #[test]
    fn reporting_a_rise_exactly_at_the_limit() {
        let before = BTreeMap::from([("a".into(), 0.25)]);
        let today = BTreeMap::from([("a".into(), 0.5), ("new".into(), 0.25)]);
        assert!(worse(&before, &today, 0.25).unwrap().is_empty());
    }

    #[test]
    fn overlooking_a_lost_column_or_ranking_it_below_smaller_rises() {
        let before = BTreeMap::from([("z".into(), 0.0), ("b".into(), 0.25)]);
        let today = BTreeMap::from([("a".into(), 0.5), ("b".into(), 0.75)]);
        let rises = worse(&before, &today, 0.1).unwrap();
        assert_eq!(
            rises.iter().map(|r| r.column.as_str()).collect::<Vec<_>>(),
            ["z", "a", "b"]
        );
        assert_eq!(rises[0].today, 1.0);
        assert_eq!(rises[1].before, 0.0);
    }

    #[test]
    fn an_invalid_threshold_looks_like_no_regressions() {
        let empty = BTreeMap::new();
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(worse(&empty, &empty, bad).is_err());
        }
    }

    #[test]
    fn an_invalid_share_leaves_a_partial_report() {
        let before = BTreeMap::from([("a".into(), 0.0), ("b".into(), 0.25)]);
        let today = BTreeMap::from([("a".into(), 0.5), ("b".into(), 0.25)]);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut bad_before = before.clone();
            bad_before.insert("b".into(), bad);
            assert!(worse(&bad_before, &today, 0.1).is_err());

            let mut bad_today = today.clone();
            bad_today.insert("b".into(), bad);
            assert!(worse(&before, &bad_today, 0.1).is_err());
        }
    }

    #[test]
    fn an_empty_or_short_column_passes_as_complete() {
        let mut columns = BTreeMap::from([("a".into(), vec![])]);
        assert_eq!(of(&columns).unwrap()["a"], 1.0);
        columns.insert("b".into(), vec![1.0]);
        assert!(of(&columns).is_err());
    }

    #[test]
    fn confusing_a_newly_stuck_column_with_one_always_zero() {
        let before = BTreeMap::from([("a".into(), vec![0.0, 1.0]), ("b".into(), vec![0.0, 0.0])]);
        let today = BTreeMap::from([("a".into(), vec![0.0, 0.0]), ("b".into(), vec![0.0, 0.0])]);
        assert_eq!(stuck(&before, &today), ["a"]);
    }
}
