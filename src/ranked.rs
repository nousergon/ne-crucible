//! How well the day's scores ranked the returns, and the uncertainty across days.

use std::collections::BTreeMap;

use crate::Fault;

/// Spearman's rank correlation on the shared names. Non-finite inputs are refused, even for
/// unshared names. Fewer than three pairs, or no spread on either side, gives no correlation.
pub fn agreement(scores: &BTreeMap<String, f64>, returns: &BTreeMap<String, f64>) -> Result<Option<f64>, Fault> {
    if scores.values().chain(returns.values()).any(|x| !x.is_finite()) {
        return Err(Fault::Input(
            "scores or returns for rank agreement are not finite".into(),
        ));
    }
    let (scores, returns): (Vec<_>, Vec<_>) = scores
        .iter()
        .filter_map(|(name, &score)| returns.get(name).map(|&outcome| (score, outcome)))
        .unzip();
    if scores.len() < 3 {
        return Ok(None);
    }

    let scores = centred_ranks(&scores);
    let returns = centred_ranks(&returns);
    let squares = |ranks: &[f64]| ranks.iter().map(|r| r * r).sum::<f64>();
    let spread = (squares(&scores) * squares(&returns)).sqrt();
    if spread == 0.0 {
        return Ok(None);
    }
    let cross: f64 = scores.iter().zip(returns).map(|(s, r)| s * r).sum();
    Ok(Some((cross / spread).clamp(-1.0, 1.0)))
}

fn centred_ranks(values: &[f64]) -> Vec<f64> {
    let mut order: Vec<_> = (0..values.len()).collect();
    order.sort_unstable_by(|&a, &b| values[a].total_cmp(&values[b]));
    let mut ranks = vec![0.0; values.len()];
    let centre = (values.len() as f64 - 1.0) / 2.0;
    let mut first = 0;
    while first < order.len() {
        let mut end = first + 1;
        while end < order.len() && values[order[end]] == values[order[first]] {
            end += 1;
        }
        let rank = (first as f64 + (end - 1) as f64) / 2.0 - centre;
        for &i in &order[first..end] {
            ranks[i] = rank;
        }
        first = end;
    }
    ranks
}

pub(crate) fn enough(days: usize, lags: usize) -> bool {
    days.checked_sub(2).is_some_and(|limit| lags <= limit)
}

pub(crate) fn finite(days: &[f64]) -> bool {
    days.iter().all(|x| x.is_finite())
}

/// The mean of consecutive daily correlations and its Newey-West standard error, with Bartlett
/// weights and the number of days as the divisor for every autocovariance.
/// An insufficient or non-finite series gives no estimate.
pub fn mean(days: &[f64], lags: usize) -> Option<(f64, f64)> {
    if !enough(days.len(), lags) || !finite(days) {
        return None;
    }
    let n = days.len() as f64;
    let mean = days.iter().sum::<f64>() / n;
    let centred: Vec<_> = days.iter().map(|day| day - mean).collect();
    let covariance = |lag| centred.iter().zip(&centred[lag..]).map(|(a, b)| a * b).sum::<f64>() / n;
    let mut variance = covariance(0);
    for lag in 1..=lags {
        let weight = 1.0 - lag as f64 / (lags + 1) as f64;
        variance += 2.0 * weight * covariance(lag);
    }
    if !variance.is_finite() {
        return None;
    }
    // The weighted variance is nonnegative; rounding can put it just below zero.
    Some((mean, (variance.max(0.0) / n).sqrt()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(values: &[f64]) -> BTreeMap<String, f64> {
        values.iter().enumerate().map(|(i, &x)| (i.to_string(), x)).collect()
    }

    fn measured(scores: &[f64], returns: &[f64]) -> f64 {
        agreement(&named(scores), &named(returns)).unwrap().unwrap()
    }

    #[test]
    fn a_swapped_pair_giving_the_wrong_rank_correlation() {
        assert!((measured(&[1.0, 2.0, 3.0, 4.0], &[1.0, 3.0, 2.0, 4.0]) - 0.8).abs() < 1e-15);
    }

    #[test]
    fn ties_getting_separate_ranks_instead_of_their_mean() {
        let expected = 3.0 / 12.0_f64.sqrt();
        let returns = [1.0, 2.0, 3.0];
        for scores in [[1.0, 1.0, 2.0], [-0.0, 0.0, 2.0]] {
            assert!((measured(&scores, &returns) - expected).abs() < 1e-15);
            assert!((measured(&returns, &scores) - expected).abs() < 1e-15);
        }
    }

    #[test]
    fn the_reverse_order_not_giving_negative_one() {
        assert_eq!(measured(&[1.0, 2.0, 3.0], &[3.0, 2.0, 1.0]), -1.0);
    }

    #[test]
    fn unshared_names_changing_the_correlation() {
        let mut scores = named(&[1.0, 2.0, 3.0]);
        let mut returns = named(&[2.0, 3.0, 1.0]);
        scores.insert("score only".into(), 1.5);
        returns.insert("return only".into(), 2.5);
        assert_eq!(agreement(&scores, &returns).unwrap(), Some(-0.5));
    }

    #[test]
    fn fewer_than_three_shared_names_producing_a_correlation() {
        assert_eq!(agreement(&named(&[1.0, 2.0, 3.0]), &named(&[1.0, 2.0])).unwrap(), None);
    }

    #[test]
    fn a_constant_side_counting_as_zero_correlation() {
        let flat = named(&[1.0, 1.0, 1.0]);
        let varied = named(&[1.0, 2.0, 3.0]);
        assert_eq!(agreement(&flat, &varied).unwrap(), None);
        assert_eq!(agreement(&varied, &flat).unwrap(), None);
    }

    #[test]
    fn non_finite_input_passing_when_agreement_is_unmeasurable() {
        let empty = BTreeMap::new();
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let bad = named(&[value]);
            assert!(agreement(&bad, &empty).is_err());
            assert!(agreement(&empty, &bad).is_err());
        }
    }

    #[test]
    fn zero_lags_using_a_sample_divisor_for_the_standard_error() {
        let (average, error) = mean(&[0.0, 0.5, 1.0], 0).unwrap();
        assert_eq!(average, 0.5);
        assert!((error - 0.5_f64.sqrt() / 3.0).abs() < 1e-15);
    }

    #[test]
    fn lagged_covariances_using_the_wrong_weights_or_divisors() {
        let (average, error) = mean(&[1.0, 1.0, 0.0, -1.0, -1.0], 2).unwrap();
        assert_eq!(average, 0.0);
        assert!((error - 6.0_f64.sqrt() / 5.0).abs() < 1e-15);
    }

    #[test]
    fn too_few_days_producing_a_standard_error() {
        assert_eq!(mean(&[0.0, 0.5, 1.0], 2), None);
        assert_eq!(mean(&[0.0, 0.5, 1.0], usize::MAX), None);
        assert!(mean(&[0.0, 0.5, 1.0], 1).is_some());
    }

    #[test]
    fn a_non_finite_day_producing_a_summary() {
        assert_eq!(mean(&[0.0, f64::NAN], 0), None);
    }
}
