//! The company inputs of the features, by their names in the feature table and in the model.

pub const RETURN_ON_EQUITY: &str = "roe_ratio";
pub const DEBT_TO_EQUITY: &str = "debt_to_equity_div2_ratio";
pub const GROSS_MARGIN: &str = "gross_margin_ratio";
pub const CURRENT_RATIO: &str = "current_ratio_div3_ratio";
pub const PRICE_TO_EARNINGS: &str = "pe_div30_ratio";
pub const PRICE_TO_BOOK: &str = "pb_div5_ratio";
pub const FREE_CASH_YIELD: &str = "fcf_yield_ratio";
pub const REVENUE_GROWTH: &str = "revenue_growth_3y_ratio";
pub const EARNINGS_GROWTH: &str = "eps_growth_3y_ratio";
pub const INVESTMENT_GROWTH: &str = "capex_growth_5y_ratio";
pub const PAYOUT: &str = "payout_ratio";
pub const SECTOR_AGE: &str = "sector_earliest_snapshot_backfill_raw";

/// They are passed through as they are, in this order.
pub const ALL: [&str; 12] = [
    SECTOR_AGE,
    RETURN_ON_EQUITY,
    DEBT_TO_EQUITY,
    GROSS_MARGIN,
    CURRENT_RATIO,
    PRICE_TO_EARNINGS,
    PRICE_TO_BOOK,
    FREE_CASH_YIELD,
    REVENUE_GROWTH,
    EARNINGS_GROWTH,
    INVESTMENT_GROWTH,
    PAYOUT,
];
