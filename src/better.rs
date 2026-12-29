//! An anytime comparison from paired daily differences.

use crate::Fault;

#[derive(Clone, Copy, Debug)]
pub struct Sequence {
    pub mean: f64,
    pub lower: f64,
    pub upper: f64,
    pub days: usize,
}

impl Sequence {
    /// Whether the first model is better, when the differences are first minus second.
    pub fn better(&self) -> bool {
        self.lower > 0.0
    }
}

/// Robbins' normal-mixture confidence sequence (Howard et al., 2021).
/// For a common mean and conditionally sub-Gaussian differences, `sigma` bounds the per-day scale.
/// `rho` is the mixture scale and `alpha` the error level.
pub fn sequence(differences: &[f64], sigma: f64, rho: f64, alpha: f64) -> Result<Sequence, Fault> {
    let days = differences.len();
    if days == 0 || differences.iter().any(|d| !d.is_finite()) {
        return Err(Fault::Input("the daily differences must be nonempty and finite".into()));
    }
    if !(sigma.is_finite() && sigma > 0.0 && rho.is_finite() && rho > 0.0 && 0.0 < alpha && alpha < 1.0) {
        return Err(Fault::Input(
            "the confidence sequence parameters are out of range".into(),
        ));
    }

    let n = days as f64;
    let sum = differences.iter().sum::<f64>();
    let mean = if sum.is_finite() {
        sum / n
    } else {
        let scale = differences.iter().map(|d| d.abs()).fold(0.0, f64::max);
        (differences.iter().map(|d| d / scale).sum::<f64>() / n) * scale
    };

    // With t = sqrt(n) * rho, the radius is sigma / sqrt(n) times sqrt(1 + 1/t²)
    // times sqrt(2 * ln(sqrt(1 + t²) / alpha)). Work in logs so neither t² nor 1/t² can overflow.
    let log_n = n.ln();
    let log_t = 0.5 * log_n + rho.ln();
    let tail = 0.5 * (-2.0 * log_t.abs()).exp().ln_1p();
    let log_ratio = log_t.max(0.0) + tail - alpha.ln();
    let radius = (sigma.ln() - 0.5 * log_n + (-log_t).max(0.0) + tail + 0.5 * (2.0 * log_ratio).ln()).exp();
    let (lower, upper) = (mean - radius, mean + radius);
    if radius == 0.0 || !lower.is_finite() || !upper.is_finite() {
        return Err(Fault::Input("the confidence sequence bounds are out of range".into()));
    }
    Ok(Sequence {
        mean,
        lower,
        upper,
        days,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const DIFFERENCES: [f64; 100] = [0.02; 100];

    fn compare(days: usize, alpha: f64) -> Sequence {
        sequence(&DIFFERENCES[..days], 0.05, 1.0, alpha).unwrap()
    }

    #[test]
    fn normal_mixture_gives_the_wrong_bounds_or_misses_a_clear_gain() {
        let result = compare(DIFFERENCES.len(), 0.05);
        let radius = 0.016365093;
        assert_eq!(result.days, DIFFERENCES.len());
        assert!((result.mean - DIFFERENCES[0]).abs() < 1e-9);
        assert!((result.mean - result.lower - radius).abs() < 1e-9);
        assert!((result.upper - result.mean - radius).abs() < 1e-9);
        assert!(result.better());
    }

    #[test]
    fn a_stricter_error_level_still_calls_the_gain_clear() {
        assert!(!compare(DIFFERENCES.len(), 0.0000001).better());
    }

    #[test]
    fn a_bound_touching_zero_calls_the_gain_clear() {
        let zero = sequence(&[0.0], 0.05, 1.0, 0.05).unwrap();
        let result = sequence(&[zero.upper], 0.05, 1.0, 0.05).unwrap();
        assert!(!result.better());
    }

    #[test]
    fn more_days_do_not_narrow_the_bounds() {
        let early = compare(10, 0.05);
        let late = compare(DIFFERENCES.len(), 0.05);
        assert!(late.upper - late.mean < early.upper - early.mean);
    }

    #[test]
    fn missing_or_nonfinite_differences_give_a_result() {
        assert!(sequence(&[], 0.05, 1.0, 0.05).is_err());
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(sequence(&[0.02, bad], 0.05, 1.0, 0.05).is_err());
        }
    }

    #[test]
    fn invalid_parameters_give_a_result() {
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(sequence(&DIFFERENCES, bad, 1.0, 0.05).is_err());
            assert!(sequence(&DIFFERENCES, 0.05, bad, 0.05).is_err());
            assert!(sequence(&DIFFERENCES, 0.05, 1.0, bad).is_err());
        }
        for bad in [1.0, 2.0] {
            assert!(sequence(&DIFFERENCES, 0.05, 1.0, bad).is_err());
        }
    }

    #[test]
    fn squaring_the_mixture_scale_loses_representable_bounds() {
        let alpha = 0.05_f64;
        let log_alpha = alpha.ln();
        for (sigma, rho, expected) in [
            (1e-200, 1e-200, (-2.0 * log_alpha).sqrt()),
            (1.0, 1e200, (2.0 * (1e200_f64.ln() - log_alpha)).sqrt()),
        ] {
            let result = sequence(&[0.0], sigma, rho, alpha).unwrap();
            assert!((result.upper - expected).abs() < 1e-9);
        }
    }

    #[test]
    fn an_overflowing_sum_loses_a_representable_mean() {
        let result = sequence(&[f64::MAX; 2], 0.05, 1.0, 0.05).unwrap();
        assert_eq!(result.mean, f64::MAX);
    }

    #[test]
    fn an_unrepresentable_radius_gives_a_result() {
        assert!(sequence(&[0.0], f64::MAX, 1.0, 0.05).is_err());
    }
}
