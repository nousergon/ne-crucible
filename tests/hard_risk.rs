//! The hard-risk rules on small invented days. All numbers are invented; none is a setting or a position in use.

use std::collections::BTreeMap;

use ne_crucible::hard_risk::{Carried, DRAWDOWN, LOCKOUT, LOSS_FLOOR, Lockout, decide, limits};

fn rules(floor: &str, exits_at_half: u32) -> ne_crucible::hard_risk::Limits {
    limits(&format!(
        "portfolio:
  position_loss_floor_pct: {floor}
  hard_risk_reentry_lockout_sessions: 3
  drawdown_half_size_at: -0.04
  drawdown_quarter_size_at: -0.08
  drawdown_circuit_breaker_at: -0.5
  drawdown_forced_exits_at_half: {exits_at_half}
  drawdown_forced_exits_at_quarter: 0
"
    ))
    .unwrap()
}

fn names(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
    pairs.iter().map(|(name, value)| (name.to_string(), *value)).collect()
}

fn losses(pairs: &[(&str, f64)]) -> BTreeMap<String, Option<f64>> {
    pairs
        .iter()
        .map(|(name, loss)| (name.to_string(), Some(*loss)))
        .collect()
}

#[test]
fn a_name_at_the_floor_kept_and_bought_back_over_a_holiday() {
    let held = losses(&[("AAA", -0.10), ("BBB", -0.0999)]);
    // Thursday 2026-12-24 is a session and 12-25 a holiday, so the three sessions after it end on Wednesday 12-30.
    let decision = decide(
        &rules("-0.10", 0),
        &held,
        100.0,
        &Carried::default(),
        "2026-12-24",
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(
        decision.new_exits,
        BTreeMap::from([("AAA".to_string(), LOSS_FLOOR.to_string())])
    );
    assert_eq!(decision.lockouts["AAA"].through, "2026-12-30");

    let carried = Carried {
        peak_nav_usd: Some(100.0),
        lockouts: decision.lockouts,
        from: Some("2026-12-24".into()),
    };
    let none = losses(&[]);
    let still = decide(
        &rules("-0.10", 0),
        &none,
        100.0,
        &carried,
        "2026-12-29",
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(still.forced, BTreeMap::from([("AAA".to_string(), LOCKOUT.to_string())]));
    let over = decide(
        &rules("-0.10", 0),
        &none,
        100.0,
        &carried,
        "2026-12-31",
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(over.forced.is_empty() && over.lockouts.is_empty());
}

#[test]
fn a_ladder_that_keeps_an_old_peak_or_cuts_the_best_forecast() {
    let held = losses(&[("AAA", 0.02), ("BBB", -0.01), ("CCC", -0.03)]);
    let alpha = names(&[("AAA", 0.01), ("BBB", -0.02), ("CCC", -0.02)]);
    let carried = Carried {
        peak_nav_usd: Some(100.0),
        lockouts: BTreeMap::new(),
        from: Some("2026-12-23".into()),
    };
    // Exactly at the half-size threshold: half size, and the one lowest forecast out, the worse loss on a tie.
    let half = decide(&rules("null", 1), &held, 96.0, &carried, "2026-12-24", &alpha).unwrap();
    assert_eq!(half.buy_multiplier, 0.5);
    assert_eq!(
        half.new_exits,
        BTreeMap::from([("CCC".to_string(), DRAWDOWN.to_string())])
    );
    // A new high resets the ladder and the peak.
    let high = decide(&rules("null", 1), &held, 101.0, &carried, "2026-12-24", &alpha).unwrap();
    assert_eq!((high.buy_multiplier, high.peak_nav_usd), (1.0, 101.0));
    assert!(high.new_exits.is_empty());
}

#[test]
fn a_held_name_without_a_price_passed_by_the_floor() {
    let held = BTreeMap::from([("AAA".to_string(), None)]);
    let carried = Carried {
        peak_nav_usd: None,
        lockouts: BTreeMap::<String, Lockout>::new(),
        from: None,
    };
    assert!(
        decide(
            &rules("-0.10", 0),
            &held,
            100.0,
            &carried,
            "2026-12-24",
            &BTreeMap::new()
        )
        .is_err()
    );
}
