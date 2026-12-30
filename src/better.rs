//! Comparing two models on the same days, however often one looks.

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

/// Robbins' normal mixture confidence sequence (Howard et al., 2021).
/// Fix the daily sub-Gaussian scale sigma, mixture parameter rho and error probability
/// alpha before the first look and keep them the same at every look.
pub fn sequence(differences: &[f64], sigma: f64, rho: f64, alpha: f64) -> Result<Sequence, Fault> {
    if differences.is_empty() || differences.iter().any(|x| !x.is_finite()) {
        return Err(Fault::Input("daily differences are missing or not finite".into()));
    }
    let positive = |x: f64| x.is_finite() && x > 0.0;
    if !positive(sigma) || !positive(rho) || !positive(alpha) || alpha >= 1.0 {
        return Err(Fault::Input("invalid confidence sequence parameters".into()));
    }

    let days = differences.len();
    let n = days as f64;
    let mean = differences.iter().sum::<f64>() / n;
    let scaled = n * rho * rho;
    let radius = sigma * ((1.0 + scaled) / scaled / n * (scaled.ln_1p() - 2.0 * alpha.ln())).sqrt();
    let lower = mean - radius;
    let upper = mean + radius;
    if !lower.is_finite() || !upper.is_finite() || radius == 0.0 {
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

    #[test]
    fn missing_a_clear_lead_after_a_hundred_days() {
        let result = sequence(&[0.02; 100], 0.05, 1.0, 0.05).unwrap();
        assert_eq!(result.days, 100);
        assert!((result.mean - 0.02).abs() < 1e-15);
        for radius in [result.upper - result.mean, result.mean - result.lower] {
            assert!((radius - 0.016365093).abs() < 1e-9);
        }
        assert!(result.better());
    }

    #[test]
    fn claiming_a_lead_when_the_lower_bound_is_zero() {
        let radius = sequence(&[0.0], 1.0, 1.0, 0.05).unwrap().upper;
        assert!(!sequence(&[radius], 1.0, 1.0, 0.05).unwrap().better());
    }

    #[test]
    fn claiming_a_lead_at_a_stricter_error_probability() {
        assert!(!sequence(&[0.02; 100], 0.05, 1.0, 0.0000001).unwrap().better());
    }

    #[test]
    fn the_radius_not_falling_with_more_days() {
        let radius = |days| sequence(&vec![0.0; days], 0.05, 0.5, 0.05).unwrap().upper;
        assert!(radius(100) < radius(10));
    }

    #[test]
    fn reporting_a_comparison_from_missing_days_or_invalid_parameters() {
        assert!(sequence(&[], 1.0, 1.0, 0.05).is_err());
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(sequence(&[0.0, bad], 1.0, 1.0, 0.05).is_err());
        }
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(sequence(&[0.0], bad, 1.0, 0.05).is_err());
            assert!(sequence(&[0.0], 1.0, bad, 0.05).is_err());
            assert!(sequence(&[0.0], 1.0, 1.0, bad).is_err());
        }
        assert!(sequence(&[0.0], 1.0, 1.0, 1.0).is_err());
    }
}
