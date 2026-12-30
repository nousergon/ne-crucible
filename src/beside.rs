//! What the book earned beside the market.

use crate::{Fault, earned};

#[derive(Debug)]
pub struct Beside {
    pub beta: f64,
    pub alpha: f64,
    pub alpha_error: f64,
    pub alpha_yearly: f64,
    pub correlation: f64,
    pub apart_yearly: f64,
}

/// Each pair is our return and the market's for one day. Fit ours to the market's with a constant.
pub fn market(days: &[(f64, f64)]) -> Result<Option<Beside>, Fault> {
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    let mut ours = 0.0;
    let mut theirs = 0.0;
    for (i, &(book, market)) in days.iter().enumerate() {
        if !book.is_finite() || !market.is_finite() {
            return Err(Fault::Input("daily returns are not finite".into()));
        }
        low = low.min(market);
        high = high.max(market);
        ours += (book - ours) / (i + 1) as f64;
        theirs += (market - theirs) / (i + 1) as f64;
    }
    if days.len() < 3 || high - low <= 1e-12 {
        return Ok(None);
    }

    let mut xx = 0.0;
    let mut xy = 0.0;
    let mut yy = 0.0;
    let mut apart = 0.0;
    for &(book, market) in days {
        let x = market - theirs;
        let y = book - ours;
        xx += x * x;
        xy += x * y;
        yy += y * y;
        apart += (y - x).powi(2);
    }

    let n = days.len() as f64;
    let beta = xy / xx;
    let alpha = ours - beta * theirs;
    let residuals: f64 = days
        .iter()
        .map(|(book, market)| (book - ours - beta * (market - theirs)).powi(2))
        .sum();
    let alpha_error = (residuals / (n - 2.0) * (1.0 / n + theirs * theirs / xx)).sqrt();
    let alpha_yearly = alpha * earned::SESSIONS;
    let correlation = if yy == 0.0 {
        0.0
    } else {
        (xy / xx.sqrt() / yy.sqrt()).clamp(-1.0, 1.0)
    };
    let apart_yearly = earned::yearly_sample_spread(apart, n);
    let values = [
        xx,
        yy,
        beta,
        alpha,
        alpha_error,
        alpha_yearly,
        correlation,
        apart_yearly,
    ];
    if values.iter().any(|x| !x.is_finite()) {
        return Err(Fault::Input("market comparison is out of range".into()));
    }
    Ok(Some(Beside {
        beta,
        alpha,
        alpha_error,
        alpha_yearly,
        correlation,
        apart_yearly,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn misstating_alpha_and_risk_for_a_book_that_partly_tracks_the_market() {
        let days = [(0.02, 0.01), (0.0, -0.01), (0.01, 0.02), (-0.01, -0.02)];
        let fit = market(&days).unwrap().unwrap();
        assert!((fit.beta - 0.6).abs() < 1e-10);
        assert!((fit.alpha - 0.005).abs() < 1e-10);
        assert!((fit.alpha_error - 0.00418330013).abs() < 1e-10);
        assert!((fit.correlation - 0.84852813742).abs() < 1e-10);
        assert!((fit.alpha_yearly - 0.005 * earned::SESSIONS).abs() < 1e-10);
        assert!((fit.apart_yearly - 0.01 * earned::SESSIONS.sqrt()).abs() < 1e-10);
    }

    #[test]
    fn understating_alpha_error_when_the_market_has_a_nonzero_mean() {
        let fit = market(&[(0.01, 0.01), (0.0, 0.02), (0.01, 0.03)]).unwrap().unwrap();
        assert!((fit.alpha_error - 0.01 * 14.0_f64.sqrt() / 3.0).abs() < 1e-12);
    }

    #[test]
    fn finding_skill_in_a_book_that_tracks_the_market() {
        let fit = market(&[(0.01, 0.01), (-0.01, -0.01), (0.02, 0.02)]).unwrap().unwrap();
        assert!((fit.beta - 1.0).abs() < 1e-12);
        assert!(fit.alpha.abs() < 1e-12);
        assert!(fit.apart_yearly.abs() < 1e-12);
    }

    #[test]
    fn correlating_a_book_that_stands_still() {
        let fit = market(&[(0.1, 0.0), (0.1, 0.01), (0.1, 0.02)]).unwrap().unwrap();
        assert_eq!(fit.correlation, 0.0);
    }

    #[test]
    fn fitting_two_days_or_a_market_that_stands_still() {
        assert!(market(&[(0.0, 0.01), (0.01, 0.02)]).unwrap().is_none());
        assert!(market(&[(0.0, 0.01), (0.01, 0.01), (0.02, 0.01)]).unwrap().is_none());
        assert!(market(&[(0.0, 0.0), (0.01, 1e-12), (0.02, 0.0)]).unwrap().is_none());
    }

    #[test]
    fn too_few_days_hiding_invalid_returns() {
        assert!(market(&[(f64::NAN, 0.0)]).is_err());
        assert!(market(&[(0.0, f64::INFINITY)]).is_err());
    }
}
