//! Each test is a small invented day that breaks one rule if the rule is lost. Rule numbers are those of the rules
//! list. All numbers here are invented; none is a setting or a position in use.

use ne_crucible::{
    portfolio::{Day, Stock},
    risk::Risk,
    settings::{Cost, Settings, settings},
};

/// Six stocks, then the benchmark and cash.
const STOCKS: usize = 6;
const BENCHMARK: usize = STOCKS;
const CASH: usize = STOCKS + 1;
const SLEEVE: f64 = 0.04;

fn base_settings(more: &str) -> Settings {
    let yaml = format!(
        "portfolio:
  risk_aversion: 2.0
  cash_sleeve_pct: {SLEEVE}
  min_position_pct: 0.012
  max_position_pct: 0.30
  max_pct_adv: null
  max_daily_turnover: null
  sigma_horizon_days: 1
  conviction_budget_gate_enabled: false
  conviction_ir_floor: 0.3
  conviction_ir_full: 0.8
  conviction_budget_min_multiple: 0.5
  conviction_gate_min_names: 3
  min_hold_days: null
  exit_rank_buffer: null
  rebalance_band_pct: null
  aim_adjustment_rate: 1.0
  negative_alpha_exit_below: null
  covariance_shrinkage: ledoit_wolf
  vol_target_annual: null
  alpha_uncertainty_penalty: 0.0
  ineligible_held_exit: discretionary
{more}"
    );
    // A later key replaces an earlier one, so `more` overrides the base.
    let mut lines: Vec<&str> = Vec::new();
    for line in yaml.lines() {
        let key = line.split(':').next().unwrap_or_default();
        lines.retain(|kept| kept.split(':').next() != Some(key) || key.trim().is_empty());
        lines.push(line);
    }
    settings(&lines.join("\n")).unwrap()
}

/// Forty days of small, different, repeatable returns for each name; cash has none.
fn risk() -> Risk {
    let noise = |i: usize, t: usize| (((i * 37 + t * 101 + i * t * 13) % 97) as f64 / 97.0 - 0.5) * 0.04;
    let returns: Vec<Vec<f64>> = (0..=CASH)
        .map(|i| (0..40).map(|t| if i == CASH { 0.0 } else { noise(i, t) }).collect())
        .collect();
    Risk::new(&returns).unwrap()
}

/// Alphas from the best to the worst, all eligible, nothing held.
fn stocks() -> Vec<Stock> {
    let alphas = [0.004, 0.003, 0.002, 0.001, 0.0, -0.001];
    let mut stocks: Vec<Stock> = alphas
        .iter()
        .map(|&alpha| Stock {
            alpha,
            doubt: Some(0.002),
            eligible: true,
            most: 1.0,
            age: 1,
            ..Stock::default()
        })
        .collect();
    stocks.push(Stock {
        eligible: true,
        most: 1.0,
        ..Stock::default()
    });
    stocks.push(Stock {
        eligible: true,
        most: 1.0,
        held: 1.0,
        ..Stock::default()
    });
    stocks
}

/// A book held: 20% in each of stocks 0 to 3, the rest in the benchmark and the sleeve.
fn holding(mut stocks: Vec<Stock>) -> Vec<Stock> {
    for stock in &mut stocks[..4] {
        stock.held = 0.20;
        stock.age = 30;
    }
    stocks[BENCHMARK].held = 1.0 - 0.80 - SLEEVE;
    stocks[CASH].held = SLEEVE;
    stocks
}

fn build(stocks: &[Stock], settings: &Settings, buying: f64) -> Vec<f64> {
    let day = Day {
        stocks,
        settings,
        cost: Cost::Flat(10.0),
        notional: 1_000_000.0,
        buying,
    };
    let book = day.build(&risk()).unwrap();
    // A day that only keeps its book because nothing fitted can't prove a rule.
    assert!(!book.fallback, "no book fitted: {:?}", book.weights);
    let weights = book.weights;
    // E11 and the budget of E10, on every day.
    assert!((weights.iter().sum::<f64>() - 1.0).abs() < 1e-9, "{weights:?}");
    assert!(weights.iter().all(|w| *w >= -1e-9), "{weights:?}");
    weights
}

