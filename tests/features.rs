//! The feature windows on invented prices whose answers are worked out by hand. All numbers here are invented.

use std::collections::BTreeMap;

use ne_crucible::features::{Bar, build};

/// The weekdays from 2025-01-01, which is a Wednesday, as dates.
fn sessions(count: usize) -> Vec<String> {
    let (mut year, mut month, mut day) = (2025, 1, 1);
    let mut weekday = 2; // Monday is 0.
    let mut out = Vec::with_capacity(count);
    while out.len() < count {
        if weekday < 5 {
            out.push(format!("{year:04}-{month:02}-{day:02}"));
        }
        weekday = (weekday + 1) % 7;
        let last = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
            2 => 28,
            _ => unreachable!(),
        };
        day += 1;
        if day > last {
            day = 1;
            month += 1;
            if month > 12 {
                month = 1;
                year += 1;
            }
        }
    }
    out
}

#[test]
fn a_return_window_one_day_off() {
    // Log returns of 0.01 a session for AAA, -0.005 for BBB and 0 for CCC make the window answers exact:
    // 20 sessions is 0.2 and -0.1, 60 is 0.6 and -0.3, 120 is 1.2 and -0.6.
    let days = sessions(300);
    let mut bars = Vec::new();
    for (t, day) in days.iter().enumerate() {
        for (ticker, base, rate) in [("AAA", 100.0, 0.01), ("BBB", 50.0, -0.005), ("CCC", 20.0, 0.0)] {
            let close = base * (rate * t as f64).exp();
            bars.push(Bar {
                day: day.clone(),
                ticker: ticker.to_owned(),
                high: close,
                low: close,
                close,
                volume: 1_000_000.0,
            });
        }
    }
    let day = days.last().unwrap();
    let built = build(&bars, day, &BTreeMap::new(), 1_000_000.0).unwrap();
    let value = |ticker: &str, column: &str| {
        let i = built.tickers.iter().position(|t| t == ticker).unwrap();
        built.columns[column][i]
    };
    let near = |got: f64, want: f64| {
        assert!((got - want).abs() < 1e-9, "{got} != {want}");
    };

    near(value("AAA", "momentum_20d_log_return"), 0.2);
    near(value("AAA", "return_60d_log_return"), 0.6);
    near(value("AAA", "return_120d_log_return"), 1.2);
    near(value("AAA", "volatility_20d_ratio"), 0.0);

    near(value("BBB", "momentum_20d_log_return"), -0.1);
    near(value("BBB", "return_60d_log_return"), -0.3);
    near(value("BBB", "return_120d_log_return"), -0.6);

    near(value("CCC", "momentum_20d_log_return"), 0.0);
    near(value("CCC", "return_60d_log_return"), 0.0);
    near(value("CCC", "return_120d_log_return"), 0.0);
}
