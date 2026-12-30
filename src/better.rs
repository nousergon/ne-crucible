//! A confidence sequence for paired daily model differences.

use crate::Fault;

#[derive(Debug)]
pub struct Sequence {
    pub mean: f64,
    pub lower: f64,
    pub upper: f64,
    pub days: usize,
}

impl Sequence {
    pub fn better(&self) -> bool {
        self.lower > 0.0
    }
}

/// Robbins' normal mixture (Howard, Ramdas, McAuliffe and Sekhon, 2021).
/// The differences must have a common conditional mean and be conditionally sub-Gaussian
/// with scale at most `sigma`. Fix `sigma`, `rho` and `alpha` before looking at the data.
pub fn sequence(differences: &[f64], sigma: f64, rho: f64, alpha: f64) -> Result<Sequence, Fault> {
    if differences.is_empty() || differences.iter().any(|x| !x.is_finite()) {
        return Err(Fault::Input("model differences must be nonempty and finite".into()));
    }
    if !sigma.is_finite() || sigma <= 0.0 || !rho.is_finite() || rho <= 0.0 || !(0.0 < alpha && alpha < 1.0) {
        return Err(Fault::Input("invalid confidence sequence parameters".into()));
    }

    let days = differences.len();
    let n = days as f64;
    let mean = differences.iter().sum::<f64>() / n;
    let scale = n.sqrt() * rho;
    // The radius is sigma * sqrt(1 + scale²) / scale times the root below.
    // Factor out large scales and use ln_1p so small ones don't round away inside the log.
    let root = |log_scale: f64| (2.0 * (log_scale - alpha.ln()) / n).sqrt();
    let radius = if scale < 1.0 {
        let square = scale * scale;
        (sigma / scale) * ((1.0 + square).sqrt() * root(square.ln_1p() / 2.0))
    } else {
        let inverse = scale.recip();
        let square = inverse * inverse;
        let log_scale = rho.ln() + n.ln() / 2.0 + square.ln_1p() / 2.0;
        sigma * ((1.0 + square).sqrt() * root(log_scale))
    };
    let lower = mean - radius;
    let upper = mean + radius;
    if radius <= 0.0 || !lower.is_finite() || !upper.is_finite() {
        return Err(Fault::Input("confidence sequence is out of range".into()));
    }
    Ok(Sequence {
        mean,
        lower,
        upper,
        days,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFFERENCES: [f64; 100] = [0.02; 100];

    #[test]
    fn normal_mixture_gives_the_wrong_radius_or_misses_a_positive_lower_bound() {
        let result = sequence(&DIFFERENCES, 0.05, 1.0, 0.05).unwrap();
        assert_eq!(result.days, DIFFERENCES.len());
        assert!((result.mean - DIFFERENCES[0]).abs() < 1e-9);
        for radius in [result.mean - result.lower, result.upper - result.mean] {
            assert!((radius - 0.016365093).abs() < 1e-9);
        }
        assert!(result.better());
    }

    #[test]
    fn a_stricter_alpha_still_declares_a_winner() {
        assert!(!sequence(&DIFFERENCES, 0.05, 1.0, 0.0000001).unwrap().better());
    }

    #[test]
    fn a_lower_bound_touching_zero_declares_a_winner() {
        let radius = sequence(&[0.0], 0.05, 1.0, 0.05).unwrap().upper;
        let result = sequence(&[radius], 0.05, 1.0, 0.05).unwrap();
        assert_eq!(result.lower, 0.0);
        assert!(!result.better());
    }

    #[test]
    fn the_radius_does_not_shrink_with_more_days() {
        let short = sequence(&DIFFERENCES[..10], 0.05, 1.0, 0.05).unwrap();
        let long = sequence(&DIFFERENCES, 0.05, 1.0, 0.05).unwrap();
        assert!(long.upper - long.mean < short.upper - short.mean);
    }

    #[test]
    fn missing_or_non_finite_differences_produce_bounds() {
        assert!(sequence(&[], 0.05, 1.0, 0.05).is_err());
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(sequence(&[0.02, bad], 0.05, 1.0, 0.05).is_err());
        }
    }

    #[test]
    fn invalid_parameters_produce_bounds() {
        for bad in [-1.0, 0.0, f64::NAN, f64::INFINITY] {
            assert!(sequence(&DIFFERENCES, bad, 1.0, 0.05).is_err());
            assert!(sequence(&DIFFERENCES, 0.05, bad, 0.05).is_err());
            assert!(sequence(&DIFFERENCES, 0.05, 1.0, bad).is_err());
        }
        assert!(sequence(&DIFFERENCES, 0.05, 1.0, 1.0).is_err());
    }

    #[test]
    fn squaring_a_large_rho_overflows_a_representable_bound() {
        let result = sequence(&[0.0, 0.0], 1.0, f64::MAX, 0.05).unwrap();
        let expected = (f64::MAX.ln() + 2.0_f64.ln() / 2.0 - 0.05_f64.ln()).sqrt();
        assert!((result.upper - expected).abs() < 1e-9);
    }

    #[test]
    fn a_small_rho_is_rounded_away_inside_the_log() {
        let result = sequence(&[0.0], 1.0, 1e-10, 1.0 - f64::EPSILON / 2.0).unwrap();
        assert!((result.upper - 149.014_967_343_898_5).abs() < 1e-9);
    }

    #[test]
    fn an_unrepresentable_upper_bound_reports_success() {
        assert!(sequence(&[f64::MAX], f64::MAX, 1.0, 0.05).is_err());
    }
}