fn turnover(stocks: &[Stock], weights: &[f64]) -> f64 {
    stocks.iter().zip(weights).map(|(s, w)| (s.held - w).abs()).sum::<f64>() / 2.0
}

#[test]
fn a_first_book_from_cash_that_stays_in_cash() {
    // E26: at inception the whole way to the aim is taken, cash included.
    let weights = build(&stocks(), &base_settings("  aim_adjustment_rate: 0.5"), 1.0);
    assert!((weights[CASH] - SLEEVE).abs() < 1e-6, "{weights:?}");
    assert!(weights[0] > 0.05, "{weights:?}");
}

#[test]
fn a_name_far_above_the_cap() {
    // E12 and E13: no stock above its cap by more than the dust step allows. The engine this replaces drops
    // positions under the minimum and then scales the rest up by 1/(1 - dropped), which can lift a capped name
    // past its cap by that factor (here 1.2%). Kept for parity until the owner rules on it.
    let mut stocks = stocks();
    stocks[0].alpha = 0.05;
    stocks[1].most = 0.05;
    let weights = build(&stocks, &base_settings(""), 1.0);
    let lift = 1.0 / (1.0 - 0.012);
    assert!(
        weights[..STOCKS].iter().all(|w| *w <= 0.30 * lift + 1e-6),
        "{weights:?}"
    );
    assert!(weights[1] <= 0.05 * lift + 1e-6, "{weights:?}");
}

#[test]
fn a_cash_sleeve_that_drifts_on_a_normal_day() {
    // E10: the sleeve is pinned when buying is not cut.
    let weights = build(&holding(stocks()), &base_settings(""), 1.0);
    assert!((weights[CASH] - SLEEVE).abs() < 1e-6, "{weights:?}");
}

#[test]
fn a_forced_sale_that_has_nowhere_to_go_on_a_drawdown_day() {
    // E10 and E29: with buying cut, the sleeve is a floor, so a forced sale can sit in cash.
    let mut stocks = holding(stocks());
    stocks[0].exit = true;
    let weights = build(&stocks, &base_settings(""), 0.0);
    assert!(weights[0] < 1e-9, "the forced name is sold whole: {weights:?}");
    assert!(weights[CASH] >= SLEEVE - 1e-9, "{weights:?}");
    for i in 1..STOCKS {
        assert!(
            weights[i] <= stocks[i].held + 1e-6,
            "no buying at a multiplier of 0: {weights:?}"
        );
    }
}

#[test]
fn a_held_name_with_a_very_negative_alpha_that_stays() {
    // E22: below the threshold a held name is sold whole, even beyond the turnover budget.
    let mut stocks = holding(stocks());
    stocks[1].alpha = -0.05;
    let weights = build(
        &stocks,
        &base_settings("  negative_alpha_exit_below: -0.03\n  max_daily_turnover: 0.012"),
        1.0,
    );
    assert!(weights[1] < 1e-9, "{weights:?}");
}

#[test]
fn an_ineligible_name_that_is_bought() {
    // E16 and E21: an ineligible name is never bought or added to, and a held one is not forced to zero.
    let mut stocks = holding(stocks());
    stocks[0].eligible = false;
    stocks[4].eligible = false;
    stocks[4].alpha = 0.05;
    let weights = build(&stocks, &base_settings("  max_daily_turnover: 0.05"), 1.0);
    assert!(weights[4] < 1e-9, "never bought: {weights:?}");
    assert!(weights[0] <= 0.20 + 1e-9, "never added to: {weights:?}");
    assert!(
        weights[0] > 0.0,
        "sold down inside the budget, not forced out: {weights:?}"
    );
}

#[test]
fn a_young_name_sold_on_a_small_slip() {
    // E23: a name held fewer sessions than the minimum keeps its weight while its alpha is not negative.
    let mut stocks = holding(stocks());
    stocks[3].age = 2;
    stocks[3].alpha = 0.0;
    stocks[5].alpha = 0.01;
    let weights = build(&stocks, &base_settings("  min_hold_days: 5"), 1.0);
    assert!(weights[3] >= 0.20 - 1e-6, "{weights:?}");
}

