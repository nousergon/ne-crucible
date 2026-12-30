//! Combinatorial purged cross-validation (López de Prado, Advances in Financial Machine Learning,
//! chapters 7 and 12).

use crate::Fault;

#[derive(Debug)]
pub struct Fold {
    pub learn: Vec<usize>,
    pub test: Vec<usize>,
}

/// Choose test groups in lexicographic order. Leave out learning sessions whose labels reach a
/// test session, and those within `ahead + embargo` sessions after a test session.
pub fn purged(days: usize, groups: usize, tested: usize, ahead: usize, embargo: usize) -> Result<Vec<Fold>, Fault> {
    if groups < 2 || tested == 0 || tested >= groups || days < groups {
        return Err(Fault::Input("invalid cross-validation groups".into()));
    }

    let size = days / groups;
    let extra = days % groups;
    let start = |group: usize| group * size + group.min(extra);
    let after = ahead.saturating_add(embargo);
    let mut choice: Vec<_> = (0..tested).collect();
    let mut folds = Vec::new();
    loop {
        let mut fold = Fold {
            learn: Vec::new(),
            test: Vec::new(),
        };
        let mut next = 0;
        for &group in &choice {
            let (first, end) = (start(group), start(group + 1));
            fold.test.extend(first..end);
            // Take only the gap between excluded ranges. Overlapping ranges leave no gap.
            fold.learn.extend(next..first.saturating_sub(ahead));
            next = end.saturating_add(after).min(days);
        }
        fold.learn.extend(next..days);
        if fold.learn.is_empty() {
            return Err(Fault::Input("a cross-validation fold has nothing to learn from".into()));
        }
        folds.push(fold);

        // Move the last group that has room, then put the rest as far left as possible.
        let Some((i, &group)) = choice
            .iter()
            .enumerate()
            .rfind(|&(i, &group)| group < groups - tested + i)
        else {
            break;
        };
        for (slot, group) in choice[i..].iter_mut().zip(group + 1..groups) {
            *slot = group;
        }
    }
    Ok(folds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_session_ahead_leaks_at_a_test_boundary() {
        let folds = purged(12, 4, 1, 1, 0).unwrap();
        assert_eq!(folds.len(), 4);
        assert_eq!(folds[1].test, [3, 4, 5]);
        assert_eq!(folds[1].learn, [0, 1, 7, 8, 9, 10, 11]);
    }

    #[test]
    fn a_pair_of_test_groups_is_missing_repeated_or_out_of_order() {
        let folds = purged(12, 6, 2, 0, 0).unwrap();
        assert_eq!(folds.len(), 15);
        assert!(folds.windows(2).all(|pair| pair[0].test < pair[1].test));
        let mut times = [0; 12];
        for fold in folds {
            for day in fold.test {
                times[day] += 1;
            }
        }
        assert_eq!(times, [5; 12]);
    }

    #[test]
    fn extra_sessions_do_not_go_to_the_first_groups() {
        let folds = purged(11, 4, 1, 0, 0).unwrap();
        let tested: Vec<_> = folds.into_iter().map(|fold| fold.test).collect();
        assert_eq!(tested, [vec![0, 1, 2], vec![3, 4, 5], vec![6, 7, 8], vec![9, 10]]);
    }

    #[test]
    fn a_day_is_learned_too_close_to_a_test_day_or_left_out_needlessly() {
        let days = 59;
        for (ahead, embargo) in [(0, 0), (3, 0), (0, 2), (4, 3)] {
            for fold in purged(days, 7, 3, ahead, embargo).unwrap() {
                let mut learn = Vec::new();
                for day in 0..days {
                    let mut excluded = false;
                    for &test in &fold.test {
                        if (day..=day + ahead).contains(&test) || (test..=test + ahead + embargo).contains(&day) {
                            excluded = true;
                        }
                    }
                    if !excluded {
                        learn.push(day);
                    }
                }
                assert_eq!(fold.learn, learn, "test days: {:?}", fold.test);
            }
        }
    }

    #[test]
    fn invalid_groups_produce_folds() {
        for (days, groups, tested) in [(12, 1, 1), (12, 4, 0), (12, 4, 4), (12, 4, 5), (3, 4, 1)] {
            assert!(purged(days, groups, tested, 0, 0).is_err());
        }
    }

    #[test]
    fn an_empty_learning_set_passes_or_a_long_embargo_wraps() {
        assert!(purged(3, 3, 1, 1, 0).is_err());
        for (ahead, embargo) in [(usize::MAX, 0), (1, usize::MAX)] {
            assert!(purged(12, 4, 1, ahead, embargo).is_err());
        }
    }
}
