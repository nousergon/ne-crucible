//! What the book earned beside the market.

use crate::{Fault, earned};

/// A number is None only where its formula has no value.
#[derive(Debug, Default)]
pub struct Beside {
    pub beta: Option<f64>,
    pub alpha: Option<f64>,
    pub alpha_error: Option<f64>,
    pub alpha_yearly: Option<f64>,
    pub correlation: Option<f64>,
    pub apart_yearly: Option<f64>,
}

/// Each pair is our return and the market's for one day. Fit ours to the market's with a constant.
pub fn market(days: &[(f64, f64)]) -> Result<Beside, Fault> {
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
    if days.len() < 2 {
        return Ok(Beside::default());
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
    let mut beside = Beside {
        apart_yearly: Some(earned::yearly_sample_spread(apart, n)),
        ..Beside::default()
    };
    // A line needs a market that moves.
    if high - low > 1e-12 {
        let beta = xy / xx;
        let alpha = ours - beta * theirs;
        beside.beta = Some(beta);
        beside.alpha = Some(alpha);
        // Two days lie on the line, so only a third says how far off it may be.
        if days.len() > 2 {
            let residuals: f64 = days
                .iter()
                .map(|(book, market)| (book - ours - beta * (market - theirs)).powi(2))
                .sum();
            beside.alpha_error = Some((residuals / (n - 2.0) * (1.0 / n + theirs * theirs / xx)).sqrt());
        }
        beside.alpha_yearly = Some(alpha * earned::SESSIONS);
        beside.correlation = (yy != 0.0).then(|| (xy / xx.sqrt() / yy.sqrt()).clamp(-1.0, 1.0));
    }
    let values = [
        beside.beta,
        beside.alpha,
        beside.alpha_error,
        beside.alpha_yearly,
        beside.correlation,
        beside.apart_yearly,
    ];
    if values.iter().flatten().any(|x| !x.is_finite()) {
        return Err(Fault::Input("market comparison is out of range".into()));
    }
    Ok(beside)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn misstating_alpha_and_risk_for_a_book_that_partly_tracks_the_market() {
        let days = [(0.02, 0.01), (0.0, -0.01), (0.01, 0.02), (-0.01, -0.02)];
        let fit = market(&days).unwrap();
        assert!((fit.beta.unwrap() - 0.6).abs() < 1e-10);
        assert!((fit.alpha.unwrap() - 0.005).abs() < 1e-10);
        assert!((fit.alpha_error.unwrap() - 0.00418330013).abs() < 1e-10);
        assert!((fit.correlation.unwrap() - 0.84852813742).abs() < 1e-10);
        assert!((fit.alpha_yearly.unwrap() - 0.005 * earned::SESSIONS).abs() < 1e-10);
        assert!((fit.apart_yearly.unwrap() - 0.01 * earned::SESSIONS.sqrt()).abs() < 1e-10);
    }

    #[test]
    fn understating_alpha_error_when_the_market_has_a_nonzero_mean() {
        let fit = market(&[(0.01, 0.01), (0.0, 0.02), (0.01, 0.03)]).unwrap();
        assert!((fit.alpha_error.unwrap() - 0.01 * 14.0_f64.sqrt() / 3.0).abs() < 1e-12);
    }

    #[test]
    fn finding_skill_in_a_book_that_tracks_the_market() {
        let fit = market(&[(0.01, 0.01), (-0.01, -0.01), (0.02, 0.02)]).unwrap();
        assert!((fit.beta.unwrap() - 1.0).abs() < 1e-12);
        assert!(fit.alpha.unwrap().abs() < 1e-12);
        assert!(fit.apart_yearly.unwrap().abs() < 1e-12);
    }

    #[test]
    fn correlating_a_book_that_stands_still() {
        let fit = market(&[(0.1, 0.0), (0.1, 0.01), (0.1, 0.02)]).unwrap();
        assert_eq!((fit.beta, fit.correlation), (Some(0.0), None));
    }

    #[test]
    fn a_number_that_has_no_value_is_shown_or_one_that_has_is_hidden() {
        for days in [
            [(0.0, 0.01), (0.01, 0.01), (0.02, 0.01)],
            [(0.0, 0.0), (0.01, 1e-12), (0.02, 0.0)],
        ] {
            let fit = market(&days).unwrap();
            assert!(fit.beta.is_none() && fit.alpha_error.is_none() && fit.correlation.is_none());
            // How far the two go apart needs no line.
            assert!(fit.apart_yearly.unwrap() > 0.0);
        }
        let two = market(&[(0.0, 0.01), (0.02, 0.02)]).unwrap();
        assert!((two.beta.unwrap() - 2.0).abs() < 1e-12 && (two.alpha.unwrap() + 0.02).abs() < 1e-12);
        assert!(two.alpha_error.is_none() && two.apart_yearly.unwrap() > 0.0);
        assert!(market(&[(0.0, 0.01)]).unwrap().apart_yearly.is_none());
    }

    #[test]
    fn too_few_days_hiding_invalid_returns() {
        assert!(market(&[(f64::NAN, 0.0)]).is_err());
        assert!(market(&[(0.0, f64::INFINITY)]).is_err());
    }
}