#[test]
fn a_name_inside_the_rank_buffer_that_is_sold() {
    // E24: a held name ranked within the buffer keeps its position.
    let mut stocks = holding(stocks());
    stocks[3].alpha = 0.0005;
    stocks[5].alpha = 0.02;
    let weights = build(&stocks, &base_settings("  exit_rank_buffer: 5"), 1.0);
    assert!(weights[3] >= 0.20 - 1e-6, "{weights:?}");
}

#[test]
fn a_day_that_trades_over_its_budget() {
    // E17: discretionary turnover stays inside the daily budget.
    let mut stocks = holding(stocks());
    stocks[5].alpha = 0.02;
    stocks[4].alpha = 0.015;
    let settings = base_settings("  max_daily_turnover: 0.05");
    let weights = build(&stocks, &settings, 1.0);
    assert!(
        turnover(&stocks, &weights) <= 0.05 + 1e-6,
        "{}",
        turnover(&stocks, &weights)
    );
}

#[test]
fn a_budget_that_ignores_how_far_apart_the_alphas_are() {
    // E19: with alphas close together against their doubt, the budget falls to its floor multiple.
    let mut stocks = holding(stocks());
    for stock in &mut stocks[..STOCKS] {
        stock.doubt = Some(1.0);
    }
    stocks[5].alpha = 0.02;
    let gated = "  max_daily_turnover: 0.10\n  conviction_budget_gate_enabled: true";
    let weights = build(&stocks, &base_settings(gated), 1.0);
    assert!(
        turnover(&stocks, &weights) <= 0.05 + 1e-6,
        "{}",
        turnover(&stocks, &weights)
    );
}

#[test]
fn a_position_too_small_to_keep() {
    // E20: no stock ends between zero and the minimum position unless a rule keeps it.
    let weights = build(&stocks(), &base_settings("  min_position_pct: 0.05"), 1.0);
    for w in &weights[..STOCKS] {
        assert!(*w == 0.0 || *w >= 0.05 - 1e-9, "{weights:?}");
    }
}

#[test]
fn a_trade_too_small_to_be_worth_it() {
    // E25: a stock whose change is under the band keeps its weight; cash takes the difference.
    let stocks = holding(stocks());
    let banded = build(&stocks, &base_settings("  rebalance_band_pct: 0.5"), 1.0);
    for i in 0..4 {
        assert!((banded[i] - 0.20).abs() < 1e-9, "{banded:?}");
    }
    // The one small order of a quiet day goes by what that left out.
    let settings = base_settings("");
    let day = |settings| Day {
        stocks: &stocks,
        settings,
        cost: Cost::Flat(10.0),
        notional: 1_000_000.0,
        buying: 1.0,
    };
    let free = day(&settings).build(&risk()).unwrap();
    assert_eq!(free.left_out, [0.0; CASH + 1]);
    let banded = base_settings("  rebalance_band_pct: 0.5");
    let left_out = day(&banded).build(&risk()).unwrap().left_out;
    for i in 0..STOCKS {
        assert!(
            (left_out[i] - (free.weights[i] - stocks[i].held)).abs() < 1e-6,
            "{left_out:?}"
        );
    }
    assert_eq!(left_out[STOCKS..], [0.0; 2]);
}

#[test]
fn a_step_that_goes_further_than_the_pace() {
    // E26: a held book moves only part of the way to its aim.
    let stocks = holding(stocks());
    let full = build(&stocks, &base_settings("  aim_adjustment_rate: 1.0"), 1.0);
    let half = build(&stocks, &base_settings("  aim_adjustment_rate: 0.5"), 1.0);
    let (moved_full, moved_half) = (turnover(&stocks, &full), turnover(&stocks, &half));
    assert!(moved_half < moved_full - 1e-6, "{moved_half} {moved_full}");
}

