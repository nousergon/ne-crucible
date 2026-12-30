//! What a series of daily closes earned, apart from money paid into it.

use crate::{
    Fault,
    calendar::SESSIONS_PER_YEAR,
    features::{mean, std},
};

pub(crate) struct Day {
    pub worth: f64,
    pub traded: f64,
    pub paid_in: f64,
}

pub(crate) struct Earned {
    pub total: f64,
    pub yearly: f64,
    pub spread_yearly: f64,
    pub sharpe: Option<f64>,
    pub deepest_fall: f64,
    pub turnover_yearly: f64,
}

/// Days are oldest first. The first close sets the base: only after it are daily returns and turnover measured,
/// against the close before. A payment is taken out of the closing worth before measuring what the day made.
/// Spread is the sample standard deviation, and Sharpe uses a risk-free return of zero.
pub(crate) fn of(days: &[Day]) -> Result<Option<Earned>, Fault> {
    if days.len() < 3 {
        return Ok(None);
    }
    let wrong = || Fault::Input("the book's performance can't be measured from its daily figures".into());
    for day in days {
        if !(day.worth.is_finite()
            && day.worth > 0.0
            && day.traded.is_finite()
            && day.traded >= 0.0
            && day.paid_in.is_finite()
            && day.paid_in >= 0.0)
        {
            return Err(wrong());
        }
    }
    let mut daily = Vec::with_capacity(days.len() - 1);
    let (mut worth, mut peak, mut deepest_fall, mut traded) = (1.0_f64, 1.0_f64, 0.0_f64, 0.0);
    for [before, day] in days.array_windows() {
        let grew = (day.worth - day.paid_in) / before.worth;
        worth *= grew;
        if !(worth.is_finite() && worth > 0.0) {
            return Err(wrong());
        }
        daily.push(grew - 1.0);
        peak = peak.max(worth);
        deepest_fall = deepest_fall.min(worth / peak - 1.0);
        traded += day.traded / before.worth;
    }
    let year = SESSIONS_PER_YEAR as f64;
    let periods = year / daily.len() as f64;
    let scale = year.sqrt();
    let spread = std(&daily, 1);
    let yearly = worth.powf(periods) - 1.0;
    let spread_yearly = spread * scale;
    let sharpe = (spread > 0.0).then(|| mean(&daily) / spread * scale);
    let turnover_yearly = traded * periods;
    if ![yearly, spread_yearly, turnover_yearly].into_iter().all(f64::is_finite)
        || sharpe.is_some_and(|sharpe| !sharpe.is_finite())
    {
        return Err(wrong());
    }
    Ok(Some(Earned {
        total: worth - 1.0,
        yearly,
        spread_yearly,
        sharpe,
        deepest_fall,
        turnover_yearly,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_payment_counts_as_profit_or_a_fall_is_measured_from_the_start() -> Result<(), Fault> {
        let days = [(100.0, 0.0, 0.0), (150.0, 10.0, 40.0), (120.0, 30.0, 0.0)].map(|(worth, traded, paid_in)| Day {
            worth,
            traded,
            paid_in,
        });
        let earned = of(&days)?.unwrap();
        let year = SESSIONS_PER_YEAR as f64;
        let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-12, "{a} != {b}");
        near(earned.total, -0.12);
        near(earned.yearly, 0.88_f64.powf(year / 2.0) - 1.0);
        near(earned.spread_yearly, 0.15 * (2.0 * year).sqrt());
        near(earned.sharpe.unwrap(), -(year / 2.0).sqrt() / 3.0);
        near(earned.deepest_fall, -0.2);
        near(earned.turnover_yearly, 0.15 * year);
        Ok(())
    }
}
