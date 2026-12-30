//! What the strategy earned, apart from money paid in or taken out.

use crate::Fault;

const YEAR: f64 = 252.0;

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
}

/// The first close sets the starting worth. Only later days have a return and turnover.
pub fn of(days: &[Day]) -> Result<Earned, Fault> {
    if days.len() < 3 {
        return Err(Fault::Input("sample spread needs at least three closes".into()));
    }
    for day in days {
        if !day.worth.is_finite()
            || day.worth <= 0.0
            || !day.paid_in.is_finite()
            || !day.traded.is_finite()
            || day.traded < 0.0
        {
            return Err(Fault::Input("invalid worth, payment or trading amount".into()));
        }
    }

    let mut linked = 1.0;
    let mut high = 1.0_f64;
    let mut deepest_fall = 0.0_f64;
    let mut turnover = 0.0;
    let mut mean = 0.0;
    let mut squares = 0.0;
    for (i, pair) in days.windows(2).enumerate() {
        let previous = pair[0].worth;
        let day = pair[1];
        let base = previous + day.paid_in;
        if !base.is_finite() || base <= 0.0 {
            return Err(Fault::Input("invalid opening worth".into()));
        }
        let factor = day.worth / base;
        linked *= factor;
        if !linked.is_finite() || linked <= 0.0 {
            return Err(Fault::Input("linked worth out of range".into()));
        }
        high = high.max(linked);
        deepest_fall = deepest_fall.min(linked / high - 1.0);
        turnover += day.traded / 2.0 / previous;

        // Welford's running sum of squared deviations.
        let change = factor - 1.0;
        let delta = change - mean;
        mean += delta / (i + 1) as f64;
        squares += delta * (change - mean);
    }

    let n = (days.len() - 1) as f64;
    let yearly = linked.powf(YEAR / n) - 1.0;
    let spread_yearly = (squares / (n - 1.0)).sqrt() * YEAR.sqrt();
    let sharpe = (spread_yearly != 0.0).then(|| mean * YEAR / spread_yearly);
    let turnover_yearly = turnover / n * YEAR;
    if !yearly.is_finite()
        || !spread_yearly.is_finite()
        || sharpe.is_some_and(|s| !s.is_finite())
        || !turnover_yearly.is_finite()
    {
        return Err(Fault::Input("annual measure out of range".into()));
    }
    Ok(Earned {
        total: linked - 1.0,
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

    fn close(worth: f64) -> Day {
        Day {
            worth,
            paid_in: 0.0,
            traded: 0.0,
        }
    }

    #[test]
    fn a_deposit_counted_as_profit() {
        let deposit = Day {
            paid_in: 100.0,
            ..close(200.0)
        };
        let earned = of(&[close(100.0), deposit, close(200.0)]).unwrap();
        assert_eq!(earned.total, 0.0);
        assert_eq!(earned.spread_yearly, 0.0);
    }

    #[test]
    fn a_fall_measured_from_the_start_instead_of_the_high() {
        let earned = of(&[close(100.0), close(110.0), close(99.0)]).unwrap();
        assert!((earned.deepest_fall + 0.1).abs() < 1e-12);
    }

    #[test]
    fn a_fall_from_the_first_close_missed() {
        let earned = of(&[close(100.0), close(75.0), close(90.0)]).unwrap();
        assert_eq!(earned.deepest_fall, -0.25);
    }

    #[test]
    fn equal_returns_given_a_sharpe_ratio() {
        let earned = of(&[close(100.0), close(110.0), close(121.0)]).unwrap();
        assert_eq!(earned.sharpe, None);
    }

    #[test]
    fn four_closes_counted_as_four_returns_or_turnovers() {
        // Returns of 10%, -10%, 10% and turnovers of 10%, 20%, 30%.
        let earned = of(&[
            close(100.0),
            Day {
                traded: 20.0,
                ..close(110.0)
            },
            Day {
                worth: 90.0,
                paid_in: -10.0,
                traded: 44.0,
            },
            Day {
                traded: 54.0,
                ..close(99.0)
            },
        ])
        .unwrap();
        assert!((earned.total - 0.089).abs() < 1e-12);
        assert!((earned.yearly - 1288.26412888836).abs() < 1e-9);
        assert!((earned.spread_yearly - 1.83303027798234).abs() < 1e-12);
        assert!((earned.sharpe.unwrap() - 4.58257569495584).abs() < 1e-12);
        assert!((earned.deepest_fall + 0.1).abs() < 1e-12);
        assert!((earned.turnover_yearly - 50.4).abs() < 1e-12);
    }

    #[test]
    fn invalid_days_accepted_as_a_measurable_series() {
        let day = close(1.0);
        assert!(of(&[day; 2]).is_err());
        for invalid in [
            close(0.0),
            close(f64::NAN),
            Day {
                paid_in: f64::INFINITY,
                ..day
            },
            Day { traded: -1.0, ..day },
            Day {
                traded: f64::NAN,
                ..day
            },
        ] {
            assert!(of(&[invalid, day, day]).is_err());
        }
        assert!(of(&[day, Day { paid_in: -1.0, ..day }, day]).is_err());
        assert!(of(&[day, close(f64::MAX), close(f64::MAX)]).is_err());
    }
}
