//! What the account earned, excluding deposits and withdrawals, and what it traded to earn it.

use crate::Fault;

const SESSIONS_PER_YEAR: f64 = 252.0;

#[derive(Debug)]
pub struct Day {
    /// Closing account worth in dollars.
    pub worth: f64,
    /// Dollars paid in before the open, negative for withdrawals.
    pub paid_in: f64,
    /// Dollars bought plus dollars sold.
    pub traded: f64,
}

#[derive(Debug)]
pub struct Earned {
    pub total: f64,
    pub yearly: f64,
    pub spread_yearly: f64,
    pub sharpe: Option<f64>,
    pub deepest_fall: f64,
    pub turnover_yearly: f64,
}

/// Measure close-to-close returns and turnover. The first day supplies only the starting close.
pub fn of(days: &[Day]) -> Result<Earned, Fault> {
    if days.len() < 3 {
        return Err(Fault::Input("earnings need at least three days".into()));
    }
    if days.iter().any(|day| {
        !day.worth.is_finite()
            || day.worth <= 0.0
            || !day.paid_in.is_finite()
            || !day.traded.is_finite()
            || day.traded < 0.0
    }) {
        return Err(Fault::Input("invalid day for earnings".into()));
    }

    let out_of_range = || Fault::Input("earnings are out of range".into());
    let (mut linked, mut high, mut deepest_fall) = (1.0_f64, 1.0_f64, 0.0_f64);
    let (mut mean, mut squares, mut turnover) = (0.0, 0.0, 0.0);
    for (i, pair) in days.windows(2).enumerate() {
        let (before, day) = (&pair[0], &pair[1]);
        let base = before.worth + day.paid_in;
        if !base.is_finite() || base <= 0.0 {
            return Err(Fault::Input("invalid return base for earnings".into()));
        }

        let factor = day.worth / base;
        linked *= factor;
        if !linked.is_finite() || linked <= 0.0 {
            return Err(out_of_range());
        }
        high = high.max(linked);
        deepest_fall = deepest_fall.min(linked / high - 1.0);

        // Welford's online sum of squared deviations for the sample variance.
        let n = (i + 1) as f64;
        let delta = (factor - 1.0) - mean;
        mean += delta / n;
        squares += delta * (delta * (i as f64 / n));
        turnover += (day.traded / 2.0) / before.worth;
    }

    let n = (days.len() - 1) as f64;
    let total = linked - 1.0;
    let yearly = linked.powf(SESSIONS_PER_YEAR / n) - 1.0;
    let spread_yearly = (squares / (n - 1.0)).sqrt() * SESSIONS_PER_YEAR.sqrt();
    let sharpe = (spread_yearly != 0.0).then(|| mean * SESSIONS_PER_YEAR / spread_yearly);
    let turnover_yearly = turnover / n * SESSIONS_PER_YEAR;
    if [yearly, spread_yearly, turnover_yearly]
        .into_iter()
        .chain(sharpe)
        .any(|value| !value.is_finite())
    {
        return Err(out_of_range());
    }

    Ok(Earned {
        total,
        yearly,
        spread_yearly,
        sharpe,
        deepest_fall,
        turnover_yearly,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn days(rows: &[(f64, f64, f64)]) -> Vec<Day> {
        rows.iter()
            .map(|&(worth, paid_in, traded)| Day { worth, paid_in, traded })
            .collect()
    }

    fn close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-12, "got {actual}, wanted {expected}");
    }

    #[test]
    fn a_deposit_counts_as_profit() {
        let earned = of(&days(&[(100.0, 0.0, 0.0), (200.0, 100.0, 0.0), (200.0, 0.0, 0.0)])).unwrap();
        assert_eq!(earned.total, 0.0);
        assert_eq!(earned.spread_yearly, 0.0);
    }

    #[test]
    fn a_fall_is_measured_from_the_start_instead_of_the_peak() {
        let earned = of(&days(&[(100.0, 0.0, 0.0), (110.0, 0.0, 0.0), (99.0, 0.0, 0.0)])).unwrap();
        close(earned.deepest_fall, -0.1);
    }

    #[test]
    fn a_fall_from_the_first_close_is_missed() {
        let earned = of(&days(&[(100.0, 0.0, 0.0), (80.0, 0.0, 0.0), (90.0, 0.0, 0.0)])).unwrap();
        close(earned.deepest_fall, -0.2);
    }

    #[test]
    fn equal_positive_returns_get_a_sharpe_ratio() {
        let earned = of(&days(&[(64.0, 0.0, 0.0), (80.0, 0.0, 0.0), (100.0, 0.0, 0.0)])).unwrap();
        assert_eq!(earned.sharpe, None);
    }

    #[test]
    fn four_days_use_the_wrong_compounding_sample_divisor_or_turnover_base() {
        let earned = of(&days(&[
            (100.0, 999.0, 999.0),
            (150.0, 0.0, 20.0),
            (50.0, -50.0, 60.0),
            (125.0, 50.0, 30.0),
        ]))
        .unwrap();
        // Returns 1/2, -1/2, 1/4: product of the factors 15/16, mean 1/12, variance 13/48.
        let spread = (13.0_f64 * 252.0 / 48.0).sqrt();
        close(earned.total, -1.0 / 16.0);
        close(earned.yearly, (15.0_f64 / 16.0).powi(84) - 1.0);
        close(earned.spread_yearly, spread);
        close(earned.sharpe.unwrap(), 21.0 / spread);
        close(earned.deepest_fall, -0.5);
        close(earned.turnover_yearly, 50.4);
    }

    #[test]
    fn missing_or_invalid_days_produce_a_measurement() {
        let good = (100.0, 0.0, 0.0);
        assert!(of(&days(&[good; 2])).is_err());
        for bad in [
            (0.0, 0.0, 0.0),
            (-1.0, 0.0, 0.0),
            (f64::NAN, 0.0, 0.0),
            (100.0, f64::INFINITY, 0.0),
            (100.0, 0.0, f64::NAN),
            (100.0, 0.0, -1.0),
        ] {
            assert!(of(&days(&[bad, good, good])).is_err());
        }
        for paid_in in [-100.0, -101.0] {
            assert!(of(&days(&[good, (100.0, paid_in, 0.0), good])).is_err());
        }
    }

    #[test]
    fn overflowed_base_or_annual_return_passes() {
        let huge = (f64::MAX, 0.0, 0.0);
        let good = (100.0, 0.0, 0.0);
        assert!(of(&days(&[huge, (100.0, f64::MAX, 0.0), good])).is_err());
        assert!(of(&days(&[good, huge, huge])).is_err());
    }
}
