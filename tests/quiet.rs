//! What a fault says goes to the log. It must not hold what an operator has set or what an account is worth.

use std::collections::BTreeMap;

use ne_crucible::{
    Fault,
    hard_risk::{Carried, decide, limits},
    rankings::cut,
    settings::{recipe, settings},
};

/// In place of a value or a name.
const SECRET: &str = "731.5";

const BOOK: &str = "portfolio: {risk_aversion: 1.0, cash_sleeve_pct: 0.1, min_position_pct: 0.1, max_position_pct: 0.5, \
    max_pct_adv: 0.1, max_daily_turnover: 0.1, sigma_horizon_days: 1.0, conviction_budget_gate_enabled: false, \
    conviction_ir_floor: 0.1, conviction_ir_full: 0.2, conviction_budget_min_multiple: 0.5, \
    conviction_gate_min_names: 2, min_hold_days: 1, exit_rank_buffer: 1, rebalance_band_pct: 0.1, \
    aim_adjustment_rate: 1.0, negative_alpha_exit_below: 0.1, covariance_shrinkage: ledoit_wolf, \
    vol_target_annual: null, alpha_uncertainty_penalty: 0.0, ineligible_held_exit: discretionary, \
    position_loss_floor_pct: -0.5, hard_risk_reentry_lockout_sessions: 1, drawdown_circuit_breaker_at: -0.3, \
    drawdown_half_size_at: -0.1, drawdown_quarter_size_at: -0.2, drawdown_forced_exits_at_half: 1, \
    drawdown_forced_exits_at_quarter: 1}";
const RECIPE: &str = "spec: {benchmark: FUND, cost_model: {name: flat_bps_v0, \
    params: {half_spread_bps: 1.0, commission_bps: 1.0, slippage_bps: 1.0}}}";
const DEAR: &str = "spec: {benchmark: FUND, cost_model: {name: sqrt_impact_v1, \
    params: {half_spread_bps: 1.0, commission_bps: 1.0, impact_coef_bps: 1.0}}}";
const CUT: &str = "{ranker: attractiveness_blend, params: {top_n: 2, quality_weight: 1, value_weight: 1, \
    momentum_weight: 1, growth_weight: 1, stewardship_weight: 1, defensiveness_weight: 1}}";

#[test]
fn a_fault_says_what_an_operator_has_set() {
    type Reader = fn(&str) -> Result<(), Fault>;
    let readers: [(&str, Reader); 5] = [
        (BOOK, |text| settings(text).map(drop)),
        (BOOK, |text| limits(text).map(drop)),
        (RECIPE, |text| recipe(text).map(drop)),
        (DEAR, |text| recipe(text).map(drop)),
        (CUT, |text| cut(text).map(drop)),
    ];
    for (good, read) in readers {
        read(good).unwrap();
        let mut faults = 0;
        // Each value in turn is a number that may not fit, one below 0, nothing, a word, or a list, and each key has another name.
        for (at, _) in good.match_indices(": ") {
            let (before, after) = (&good[..at], &good[at + 2..]);
            let name = before.rfind(['{', ' ']).map_or(0, |at| at + 1);
            let end = after.find([',', '}']).unwrap_or(after.len());
            let rest = &after[end..];
            let values = ["731.5", "-731.5", "0", "word731.5", "[731.5]"];
            let values = values.map(|value| (format!("{before}: {value}{rest}"), value));
            let renamed = format!("{}{SECRET}{}", &before[..name], &good[at..]);
            for (bad, value) in values.into_iter().chain([(renamed, SECRET)]) {
                if let Err(fault) = read(&bad) {
                    faults += 1;
                    let fault = fault.to_string();
                    let (says, place) = fault.split_once(" at line ").unwrap_or((&fault, ""));
                    assert!(!says.contains(value.trim_matches(['-', '[', ']'])), "{fault}");
                    // Either it names the setting, or it says where it is.
                    let setting = before[name..].trim_matches('"');
                    assert!(!place.is_empty() || says.contains(setting), "{setting}: {fault}");
                }
            }
        }
        assert!(faults > 0);
    }
}

#[test]
fn a_fault_says_what_an_account_is_worth() {
    let limits = limits(BOOK).unwrap();
    let none = BTreeMap::new();
    let fault = decide(
        &limits,
        &none,
        -731.5,
        &Carried::default(),
        "2026-03-04",
        &BTreeMap::new(),
    );
    assert!(!fault.unwrap_err().to_string().contains(SECRET));
    let fault = Fault::from(serde_json::from_str::<f64>(r#""731.5""#).unwrap_err());
    assert!(!fault.to_string().contains(SECRET));
}
