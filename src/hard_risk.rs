//! The hard-risk rules: the loss floor, the drawdown ladder and the re-entry lockout. From the broker's facts
//! (each held name's loss from its cost, the account's value) and the state carried from the last session, they
//! decide which names are forced out today and how much of a buy is allowed. Hard risk ranks above eligibility,
//! the optimizer and timing: a forced name is sold whatever the rest says.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Fault;
use crate::calendar::Date;

pub const LOSS_FLOOR: &str = "position_loss_floor";
pub const DRAWDOWN: &str = "drawdown_forced_exit";
pub const LOCKOUT: &str = "hard_risk_lockout";

/// Float slack in "at or below a threshold", so a value landing on one reads as in its tier.
const AT_THRESHOLD: f64 = 1e-12;

/// The hard-risk settings. A rule whose setting is empty is off.
#[derive(Clone, Debug, Deserialize)]
pub struct Limits {
    position_loss_floor_pct: Option<f64>,
    hard_risk_reentry_lockout_sessions: Option<u32>,
    drawdown_circuit_breaker_at: Option<f64>,
    drawdown_half_size_at: Option<f64>,
    drawdown_quarter_size_at: Option<f64>,
    drawdown_forced_exits_at_half: Option<u32>,
    drawdown_forced_exits_at_quarter: Option<u32>,
}

pub fn limits(yaml: &str) -> Result<Limits, Fault> {
    #[derive(Deserialize)]
    struct File {
        portfolio: Limits,
    }
    let limits = serde_yaml_ng::from_str::<File>(yaml)?.portfolio;
    if limits.hard_risk_reentry_lockout_sessions == Some(0) {
        return Err(Fault::Input(
            "a lockout of 0 sessions is not a lockout; leave it empty to turn it off".into(),
        ));
    }
    Ok(limits)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lockout {
    pub exit_day: String,
    pub reason: String,
    pub through: String,
}

/// Where the account's value sits on the ladder this session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rung {
    pub nav_usd: f64,
    pub peak_nav_usd: f64,
    pub drawdown: f64,
    pub multiplier: f64,
    pub circuit_breaker: bool,
    pub forced_exit_count: u32,
}

/// The state carried from the newest session before this one; empty on the first.
#[derive(Clone, Debug, Default)]
pub struct Carried {
    pub peak_nav_usd: Option<f64>,
    pub lockouts: BTreeMap<String, Lockout>,
    pub from: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    /// Every name held at zero today, by reason: today's exits and every lockout still in force.
    pub forced: BTreeMap<String, String>,
    /// The names cut today; each starts a lockout.
    pub new_exits: BTreeMap<String, String>,
    pub lockouts: BTreeMap<String, Lockout>,
    pub peak_nav_usd: f64,
    pub drawdown: Option<Rung>,
    pub buy_multiplier: f64,
    pub circuit_breaker: bool,
}

fn declared(value: Option<f64>, name: &str) -> Result<f64, Fault> {
    value.ok_or_else(|| Fault::Input(format!("{name} is empty while the drawdown ladder is on")))
}

/// The ladder's rung for `nav` against the running peak, or none when the ladder is off. A new high resets it.
fn rung(nav: f64, peak: Option<f64>, limits: &Limits) -> Result<Option<Rung>, Fault> {
    let Some(breaker) = limits.drawdown_circuit_breaker_at else {
        return Ok(None);
    };
    if !(nav.is_finite() && nav > 0.0) {
        return Err(Fault::Input(format!(
            "the account's value {nav} is not a positive number"
        )));
    }
    let peak = peak.map_or(nav, |peak| peak.max(nav));
    let drawdown = nav / peak - 1.0;
    let half = declared(limits.drawdown_half_size_at, "drawdown_half_size_at")?;
    let quarter = declared(limits.drawdown_quarter_size_at, "drawdown_quarter_size_at")?;
    let count = |value: Option<u32>, name: &str| {
        value.ok_or_else(|| Fault::Input(format!("{name} is empty while the drawdown ladder is on")))
    };
    let at_half = count(limits.drawdown_forced_exits_at_half, "drawdown_forced_exits_at_half")?;
    let at_quarter = count(
        limits.drawdown_forced_exits_at_quarter,
        "drawdown_forced_exits_at_quarter",
    )?;
    let (multiplier, forced_exit_count) = if drawdown <= breaker + AT_THRESHOLD {
        (0.0, at_quarter)
    } else if drawdown <= quarter + AT_THRESHOLD {
        (0.25, at_quarter)
    } else if drawdown <= half + AT_THRESHOLD {
        (0.5, at_half)
    } else {
        (1.0, 0)
    };
    Ok(Some(Rung {
        nav_usd: nav,
        peak_nav_usd: peak,
        drawdown,
        multiplier,
        circuit_breaker: multiplier == 0.0,
        forced_exit_count,
    }))
}

