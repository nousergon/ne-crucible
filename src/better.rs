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

/// Robbins' normal mixture confidence sequence at level 1 - alpha.
/// Keep sigma (the sub-Gaussian scale bound) and rho fixed across looks.
pub fn sequence(differences: &[f64], sigma: f64, rho: f64, alpha: f64) -> Result<Sequence, Fault> {
    if differences.is_empty() || differences.iter().any(|d| !d.is_finite()) {
        return Err(Fault::Input("the comparison needs finite daily differences".into()));
    }
    if !sigma.is_finite() || sigma <= 0.0 || !rho.is_finite() || rho <= 0.0 || !(0.0 < alpha && alpha < 1.0) {
        return Err(Fault::Input("invalid confidence sequence parameters".into()));
    }

    let days = differences.len();
    let n = days as f64;
    let mean = differences.iter().sum::<f64>() / n;
    let weight = n * rho * rho;
    let radius = sigma * ((1.0 + weight.recip()) / n * (weight.ln_1p() - 2.0 * alpha.ln())).sqrt();
    let lower = mean - radius;
    let upper = mean + radius;
    if !lower.is_finite() || !upper.is_finite() || radius == 0.0 {
        return Err(Fault::Input("the confidence sequence is out of range".into()));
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

    const DAYS: [f64; 100] = [0.02; 100];

    #[test]
    fn a_clear_gain_is_missed_if_the_radius_is_too_wide() {
        let result = sequence(&DAYS, 0.05, 1.0, 0.05).unwrap();
        assert_eq!(result.days, DAYS.len());
        assert!((result.mean - 0.02).abs() < 1e-12);
        assert!((result.upper - result.mean - 0.016365093).abs() < 1e-9);
        assert!(result.better());
    }

    #[test]
    fn a_gain_is_called_too_soon_if_alpha_is_ignored() {
        assert!(!sequence(&DAYS, 0.05, 1.0, 0.0000001).unwrap().better());
    }

    #[test]
    fn more_days_must_narrow_the_bounds() {
        let first = sequence(&DAYS[..50], 0.05, 1.0, 0.05).unwrap();
        let last = sequence(&DAYS, 0.05, 1.0, 0.05).unwrap();
        assert!(last.upper - last.lower < first.upper - first.lower);
    }

    #[test]
    fn missing_days_or_invalid_parameters_cannot_give_a_verdict() {
        assert!(sequence(&[], 1.0, 1.0, 0.05).is_err());
        assert!(sequence(&[0.02, f64::NAN], 1.0, 1.0, 0.05).is_err());
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(sequence(&DAYS, bad, 1.0, 0.05).is_err());
            assert!(sequence(&DAYS, 1.0, bad, 0.05).is_err());
            assert!(sequence(&DAYS, 1.0, 1.0, bad).is_err());
        }
        assert!(sequence(&DAYS, 1.0, 1.0, 1.0).is_err());
    }
}
