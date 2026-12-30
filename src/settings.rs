//! The settings of the strategy: how the book is built, and what a trade costs.

use serde::{Deserialize, de::IgnoredAny};

use crate::Fault;

/// Only what the construction reads. A setting that this code can't honour is refused, never ignored.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub risk_aversion: f64,
    pub cash_sleeve_pct: f64,
    pub min_position_pct: f64,
    pub max_position_pct: Option<f64>,
    pub max_pct_adv: Option<f64>,
    pub max_daily_turnover: Option<f64>,
    pub sigma_horizon_days: f64,
    pub conviction_budget_gate_enabled: bool,
    pub conviction_ir_floor: f64,
    pub conviction_ir_full: f64,
    pub conviction_budget_min_multiple: f64,
    pub conviction_gate_min_names: usize,
    pub min_hold_days: Option<u32>,
    pub exit_rank_buffer: Option<usize>,
    pub rebalance_band_pct: Option<f64>,
    pub aim_adjustment_rate: f64,
    pub negative_alpha_exit_below: Option<f64>,
    covariance_shrinkage: String,
    vol_target_annual: Option<f64>,
    alpha_uncertainty_penalty: f64,
    ineligible_held_exit: String,
    // Known settings that this step doesn't read, and why that is safe.
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "read only when alpha_uncertainty_penalty is above 0, which is refused"
    )]
    alpha_uncertainty_min_cv: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "the sizing step reads it")]
    book_notional_usd: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "the hard-risk step reads it")]
    drawdown_circuit_breaker_at: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "the hard-risk step reads it")]
    drawdown_forced_exits_at_half: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "the hard-risk step reads it")]
    drawdown_forced_exits_at_quarter: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "the hard-risk step reads it")]
    drawdown_half_size_at: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "the hard-risk step reads it")]
    drawdown_quarter_size_at: IgnoredAny,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "read only by a covariance other than ledoit_wolf, which is refused"
    )]
    ewma_lambda_decay: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "the hard-risk step reads it")]
    hard_risk_reentry_lockout_sessions: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "an alert reads it")]
    large_move_turnover_flag: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "binds on no group while the session carries no sectors, as now")]
    max_sector_pct: IgnoredAny,
    #[serde(default)]
    #[expect(dead_code, reason = "the hard-risk step reads it")]
    position_loss_floor_pct: IgnoredAny,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cost {
    /// Basis points for a round trip.
    Flat(f64),
    /// Basis points for each dollar traded, and more with the square root of its share of the day's volume.
    SquareRoot { linear: f64, impact: f64 },
}

#[derive(Debug)]
pub struct Recipe {
    pub benchmark: String,
    pub cost: Cost,
}

pub fn settings(yaml: &str) -> Result<Settings, Fault> {
    #[derive(Deserialize)]
    struct File {
        portfolio: Settings,
    }
    let settings = serde_yaml_ng::from_str::<File>(yaml)?.portfolio;
    let other = [
        (settings.covariance_shrinkage != "ledoit_wolf", "covariance_shrinkage"),
        (settings.vol_target_annual.is_some(), "vol_target_annual"),
        (settings.alpha_uncertainty_penalty != 0.0, "alpha_uncertainty_penalty"),
        (settings.ineligible_held_exit != "discretionary", "ineligible_held_exit"),
    ];
    if let Some((_, name)) = other.iter().find(|(other, _)| *other) {
        return Err(Fault::Input(format!("{name} has a value that isn't built")));
    }
    let share = |value: f64| (0.0..1.0).contains(&value);
    let ranges = [
        (share(settings.cash_sleeve_pct), "cash_sleeve_pct"),
        (share(settings.min_position_pct), "min_position_pct"),
        (
            settings.max_position_pct.is_none_or(|most| most > 0.0 && most <= 1.0),
            "max_position_pct",
        ),
        (
            settings.max_daily_turnover.is_none_or(|most| most > 0.0 && most <= 1.0),
            "max_daily_turnover",
        ),
        (settings.max_pct_adv.is_none_or(|most| most > 0.0), "max_pct_adv"),
        (settings.rebalance_band_pct.is_none_or(share), "rebalance_band_pct"),
        (
            settings.aim_adjustment_rate > 0.0 && settings.aim_adjustment_rate <= 1.0,
            "aim_adjustment_rate",
        ),
        (settings.risk_aversion > 0.0, "risk_aversion"),
        (settings.sigma_horizon_days > 0.0, "sigma_horizon_days"),
    ];
    match ranges.iter().find(|(inside, _)| !*inside) {
        Some((_, name)) => Err(Fault::Input(format!("{name} is outside the values it can take"))),
        None => Ok(settings),
    }
}

pub fn recipe(yaml: &str) -> Result<Recipe, Fault> {
    #[derive(Deserialize)]
    struct File {
        spec: Spec,
    }
    #[derive(Deserialize)]
    struct Spec {
        benchmark: String,
        cost_model: Model,
    }
    #[derive(Deserialize)]
    #[serde(tag = "name", content = "params")]
    enum Model {
        #[serde(rename = "flat_bps_v0")]
        Flat {
            half_spread_bps: f64,
            commission_bps: f64,
            slippage_bps: f64,
        },
        #[serde(rename = "sqrt_impact_v1")]
        SquareRoot {
            half_spread_bps: f64,
            commission_bps: f64,
            impact_coef_bps: f64,
        },
    }
    let spec = serde_yaml_ng::from_str::<File>(yaml)?.spec;
    let cost = match spec.cost_model {
        Model::Flat {
            half_spread_bps,
            commission_bps,
            slippage_bps,
        } => Cost::Flat(2.0 * half_spread_bps + commission_bps + slippage_bps),
        Model::SquareRoot {
            half_spread_bps,
            commission_bps,
            impact_coef_bps,
        } => Cost::SquareRoot {
            linear: half_spread_bps + commission_bps,
            impact: impact_coef_bps,
        },
    };
    Ok(Recipe {
        benchmark: spec.benchmark,
        cost,
    })
}
