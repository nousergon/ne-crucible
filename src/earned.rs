//! What the account earned apart from what was paid in, and how much it traded.

use crate::Fault;

const SESSIONS_PER_YEAR: f64 = 252.0;

#[derive(Clone, Copy, Debug)]
pub struct Day {
    /// The close's account worth, in dollars.
    pub worth: f64,
    /// Dollars put in before the open, negative when taken out.
    pub paid_in: f64,
    /// The sum of dollars bought and sold.
    pub traded: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Earned {
    pub total: f64,
    pub yearly: f64,
    pub spread_yearly: f64,
    pub sharpe: Option<f64>,
    pub deepest_fall: f64,
    pub turnover_yearly: f64,
}

/// Days in order, oldest first. The first close is only a starting point.
pub fn of(days: &[Day]) -> Result<Earned, Fault> {
    if days.len() < 3 {
        return Err(Fault::Input(
            "fewer than three closes can't give a sample spread".into(),
        ));
    }
    for day in days {
        if ![day.worth, day.paid_in, day.traded]
            .iter()
            .all(|value| value.is_finite())
            || day.worth <= 0.0
            || day.traded < 0.0
        {
            return Err(Fault::Input("a day's account figures aren't usable".into()));
        }
    }

    let (mut linked, mut high, mut deepest_fall) = (1.0_f64, 1.0_f64, 0.0_f64);
    let (mut mean, mut squares, mut turnover) = (0.0, 0.0, 0.0);
    for (i, pair) in days.windows(2).enumerate() {
        let (before, day) = (pair[0], pair[1]);
        let base = before.worth + day.paid_in;
        if !base.is_finite() || base <= 0.0 {
            return Err(Fault::Input("a day's starting worth isn't usable".into()));
        }
        let factor = day.worth / base;
        linked *= factor;
        if !linked.is_finite() || linked <= 0.0 {
            return Err(Fault::Input("the linked account return isn't usable".into()));
        }
        high = high.max(linked);
        deepest_fall = deepest_fall.min(linked / high - 1.0);

        // Welford's running sample variance keeps a constant return's spread at zero.
        let n = (i + 1) as f64;
        let change = factor - 1.0;
        let delta = change - mean;
        mean += delta / n;
        squares += delta * (change - mean);
        turnover += (day.traded / 2.0 / before.worth - turnover) / n;
    }

    let n = (days.len() - 1) as f64;
    let yearly = linked.powf(SESSIONS_PER_YEAR / n) - 1.0;
    let spread_yearly = (squares / (n - 1.0)).sqrt() * SESSIONS_PER_YEAR.sqrt();
    let sharpe = (spread_yearly != 0.0).then(|| mean * SESSIONS_PER_YEAR / spread_yearly);
    let turnover_yearly = turnover * SESSIONS_PER_YEAR;
    if ![yearly, spread_yearly, turnover_yearly]
        .iter()
        .all(|value| value.is_finite())
        || sharpe.is_some_and(|value| !value.is_finite())
    {
        return Err(Fault::Input("the yearly account measures aren't usable".into()));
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
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn day(worth: f64) -> Day {
        Day {
            worth,
            paid_in: 0.0,
            traded: 0.0,
        }
    }

    fn near(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() <= 1e-12 * expected.abs().max(1.0),
            "{actual} != {expected}"
        );
    }

    #[test]
    fn a_deposit_is_not_a_profit() {
        let deposit = Day {
            paid_in: 100.0,
            ..day(200.0)
        };
        let earned = of(&[day(100.0), deposit, day(200.0)]).unwrap();
        assert_eq!(earned.total, 0.0);
        assert_eq!(earned.spread_yearly, 0.0);
    }

    #[test]
    fn a_fall_is_measured_from_the_high_not_the_start() {
        let earned = of(&[day(100.0), day(110.0), day(99.0)]).unwrap();
        near(earned.deepest_fall, -0.10);
    }

    #[test]
    fn the_first_close_counts_as_a_high() {
        let earned = of(&[day(100.0), day(80.0), day(90.0)]).unwrap();
        near(earned.deepest_fall, -0.20);
    }

    #[test]
    fn constant_returns_have_no_sharpe_ratio() {
        let earned = of(&[day(1_000.0), day(1_100.0), day(1_210.0), day(1_331.0)]).unwrap();
        assert_eq!(earned.sharpe, None);
    }

    #[test]
    fn yearly_measures_use_the_three_returns_and_prior_closes() {
        let earned = of(&[
            Day {
                traded: 999.0,
                ..day(100.0)
            },
            Day {
                paid_in: 100.0,
                traded: 20.0,
                ..day(220.0)
            },
            Day {
                paid_in: -120.0,
                traded: 88.0,
                ..day(90.0)
            },
            Day {
                traded: 54.0,
                ..day(108.0)
            },
        ])
        .unwrap();
        // Returns of 10%, -10% and 20% give a mean of 1/15 and a sample variance of 7/300.
        let spread = (252.0_f64 * 7.0 / 300.0).sqrt();
        near(earned.total, 0.188);
        near(earned.yearly, 1.188_f64.powi(84) - 1.0);
        near(earned.spread_yearly, spread);
        near(earned.sharpe.unwrap(), 252.0 / 15.0 / spread);
        near(earned.deepest_fall, -0.10);
        // Half the traded dollars over the prior close gives 10%, 20% and 30%.
        near(earned.turnover_yearly, 50.4);
    }

    #[test]
    fn one_return_is_not_enough_for_a_sample_spread() {
        assert!(of(&[day(100.0), day(110.0)]).is_err());
    }

    #[test]
    fn unusable_figures_are_refused_even_on_the_first_day() {
        for invalid in [
            day(f64::NAN),
            day(0.0),
            day(-1.0),
            Day {
                paid_in: f64::INFINITY,
                ..day(100.0)
            },
            Day {
                traded: f64::INFINITY,
                ..day(100.0)
            },
            Day {
                traded: -1.0,
                ..day(100.0)
            },
        ] {
            assert!(of(&[invalid, day(100.0), day(100.0)]).is_err());
        }
    }

    #[test]
    fn a_withdrawal_cannot_leave_a_nonpositive_return_base() {
        for paid_in in [-100.0, -101.0] {
            assert!(of(&[day(100.0), Day { paid_in, ..day(100.0) }, day(100.0)]).is_err());
        }
    }

    #[test]
    fn an_overflow_does_not_produce_an_earned_measure() {
        let large = day(f64::MAX);
        let deposit = Day {
            paid_in: f64::MAX,
            ..large
        };
        assert!(of(&[large, deposit, large]).is_err());
        assert!(of(&[day(1.0), day(1.0), day(1_000.0)]).is_err());
    }
}
