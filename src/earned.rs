//! What the strategy earned between closes, apart from money paid in or taken out.

use crate::Fault;

pub(crate) const SESSIONS: f64 = 252.0;
pub(crate) const MIN_DAYS: usize = 3;

pub(crate) fn yearly_spread(daily_variance: f64) -> f64 {
    daily_variance.sqrt() * SESSIONS.sqrt()
}

pub(crate) fn yearly_sample_spread(squares: f64, n: f64) -> f64 {
    yearly_spread(squares / (n - 1.0))
}

/// All amounts in dollars.
#[derive(Clone, Copy, Debug)]
pub struct Day {
    /// At the close.
    pub worth: f64,
    /// Before the open, negative for a withdrawal.
    pub paid_in: f64,
    /// Purchases plus sales.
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
    /// Of each day but the first.
    pub returns: Vec<f64>,
}

/// The first close sets the starting high and has no return or turnover.
pub fn of(days: &[Day]) -> Result<Earned, Fault> {
    if days.len() < MIN_DAYS {
        return Err(Fault::Input("earnings need at least three closes".into()));
    }
    for day in days {
        if !day.worth.is_finite()
            || day.worth <= 0.0
            || !day.paid_in.is_finite()
            || !day.traded.is_finite()
            || day.traded < 0.0
        {
            return Err(Fault::Input("invalid daily account amounts".into()));
        }
    }

    let mut linked = 1.0;
    let mut high = 1.0_f64;
    let mut deepest_fall = 0.0_f64;
    let mut turnover = 0.0;
    let mut mean = 0.0;
    let mut squares = 0.0;
    let mut returns = Vec::new();
    for (i, [before, day]) in days.array_windows().enumerate() {
        let base = before.worth + day.paid_in;
        if !base.is_finite() || base <= 0.0 {
            return Err(Fault::Input("invalid opening worth".into()));
        }
        let factor = day.worth / base;
        linked *= factor;
        high = high.max(linked);
        deepest_fall = deepest_fall.min(linked / high - 1.0);
        turnover += day.traded / 2.0 / before.worth;

        // Welford's running sum of squared deviations.
        let gain = factor - 1.0;
        returns.push(gain);
        let difference = gain - mean;
        mean += difference / (i + 1) as f64;
        squares += difference * (gain - mean);
    }

    let n = (days.len() - 1) as f64;
    let yearly = linked.powf(SESSIONS / n) - 1.0;
    let spread_yearly = yearly_sample_spread(squares, n);
    let sharpe = (spread_yearly != 0.0).then(|| mean * SESSIONS / spread_yearly);
    let turnover_yearly = turnover / n * SESSIONS;
    if linked <= 0.0
        || !linked.is_finite()
        || !yearly.is_finite()
        || !spread_yearly.is_finite()
        || sharpe.is_some_and(|ratio| !ratio.is_finite())
        || !turnover_yearly.is_finite()
    {
        return Err(Fault::Input("earnings are out of range".into()));
    }
    Ok(Earned {
        total: linked - 1.0,
        yearly,
        spread_yearly,
        sharpe,
        deepest_fall,
        turnover_yearly,
        returns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(worth: f64, paid_in: f64, traded: f64) -> Day {
        Day { worth, paid_in, traded }
    }

    fn closes(worth: [f64; 3]) -> Earned {
        of(&worth.map(|x| day(x, 0.0, 0.0))).unwrap()
    }

    #[test]
    fn counting_a_deposit_as_profit() {
        let earned = of(&[day(100.0, 0.0, 0.0), day(200.0, 100.0, 0.0), day(200.0, 0.0, 0.0)]).unwrap();
        assert_eq!(earned.total, 0.0);
        assert_eq!(earned.spread_yearly, 0.0);
    }

    #[test]
    fn measuring_the_fall_from_the_start_instead_of_the_peak() {
        assert!((closes([100.0, 110.0, 99.0]).deepest_fall + 0.1).abs() < 1e-15);
    }

    #[test]
    fn missing_a_fall_from_the_first_close() {
        assert_eq!(closes([100.0, 75.0, 100.0]).deepest_fall, -0.25);
    }

    #[test]
    fn giving_equal_returns_a_sharpe_ratio() {
        let earned = closes([100.0, 110.0, 121.0]);
        assert_eq!(earned.sharpe, None);
        assert_eq!(earned.deepest_fall, 0.0);
    }

    #[test]
    fn annualising_over_four_closes_instead_of_three_returns() {
        // Returns of 2%, -1%, 0.5% have mean 0.5% and sample spread 1.5%.
        // Turnover is 10%, 20%, 30% of the previous close.
        let earned = of(&[
            day(100.0, 100.0, 50.0),
            day(102.0, 0.0, 20.0),
            day(99.0, -2.0, 40.8),
            day(100.5, 1.0, 59.4),
        ])
        .unwrap();
        assert!((earned.total - 0.014849).abs() < 1e-12);
        assert!((earned.yearly - 2.449212582760482).abs() < 1e-12);
        assert!((earned.spread_yearly - 0.238117617995813).abs() < 1e-12);
        assert!((earned.sharpe.unwrap() - 5.291502622129181).abs() < 1e-12);
        assert!((earned.deepest_fall + 0.01).abs() < 1e-12);
        assert!((earned.turnover_yearly - 50.4).abs() < 1e-12);
    }

    #[test]
    fn reporting_earnings_from_missing_or_invalid_days() {
        let good = day(100.0, 0.0, 0.0);
        assert!(of(&[good; 2]).is_err());
        for bad in [
            day(0.0, 0.0, 0.0),
            day(f64::INFINITY, 0.0, 0.0),
            day(100.0, f64::NAN, 0.0),
            day(100.0, 0.0, f64::INFINITY),
            day(100.0, 0.0, -1.0),
        ] {
            assert!(of(&[bad, good, good]).is_err());
        }
        assert!(of(&[good, day(100.0, -100.0, 0.0), good]).is_err());
        assert!(of(&[good, good, day(1e10, 0.0, 0.0)]).is_err());
    }
}