/// The last session a name cut on `day` may not be bought: that session and the `sessions` after it.
pub fn lockout_through(day: Date, sessions: u32) -> Result<Date, Fault> {
    let (mut through, mut counted) = (day, 0);
    while counted < sessions {
        through = through.next();
        if through.is_trading_day()? {
            counted += 1;
        }
    }
    Ok(through)
}

/// Today's forced exits, lockouts and rung. `losses` has each held name's loss from its cost (`mark / cost - 1`),
/// none where the broker gave no usable price; `alpha` is the session's.
pub fn decide(
    limits: &Limits,
    losses: &BTreeMap<String, Option<f64>>,
    nav: f64,
    carried: &Carried,
    day: &str,
    alpha: &BTreeMap<String, f64>,
) -> Result<Decision, Fault> {
    let date = Date::parse(day)?;
    let mut new_exits = BTreeMap::new();
    if let Some(floor) = limits.position_loss_floor_pct {
        for (name, loss) in losses {
            // A floor that skips the names it can't price has holes exactly where a broker read went wrong.
            let loss = loss.ok_or_else(|| Fault::Input(format!("{name} has no usable cost or price")))?;
            if loss <= floor {
                new_exits.insert(name.clone(), LOSS_FLOOR.to_string());
            }
        }
    }
    let rung = rung(nav, carried.peak_nav_usd, limits)?;
    if let Some(rung) = &rung {
        // The lowest alphas go first; ties go to the larger loss, then the ticker. Names already cut count.
        let count = rung.forced_exit_count as usize;
        let remaining = count.saturating_sub(new_exits.keys().filter(|name| losses.contains_key(*name)).count());
        let mut candidates: Vec<(f64, f64, &String)> = losses
            .iter()
            .filter(|(name, _)| !new_exits.contains_key(*name))
            .map(|(name, loss)| (alpha.get(name).copied().unwrap_or(0.0), loss.unwrap_or(0.0), name))
            .collect();
        // Equal values tie, as -0.0 and 0.0 do in the engine; total_cmp alone would order them.
        let order = |x: f64, y: f64| {
            if x == y {
                std::cmp::Ordering::Equal
            } else {
                x.total_cmp(&y)
            }
        };
        candidates.sort_by(|a, b| order(a.0, b.0).then(order(a.1, b.1)).then(a.2.cmp(b.2)));
        for (_, _, name) in candidates.into_iter().take(remaining) {
            new_exits.insert(name.clone(), DRAWDOWN.to_string());
        }
    }
    let mut lockouts = BTreeMap::new();
    for (name, lockout) in &carried.lockouts {
        if date <= Date::parse(&lockout.through)? {
            lockouts.insert(name.clone(), lockout.clone());
        }
    }
    if let Some(sessions) = limits.hard_risk_reentry_lockout_sessions {
        let through = lockout_through(date, sessions)?.to_string();
        for (name, reason) in &new_exits {
            let lockout = Lockout {
                exit_day: day.to_string(),
                reason: reason.clone(),
                through: through.clone(),
            };
            lockouts.insert(name.clone(), lockout);
        }
    }
    let mut forced: BTreeMap<String, String> = lockouts
        .keys()
        .map(|name| (name.clone(), LOCKOUT.to_string()))
        .collect();
    forced.extend(new_exits.clone());
    let peak = match &rung {
        Some(rung) => rung.peak_nav_usd,
        None => carried.peak_nav_usd.map_or(nav, |peak| peak.max(nav)),
    };
    let buy_multiplier = rung.as_ref().map_or(1.0, |rung| rung.multiplier);
    let circuit_breaker = rung.as_ref().is_some_and(|rung| rung.circuit_breaker);
    Ok(Decision {
        forced,
        new_exits,
        lockouts,
        peak_nav_usd: peak,
        drawdown: rung,
        buy_multiplier,
        circuit_breaker,
    })
}
