//! What a company's own filings say about it on a day: how much it earns, owes and grows, and what it costs.

use std::collections::BTreeMap;

use crate::calendar::Date;

/// One number of a 10-K or 10-Q.
#[derive(Clone, Debug)]
pub struct Fact {
    /// Such as us-gaap:Assets.
    pub concept: String,
    pub unit: String,
    /// A balance has none.
    pub start: Option<Date>,
    pub end: Date,
    pub value: f64,
    pub filed: Date,
    /// The filing. Of two on the same day the higher one is the newer.
    pub accession: String,
}

/// So many shares became one of today's, for all numbers from before that day. After two for one it is 2.
#[derive(Clone, Copy, Debug)]
pub struct Split {
    pub day: Date,
    pub shares: f64,
}

/// Companies name the same thing in different ways, and change the name now and then. For each period the first name
/// here that has it counts.
const INCOME: &[&str] = &[
    "NetIncomeLoss",
    "NetIncomeLossAvailableToCommonStockholdersBasic",
    "ProfitLoss",
];
const REVENUE: &[&str] = &[
    "Revenues",
    "RevenueFromContractWithCustomerExcludingAssessedTax",
    "SalesRevenueNet",
    "RevenueFromContractWithCustomerIncludingAssessedTax",
];
const GROSS_PROFIT: &[&str] = &["GrossProfit"];
const COST: &[&str] = &["CostOfRevenue", "CostOfGoodsAndServicesSold"];
const FROM_OPERATIONS: &[&str] = &[
    "NetCashProvidedByUsedInOperatingActivities",
    "NetCashProvidedByUsedInOperatingActivitiesContinuingOperations",
];
const INVESTED: &[&str] = &[
    "PaymentsToAcquirePropertyPlantAndEquipment",
    "PaymentsToAcquireProductiveAssets",
];
const DIVIDENDS: &[&str] = &[
    "PaymentsOfDividendsCommonStock",
    "PaymentsOfDividends",
    "PaymentsOfOrdinaryDividends",
];
const PER_SHARE: &[&str] = &[
    "EarningsPerShareDiluted",
    "EarningsPerShareBasicAndDiluted",
    "EarningsPerShareBasic",
];
const EQUITY: &[&str] = &[
    "StockholdersEquity",
    "StockholdersEquityIncludingPortionAttributableToNoncontrollingInterest",
];

const CURRENT_ASSETS: &[&str] = &["AssetsCurrent"];
const CURRENT_LIABILITIES: &[&str] = &["LiabilitiesCurrent"];
const SHARES: &[&str] = &[
    "dei:EntityCommonStockSharesOutstanding",
    "CommonStockSharesOutstanding",
    "WeightedAverageNumberOfDilutedSharesOutstanding",
];
/// For what is owed: what else there is on that day, then all of it, then its parts.
const ASSETS: &[&str] = &["Assets"];
const ALL_DEBT: &[&str] = &["DebtLongtermAndShorttermCombinedAmount"];
const LONG: &[&str] = &["LongTermDebt"];
const LONG_WITH_LEASES: &[&str] = &["LongTermDebtAndCapitalLeaseObligationsIncludingCurrentMaturities"];
/// Due after a year.
const LATER: &[&str] = &["LongTermDebtNoncurrent", "LongTermDebtAndCapitalLeaseObligations"];
/// The part of the long-term debt that is due within a year.
const SOON: &[&str] = &["LongTermDebtCurrent", "LongTermDebtAndCapitalLeaseObligationsCurrent"];
/// All that is due within a year, short-term debt too.
const ALL_SOON: &[&str] = &["DebtCurrent"];
const BORROWED_SHORT: &[&str] = &["ShortTermBorrowings"];
const PAPER: &[&str] = &["CommercialPaper"];

const READ: [&[&str]; 21] = [
    INCOME,
    REVENUE,
    GROSS_PROFIT,
    COST,
    FROM_OPERATIONS,
    INVESTED,
    DIVIDENDS,
    PER_SHARE,
    EQUITY,
    CURRENT_ASSETS,
    CURRENT_LIABILITIES,
    SHARES,
    ASSETS,
    ALL_DEBT,
    LONG,
    LONG_WITH_LEASES,
    LATER,
    SOON,
    ALL_SOON,
    BORROWED_SHORT,
    PAPER,
];

fn plain(concept: &str) -> &str {
    concept.strip_prefix("us-gaap:").unwrap_or(concept)
}