#[test]
fn a_setting_that_is_ignored_instead_of_refused() {
    // A value this engine does not build is an error, never a silent default.
    let yaml = "portfolio:\n  vol_target_annual: 0.1\n";
    assert!(settings(yaml).is_err());
    let refused = std::panic::catch_unwind(|| base_settings("  vol_target_annual: 0.1"));
    assert!(refused.is_err());
}

#[test]
fn a_setting_misspelled_or_out_of_range() {
    // A key this code doesn't know, or a share of the book outside 0 to 1, is refused rather than read as a default.
    for more in [
        "  max_positon_pct: 0.1",
        "  cash_sleeve_pct: 1.0",
        "  max_position_pct: 0.0",
    ] {
        assert!(std::panic::catch_unwind(|| base_settings(more)).is_err(), "{more}");
    }
}

#[test]
fn a_stock_with_a_part_of_a_position_has_a_full_one() {
    // The stance of a stock gives it a part of the cap of all: here half of 30%, whether it is new or held above that.
    for held in [false, true] {
        let mut stocks = if held { holding(stocks()) } else { stocks() };
        stocks[0].alpha = 0.05;
        stocks[0].most = 0.5;
        if held {
            stocks[0].held = 0.25;
            stocks[BENCHMARK].held -= 0.05;
        }
        let weights = build(&stocks, &base_settings(""), 1.0);
        assert!((weights[0] - 0.15).abs() < 1e-6, "{weights:?}");
    }
}

#[test]
fn a_cut_cap_that_the_days_volume_cant_reach() {
    // E12 with E18: the cap falls below a holding further than a day's volume can sell. The sale goes as far as the
    // volume allows, instead of no book fitting and the whole holding being kept.
    let mut stocks = holding(stocks());
    stocks[0].most = 0.10;
    stocks[0].volume = Some(100_000.0);
    let weights = build(&stocks, &base_settings("  max_pct_adv: 0.1"), 1.0);
    assert!((weights[0] - 0.19).abs() < 1e-6, "{weights:?}");
}

#[test]
fn an_exit_or_a_small_remainder_that_the_days_volume_changes() {
    // E21 and E25 with E18: a hard-risk exit is sold whole whatever the volume, and what the volume can't sell
    // is kept even when it is under the minimum position, instead of being dropped and sold past the limit.
    let volume = |held: f64, most: f64, exit: bool| {
        let mut stocks = holding(stocks());
        stocks[0].held = held;
        stocks[BENCHMARK].held += 0.20 - held;
        stocks[0].most = most;
        stocks[0].exit = exit;
        stocks[0].volume = Some(100_000.0);
        build(&stocks, &base_settings("  max_pct_adv: 0.1"), 1.0)[0]
    };
    assert!(volume(0.20, 1.0, true) < 1e-9);
    assert!((volume(0.02, 0.005, false) - 0.01).abs() < 1e-6);
}

#[test]
fn a_tie_between_new_names_left_to_rounding() {
    // The rebuild's tie rule: two new names want the same capped weight and the budget pays for one and a half. The
    // better forecast is bought in full; with equal forecasts, the first by ticker. Without the rule the step splits
    // the money and buys 1.5% of each. The held names are at their cap, so the step buys 3% of the pair: 2% goes to
    // the first, and the 1% left is too small to keep and stays in cash.
    let tie = |alpha_4: f64, alpha_5: f64| {
        let mut stocks = holding(stocks());
        for (i, alpha) in [(4, alpha_4), (5, alpha_5)] {
            stocks[i].most = 0.1;
            stocks[i].alpha = alpha;
        }
        build(
            &stocks,
            &base_settings("  max_daily_turnover: 0.03\n  max_position_pct: 0.20"),
            1.0,
        )
    };
    let equal = tie(0.051, 0.051);
    assert!(equal[4] > 0.0 && equal[5] < 1e-9, "{equal:?}");
    let better = tie(0.051, 0.052);
    assert!(better[5] > 0.0 && better[4] < 1e-9, "{better:?}");
    for book in [equal, better] {
        assert!((book.iter().sum::<f64>() - 1.0).abs() < 1e-9, "{book:?}");
    }
}
