//! Writes an invented recorded day folder for the tests. All names, prices, returns and settings are invented.

use std::{
    fs::{self, File},
    path::Path,
    sync::Arc,
};

use arrow::{
    array::{ArrayRef, Float64Array, StringArray},
    datatypes::{DataType, Field, Schema},
    record_batch::RecordBatch,
};
use ne_crucible::calendar::Date;
use parquet::{arrow::ArrowWriter, basic::Compression, file::properties::WriterProperties};

/// The day the invented folder is named.
pub const DAY: &str = "2026-12-31";

const SETTINGS: &str = "portfolio:
  book_notional_usd: 1000000.0
  risk_aversion: 2.0
  cash_sleeve_pct: 0.40
  min_position_pct: 0.02
  max_position_pct: 0.50
  max_pct_adv: null
  max_daily_turnover: null
  sigma_horizon_days: 1
  conviction_budget_gate_enabled: false
  conviction_ir_floor: 0.25
  conviction_ir_full: 0.75
  conviction_budget_min_multiple: 0.5
  conviction_gate_min_names: 2
  min_hold_days: null
  exit_rank_buffer: null
  rebalance_band_pct: null
  aim_adjustment_rate: 1.0
  negative_alpha_exit_below: null
  covariance_shrinkage: ledoit_wolf
  vol_target_annual: null
  alpha_uncertainty_penalty: 0.0
  ineligible_held_exit: discretionary
";

const RECIPE: &str = "spec:
  benchmark: IDX
  cost_model:
    name: flat_bps_v0
    params:
      half_spread_bps: 1.0
      commission_bps: 1.0
      slippage_bps: 1.0
";

const SESSION: &str = r#"{
  "tickers": ["AAA", "BBB", "CCC"],
  "alpha_hat": [0.02, 0.01, 0.03],
  "alpha_uncertainty": null,
  "eligibility": [true, true, true],
  "stance_caps": [1.0, 1.0, 1.0]
}
"#;

const HARD_RISK: &str = r#"{
  "buy_multiplier": 1.0,
  "forced": {}
}
"#;

const ORDER_BOOK: &str = r#"{
  "portfolio_notional_usd": 1000000.0,
  "rows": [
    {"ticker": "AAA", "action": "sell", "alpha_rank": 2, "target_weight": 0.09999999999948972, "trade_shares": -2000, "previous_shares": 3000, "previous_weight": 0.30, "share_price_usd": 100.0, "held_sessions": null},
    {"ticker": "BBB", "action": "sell", "alpha_rank": 3, "target_weight": 0.0, "trade_shares": -6000, "previous_shares": 6000, "previous_weight": 0.30, "share_price_usd": 50.0, "held_sessions": null},
    {"ticker": "CCC", "action": "buy", "alpha_rank": 1, "target_weight": 0.5000000000002898, "trade_shares": 25000, "previous_shares": 0, "previous_weight": 0.0, "share_price_usd": 20.0, "held_sessions": null},
    {"ticker": "IDX", "action": "hold", "alpha_rank": null, "target_weight": 0.0, "trade_shares": null, "previous_shares": null, "previous_weight": 0.0, "share_price_usd": null, "held_sessions": null},
    {"ticker": "CASH", "action": "cash", "alpha_rank": null, "target_weight": 0.4000000000002205, "trade_shares": null, "previous_shares": null, "previous_weight": 0.40, "share_price_usd": null, "held_sessions": null}
  ],
  "optimizer": {"solved": {"churn_controls": {"protected": [], "released": []}}}
}
"#;

fn days() -> Vec<String> {
    let end = Date::parse(DAY).unwrap();
    let mut date = Date::parse("2025-01-01").unwrap();
    let mut days = Vec::new();
    while date <= end {
        if date.is_trading_day().unwrap() {
            days.push(date.to_string());
        }
        date = date.next();
    }
    days.split_off(days.len() - 260)
}

fn invented_return(name: usize, day: usize) -> f64 {
    let mixed = (name * 53 + day * 97 + name * day * 17 + 7) % 251;
    (mixed as f64 / 251.0 - 0.5) * 0.04
}

fn prices(target: f64, name: usize, count: usize) -> Vec<f64> {
    let mut prices = Vec::with_capacity(count);
    let mut price = 1.0;
    for day in 0..count {
        price *= 1.0 + invented_return(name, day);
        prices.push(price);
    }
    let scale = target / prices[count - 1];
    prices.into_iter().map(|price| price * scale).collect()
}

fn write_parquet(path: &Path, fields: Vec<Field>, arrays: Vec<ArrayRef>) {
    let batch = RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays).unwrap();
    let file = File::create(path).unwrap();
    let properties = WriterProperties::builder().set_compression(Compression::SNAPPY).build();
    let mut writer = ArrowWriter::try_new(file, batch.schema(), Some(properties)).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
}

/// Writes the invented day into `folder`.
pub fn write(folder: &Path) {
    fs::create_dir_all(folder).unwrap();
    fs::write(folder.join("input_session_inputs.json"), SESSION).unwrap();
    fs::write(folder.join("input_hard_risk.json"), HARD_RISK).unwrap();
    fs::write(folder.join("result_order_book.json"), ORDER_BOOK).unwrap();
    fs::write(folder.join("input_s_params.yaml"), SETTINGS).unwrap();
    fs::write(folder.join("input_s_arm.yaml"), RECIPE).unwrap();

    let tickers = ["AAA", "BBB", "CCC", "IDX"];
    let volumes = [5_000_000.0, 4_000_000.0, 3_000_000.0, 9_000_000.0];
    write_parquet(
        &folder.join("input_features.parquet"),
        vec![
            Field::new("ticker", DataType::Utf8, false),
            Field::new("dollar_volume_20d_raw", DataType::Float64, true),
        ],
        vec![
            Arc::new(StringArray::from(tickers.to_vec())),
            Arc::new(Float64Array::from(volumes.to_vec())),
        ],
    );

    let days = days();
    let targets = [100.0, 50.0, 20.0, 200.0];
    let series: Vec<Vec<f64>> = targets
        .iter()
        .enumerate()
        .map(|(name, target)| prices(*target, name, days.len()))
        .collect();
    let mut panel_days = Vec::new();
    let mut panel_tickers = Vec::new();
    let mut closes = Vec::new();
    for (day_index, day) in days.iter().enumerate() {
        for (name, ticker) in tickers.iter().enumerate() {
            panel_days.push(day.clone());
            panel_tickers.push((*ticker).to_owned());
            closes.push(series[name][day_index]);
        }
    }
    write_parquet(
        &folder.join("input_panel.parquet"),
        vec![
            Field::new("trading_day", DataType::Utf8, false),
            Field::new("ticker", DataType::Utf8, false),
            Field::new("high_raw", DataType::Float64, true),
            Field::new("low_raw", DataType::Float64, true),
            Field::new("close_raw", DataType::Float64, true),
            Field::new("volume_raw", DataType::Float64, true),
        ],
        vec![
            Arc::new(StringArray::from(panel_days)),
            Arc::new(StringArray::from(panel_tickers)),
            Arc::new(Float64Array::from(closes.clone())),
            Arc::new(Float64Array::from(closes.clone())),
            Arc::new(Float64Array::from(closes.clone())),
            Arc::new(Float64Array::from(closes)),
        ],
    );
}