/// Whether `figures` looks at such a number. A filing has some thousand others.
pub fn reads(concept: &str) -> bool {
    READ.iter().any(|names| names.contains(&plain(concept)))
}

/// A company that reports no more isn't kept at its last numbers for longer than this.
const OLDEST: i64 = 400;
/// The days of a year. Many companies count in weeks.
const YEAR: std::ops::RangeInclusive<i64> = 350..=380;
/// No growth above this is believed.
const MOST_GROWTH: f64 = 2.0;

type Period = (Option<Date>, Date);

/// A number and the day it was filed.
type Said = (f64, Date);

/// What was known about one company on a day.
pub struct Known<'a> {
    facts: Vec<&'a Fact>,
    on: Date,
    /// The day of its newest balance sheet. All figures but growth are of this day or of the twelve months until it, so
    /// that no figure mixes two reports.
    day: Option<Date>,
    /// The price of a share as it was at the end of `on`.
    close: f64,
    splits: &'a [Split],
}

impl Known<'_> {
    /// The newest word on each period.
    fn series(&self, names: &[&str], unit: &str) -> BTreeMap<Period, Said> {
        let mut best: BTreeMap<Period, (usize, &Fact)> = BTreeMap::new();
        for fact in &self.facts {
            let name = plain(&fact.concept);
            let Some(rank) = names.iter().position(|of| *of == name).filter(|_| fact.unit == unit) else {
                continue;
            };
            let new = (rank, *fact);
            let had = best.entry((fact.start, fact.end)).or_insert(new);
            let newer = (fact.filed, &fact.accession) >= (had.1.filed, &had.1.accession);
            if rank < had.0 || rank == had.0 && newer {
                *had = new;
            }
        }
        best.into_iter()
            .map(|(at, (_, fact))| (at, (fact.value, fact.filed)))
            .collect()
    }

    /// What it says about time spans, by their first and last day.
    fn spans(&self, names: &[&str], unit: &str) -> BTreeMap<(Date, Date), Said> {
        let series = self.series(names, unit).into_iter();
        series
            .filter_map(|((start, end), said)| Some(((start?, end), said)))
            .collect()
    }

    /// On the day of the balance sheet.
    fn balance(&self, names: &[&str]) -> Option<f64> {
        let series = self.series(names, "USD");
        series.get(&(None, self.day?)).map(|(value, _)| *value)
    }

    /// The twelve months until the balance sheet: a whole year, or the last whole year with what this year has so far in
    /// place of the same months of last year. A report has these three sums, however long a company's quarters are.
    fn months(&self, names: &[&str]) -> Option<Vec<(f64, (Date, Date))>> {
        let spans = self.spans(names, "USD");
        let end = self.day?;
        // The longest comes first.
        let mut until = spans
            .keys()
            .filter(|(start, to)| *to == end && length(*start, end) <= *YEAR.end());
        let new = *until.next()?;
        let days = length(new.0, end);
        if YEAR.contains(&days) {
            return Some(vec![(1.0, new)]);
        }
        let near = |a: Date, b: Date| a.days_since(b).abs() <= 7;
        let mut whole = spans.keys().filter(|(from, to)| YEAR.contains(&length(*from, *to)));
        let year = *whole.find(|(_, to)| near(new.0, to.next()))?;
        let mut same = spans
            .keys()
            .filter(|(from, to)| (length(*from, *to) - days).abs() <= 10);
        let same = *same.find(|(from, _)| near(*from, year.0))?;
        Some(vec![(1.0, new), (1.0, year), (-1.0, same)])
    }

    /// Adds up these months. What the cash flow statement of one of them doesn't name is `missing`.
    fn sum(&self, names: &[&str], months: Option<Vec<(f64, (Date, Date))>>, missing: Option<f64>) -> Option<f64> {
        let spans = self.spans(names, "USD");
        let of =
            |(sign, span): (f64, (Date, Date))| Some(sign * spans.get(&span).map(|(value, _)| *value).or(missing)?);
        months?.into_iter().map(of).sum()
    }

    fn year(&self, names: &[&str]) -> Option<f64> {
        self.sum(names, self.months(names), None)
    }

    /// A cash flow statement that names no dividends says that there were none.
    fn dividends(&self) -> Option<f64> {
        self.sum(DIVIDENDS, self.months(FROM_OPERATIONS), Some(0.0))
    }

    /// By how much the newest whole year is above the one so many years before, for each year between.
    fn growth(&self, names: &[&str], unit: &str, years: i32, splits: &[Split]) -> Option<f64> {
        let spans = self.spans(names, unit);
        let whole = spans
            .iter()
            .filter(|((from, to), _)| YEAR.contains(&length(*from, *to)));
        let whole: BTreeMap<Date, f64> = whole
            .map(|((_, end), (value, filed))| (*end, value / shares_since(splits, *filed, self.on)))
            .collect();
        let (last, now) = whole.last_key_value()?;
        if self.day?.days_since(*last) > *YEAR.end() {
            return None;
        }
        let away = |end: Date| (last.days_since(end) as f64 - 365.25 * f64::from(years)).abs();
        let (_, before) = whole.iter().find(|(end, _)| away(**end) <= 20.0)?;
        let grown = (now / before).powf(1.0 / f64::from(years)) - 1.0;
        (*before > 0.0 && *now > 0.0).then_some(grown.min(MOST_GROWTH))
    }

    /// All that it borrowed. Companies split it up in many ways. Who has no short-term debt doesn't say so.
    fn debt(&self) -> Option<f64> {
        let of = |names| self.balance(names);
        let soon = of(SOON).or_else(|| Some((of(LONG)? - of(LATER)?).max(0.0)));
        let short = of(BORROWED_SHORT).or_else(|| of(PAPER));
        let short = short.or_else(|| Some((of(ALL_SOON)? - soon?).max(0.0))).unwrap_or(0.0);
        let parts = || Some(of(LATER)? + of(ALL_SOON).unwrap_or_else(|| soon.unwrap_or(0.0) + short));
        let all = of(ALL_DEBT).or_else(|| Some(of(LONG)? + short)).or_else(parts);
        all.or_else(|| Some(of(LONG_WITH_LEASES)? + short))
    }

    /// What all shares cost. The first page of a filing has the newest count of them.
    fn worth(&self) -> Option<f64> {
        let newest = |i: usize| {
            let series = self.series(&SHARES[i..=i], "shares");
            let ((_, end), said) = series.into_iter().max_by_key(|((start, end), _)| (*end, *start))?;
            (said.0 > 0.0 && end >= self.day?).then_some(said)
        };
        let (count, filed) = (0..SHARES.len()).find_map(newest)?;
        Some(self.close * count * shares_since(self.splits, filed, self.on))
    }

    fn gross_profit(&self) -> Option<f64> {
        let named = self.year(GROSS_PROFIT);
        named.or_else(|| Some(self.year(REVENUE)? - self.year(COST)?))
    }
}

