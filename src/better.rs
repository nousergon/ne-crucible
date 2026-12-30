//! A confidence sequence for the mean of paired daily differences, so a choice may be looked at every week
//! without paying for each look.

use crate::Fault;

/// The interval for the mean at the day it was looked at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bound {
    pub lower: f64,
    pub upper: f64,
}

impl Bound {
    /// The other model is better only when the whole interval is above zero.
    pub fn better(&self) -> bool {
        self.lower > 0.0
    }
}

/// A normal-mixture confidence sequence for the mean of `days` observations with per-day spread `sigma`.
/// `rho` is the mixture parameter; at 60 days 0.3826 makes the interval tightest.
pub fn sequence(days: usize, mean: f64, sigma: f64, rho: f64, alpha: f64) -> Result<Bound, Fault> {
    if days == 0
        || !mean.is_finite()
        || !sigma.is_finite()
        || sigma <= 0.0
        || !rho.is_finite()
        || rho <= 0.0
        || !alpha.is_finite()
        || !(0.0 < alpha && alpha < 1.0)
    {
        return Err(Fault::Input(
            "a confidence sequence needs finite numbers, a positive spread and a probability".into(),
        ));
    }
    let n = days as f64;
    let critical = 2.0 * (1.0 / alpha).ln();
    // The normal-mixture width is least at 60 days when rho is 0.3826.
    let x = rho * rho * n;
    let half = sigma / n.sqrt() * ((1.0 + 1.0 / x) * (critical + (1.0 + x).ln())).sqrt();
    let lower = mean - half;
    let upper = mean + half;
    if !lower.is_finite() || !upper.is_finite() {
        return Err(Fault::Input("the confidence sequence has no finite interval".into()));
    }
    Ok(Bound { lower, upper })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_half_width_at_sixty_days() {
        let bound = sequence(60, 0.0, 1.0, 0.3826, 0.05).unwrap();
        assert!((bound.upper - 0.39187).abs() < 1e-4, "{}", bound.upper);
    }

    #[test]
    fn zero_spread_counting_as_proof_of_improvement() {
        assert!(sequence(2, 0.5, 0.0, 0.3826, 0.05).is_err());
    }
}