fn length(start: Date, end: Date) -> i64 {
    end.days_since(start) + 1
}

/// How many of today's shares one from that day is.
fn shares_since(splits: &[Split], day: Date, on: Date) -> f64 {
    let since = splits.iter().filter(|split| split.day > day && split.day <= on);
    since.map(|split| split.shares).product()
}

/// A share of nothing isn't a number, and must not look like a very large one.
fn share(value: f64, of: f64) -> Option<f64> {
    (of != 0.0).then_some(value / of)
}

fn over(value: f64, of: f64) -> Option<f64> {
    (of > 0.0).then_some(value / of)
}

type Figure = fn(&Known<'_>) -> Option<f64>;

/// The company inputs that come from filings, by their feature names, and how each is computed.
pub const FIGURES: [(&str, Figure); 11] = [
    ("roe_ratio", |of| {
        Some(over(of.year(INCOME)?, of.balance(EQUITY)?)?.clamp(-1.0, 1.0))
    }),
    ("debt_to_equity_div2_ratio", |of| {
        Some((over(of.debt()?, of.balance(EQUITY)?)? / 2.0).clamp(-3.0, 3.0))
    }),
    ("gross_margin_ratio", |of| {
        Some(over(of.gross_profit()?, of.year(REVENUE)?)?.clamp(0.0, 1.0))
    }),
    ("current_ratio_div3_ratio", |of| {
        Some((over(of.balance(CURRENT_ASSETS)?, of.balance(CURRENT_LIABILITIES)?)? / 3.0).clamp(0.0, 3.0))
    }),
    ("pe_div30_ratio", |of| {
        Some((share(of.worth()?, of.year(INCOME)?)? / 30.0).clamp(-3.0, 3.0))
    }),
    ("pb_div5_ratio", |of| {
        Some((share(of.worth()?, of.balance(EQUITY)?)? / 5.0).clamp(-3.0, 3.0))
    }),
    ("fcf_yield_ratio", |of| {
        Some(share(of.year(FROM_OPERATIONS)? - of.year(INVESTED)?, of.worth()?)?.clamp(-0.5, 0.5))
    }),
    ("revenue_growth_3y_ratio", |of| of.growth(REVENUE, "USD", 3, &[])),
    ("eps_growth_3y_ratio", |of| {
        of.growth(PER_SHARE, "USD/shares", 3, of.splits)
    }),
    ("capex_growth_5y_ratio", |of| of.growth(INVESTED, "USD", 5, &[])),
    ("payout_ratio", |of| {
        Some(over(of.dividends()?, of.year(INCOME)?)?.clamp(0.0, 2.0))
    }),
];

/// The `FIGURES` of a stock on a day. What can't be computed is NaN. A fact counts from the day of its filing on. `close`
/// is the price at the end of the day, for one share as it was that day.
pub fn figures(facts: &[Fact], on: Date, close: f64, splits: &[Split]) -> BTreeMap<&'static str, f64> {
    let mut known = Known {
        facts: facts.iter().filter(|fact| fact.filed <= on).collect(),
        on,
        day: None,
        close,
        splits,
    };
    let sheets = known.series(ASSETS, "USD").into_keys();
    known.day = sheets
        .map(|(_, end)| end)
        .max()
        .filter(|end| on.days_since(*end) <= OLDEST);
    FIGURES
        .into_iter()
        .map(|(name, figure)| (name, figure(&known).unwrap_or(f64::NAN)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: &str = "2026-12-24";

    fn date(text: &str) -> Date {
        Date::parse(text).unwrap()
    }

    /// Dollars, filed a month after the end of the span.
    fn over(concept: &str, start: &str, end: &str, value: f64) -> Fact {
        let mut filed = date(end);
        for _ in 0..30 {
            filed = filed.next();
        }
        Fact {
            concept: format!("us-gaap:{concept}"),
            unit: "USD".into(),
            start: Some(date(start)),
            end: date(end),
            value,
            filed,
            accession: "1".into(),
        }
    }

    fn at(concept: &str, value: f64) -> Fact {
        Fact {
            start: None,
            ..over(concept, "2026-07-01", "2026-09-30", value)
        }
    }

    /// Twelve months until the end of September, as a report has them.
    fn months(concept: &str, value: f64) -> Vec<Fact> {
        vec![
            over(concept, "2026-01-01", "2026-09-30", 0.75 * value),
            over(concept, "2025-01-01", "2025-09-30", 0.75 * value),
            over(concept, "2025-01-01", "2025-12-31", value),
        ]
    }

    const OPERATIONS: &str = "NetCashProvidedByUsedInOperatingActivities";
    const CAPEX: &str = "PaymentsToAcquirePropertyPlantAndEquipment";

    /// A company of which everything is known.
    fn whole() -> Vec<Fact> {
        let mut facts: Vec<Fact> = [
            ("NetIncomeLoss", 20.0),
            ("Revenues", 100.0),
            ("CostOfRevenue", 60.0),
            (OPERATIONS, 30.0),
            (CAPEX, 10.0),
            ("PaymentsOfDividends", 4.0),
        ]
        .into_iter()
        .flat_map(|(concept, value)| months(concept, value))
        .collect();
        facts.extend([
            at("Assets", 1000.0),
            at("StockholdersEquity", 100.0),
            at("LongTermDebt", 50.0),
            at("AssetsCurrent", 90.0),
            at("LiabilitiesCurrent", 60.0),
            Fact {
                concept: SHARES[0].into(),
                unit: "shares".into(),
                ..at("", 100.0)
            },
            over("Revenues", "2022-01-01", "2022-12-31", 50.0),
            over(CAPEX, "2020-01-01", "2020-12-31", 5.0),
        ]);
        for (start, end, earned) in [("2022-01-01", "2022-12-31", 1.0), ("2025-01-01", "2025-12-31", 2.0)] {
            facts.push(Fact {
                unit: "USD/shares".into(),
                ..over("EarningsPerShareDiluted", start, end, earned)
            });
        }
        facts
    }

    fn without(concept: &str) -> Vec<Fact> {
        let mut facts = whole();
        facts.retain(|fact| plain(&fact.concept) != concept);
        facts
    }

    fn figure(facts: &[Fact], name: &str) -> f64 {
        figures(facts, date(ON), 10.0, &[])[name]
    }

    #[test]
    fn a_figure_that_is_never_computed_or_wrong() {
        let expected = [
            ("roe_ratio", 0.2),
            ("debt_to_equity_div2_ratio", 0.25),
            ("gross_margin_ratio", 0.4),
            ("current_ratio_div3_ratio", 0.5),
            ("pe_div30_ratio", 50.0 / 30.0),
            ("pb_div5_ratio", 2.0),
            ("fcf_yield_ratio", 0.02),
            ("revenue_growth_3y_ratio", 2.0_f64.powf(1.0 / 3.0) - 1.0),
            ("eps_growth_3y_ratio", 2.0_f64.powf(1.0 / 3.0) - 1.0),
            ("capex_growth_5y_ratio", 2.0_f64.powf(1.0 / 5.0) - 1.0),
            ("payout_ratio", 0.2),
        ];
        let figures = figures(&whole(), date(ON), 10.0, &[]);
        assert_eq!(figures.len(), expected.len());
        for (name, value) in expected {
            assert!((figures[name] - value).abs() < 1e-12, "{name} {}", figures[name]);
        }
    }

    #[test]
    fn a_filing_counted_before_its_day_or_an_old_word_after_a_correction() {
        let mut facts = whole();
        let mut corrected = at("StockholdersEquity", 50.0);
        corrected.filed = date(ON);
        facts.insert(0, corrected);
        assert_eq!(figure(&facts, "roe_ratio"), 0.4);
        facts[0].filed = date("2026-12-25");
        assert_eq!(figure(&facts, "roe_ratio"), 0.2);
    }

    #[test]
    fn a_company_that_changes_the_name_of_a_number_loses_its_past() {
        let mut facts = without("NetIncomeLoss");
        facts.extend(months("ProfitLoss", 20.0));
        let last = facts.len() - 1;
        facts[last].concept = "us-gaap:NetIncomeLoss".into();
        assert_eq!(figure(&facts, "roe_ratio"), 0.2);
        // Both names for the same months: the first in our list counts, however new the other is.
        facts.push(over("ProfitLoss", "2025-01-01", "2025-12-31", 7.0));
        assert_eq!(figure(&facts, "roe_ratio"), 0.2);
    }

    #[test]
    fn a_year_with_a_gap_or_with_months_that_count_twice() {
        let income = months("NetIncomeLoss", 20.0);
        for missing in 0..income.len() {
            let mut facts = without("NetIncomeLoss");
            facts.extend(income.clone());
            facts.remove(facts.len() - income.len() + missing);
            assert!(figure(&facts, "roe_ratio").is_nan(), "{missing}");
        }
        // The same months of last year aren't there, only fewer.
        let mut facts = without("NetIncomeLoss");
        facts.extend(income);
        let same = facts.len() - 2;
        facts[same].end = date("2025-06-30");
        assert!(figure(&facts, "roe_ratio").is_nan());
    }

    #[test]
    fn a_company_that_counts_in_weeks_has_no_year() {
        // A first quarter of 12 weeks, and one of 16.
        for (then, now) in [("2025-11-22", "2026-11-21"), ("2025-12-20", "2026-12-19")] {
            let mut facts = vec![
                over("NetIncomeLoss", "2025-08-31", "2026-08-29", 100.0),
                over("NetIncomeLoss", "2025-08-31", then, 20.0),
                over("NetIncomeLoss", "2026-08-30", now, 25.0),
                at("StockholdersEquity", 210.0),
                at("Assets", 1000.0),
            ];
            for fact in &mut facts {
                fact.filed = date(ON);
                if fact.start.is_none() {
                    fact.end = date(now);
                }
            }
            assert_eq!(figure(&facts, "roe_ratio"), 0.5);
        }
    }

    #[test]
    fn a_figure_made_of_two_reports_or_of_an_old_one() {
        // A new balance sheet without the rest.
        let mut facts = whole();
        facts.push(Fact {
            end: date("2026-10-31"),
            ..at("Assets", 1000.0)
        });
        for (name, figure) in figures(&facts, date(ON), 10.0, &[]) {
            assert!(figure.is_nan() || name.contains("growth"), "{name}");
        }
        // It reports no more.
        let later = figures(&whole(), date("2027-12-24"), 10.0, &[]);
        assert!(later.values().all(|figure| figure.is_nan()));
    }

    #[test]
    fn dividends_that_stopped_or_that_nobody_knows() {
        assert_eq!(figure(&without("PaymentsOfDividends"), "payout_ratio"), 0.0);
        // Nothing since January, so only those of last October to December count.
        let mut facts = whole();
        let new = |fact: &Fact| fact.concept.ends_with("PaymentsOfDividends") && fact.end == date("2026-09-30");
        facts.retain(|fact| !new(fact));
        assert_eq!(figure(&facts, "payout_ratio"), 0.05);
        assert!(figure(&without(OPERATIONS), "payout_ratio").is_nan());
    }

    #[test]
    fn a_debt_that_counts_twice_or_not() {
        let debt = |parts: &[(&str, f64)]| {
            let mut facts = without("LongTermDebt");
            facts.extend(parts.iter().map(|(name, value)| at(name, *value)));
            figure(&facts, "debt_to_equity_div2_ratio") * 200.0
        };
        let (long, later, soon) = ("LongTermDebt", "LongTermDebtNoncurrent", "LongTermDebtCurrent");
        let (short, paper, all_soon) = ("ShortTermBorrowings", "CommercialPaper", "DebtCurrent");
        for parts in [
            &[(later, 100.0), (soon, 10.0), (short, 5.0)][..],
            &[(later, 100.0), (soon, 10.0), (paper, 5.0)],
            // The paper is a part of the borrowings.
            &[(later, 100.0), (soon, 10.0), (short, 5.0), (paper, 3.0)],
            // What is due soon has both the others in it.
            &[(later, 100.0), (soon, 10.0), (short, 5.0), (all_soon, 15.0)],
            &[(later, 100.0), (short, 5.0), (all_soon, 15.0)],
            &[(later, 100.0), (soon, 10.0), (all_soon, 15.0)],
            &[(long, 110.0), (later, 100.0), (short, 5.0)],
            &[(long, 110.0), (soon, 10.0), (all_soon, 15.0)],
            &[(long, 110.0), (later, 100.0), (all_soon, 15.0)],
        ] {
            assert!((debt(parts) - 115.0).abs() < 1e-9, "{parts:?}");
        }
        // Nobody says anything, or only short-term debt: that isn't the same as none.
        assert!(debt(&[]).is_nan() && debt(&[(short, 5.0)]).is_nan());
    }

    #[test]
    fn a_split_that_changes_what_a_company_is_worth_or_how_it_grows() {
        let facts = whole();
        let split = |day| Split {
            day: date(day),
            shares: 2.0,
        };
        let with = |splits: &[Split], name| figures(&facts, date(ON), 10.0, splits)[name];
        // After the count was filed, before it, and only after today.
        assert_eq!(with(&[split("2026-12-01")], "pb_div5_ratio"), 3.0);
        assert_eq!(with(&[split("2026-10-01")], "pb_div5_ratio"), 2.0);
        assert_eq!(with(&[split("2026-12-28")], "pb_div5_ratio"), 2.0);
        // The older year is from before the split, the newer one from after it: it earns four times as much.
        let grown = with(&[split("2024-06-01")], "eps_growth_3y_ratio");
        assert!((grown - (4.0_f64.powf(1.0 / 3.0) - 1.0)).abs() < 1e-12, "{grown}");
    }

    #[test]
    fn a_ratio_to_nothing_or_less_that_looks_like_a_number() {
        let of = |concept: &str, value: f64| {
            let mut facts = whole();
            let named = facts.iter_mut().filter(|fact| plain(&fact.concept) == concept);
            named.for_each(|fact| fact.value = value);
            facts
        };
        let less = of("StockholdersEquity", -100.0);
        assert!(figure(&less, "roe_ratio").is_nan() && figure(&less, "debt_to_equity_div2_ratio").is_nan());
        assert!(figure(&of("NetIncomeLoss", -5.0), "payout_ratio").is_nan());
        assert!(figure(&of("Revenues", 0.0), "gross_margin_ratio").is_nan());
        assert!(figure(&of("NetIncomeLoss", 0.0), "pe_div30_ratio").is_nan());
        assert!(figure(&of("StockholdersEquity", 0.0), "pb_div5_ratio").is_nan());
        assert!(figures(&whole(), date(ON), 0.0, &[])["fcf_yield_ratio"].is_nan());
    }

    #[test]
    fn a_name_that_is_used_but_never_read() {
        assert!(reads("us-gaap:Assets") && reads(SHARES[0]) && !reads("us-gaap:Goodwill"));
    }
}
