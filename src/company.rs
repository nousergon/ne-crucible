//! The company inputs of the features: their names, and what a company's own filings say about it on a day.

use std::collections::BTreeMap;

use crate::{calendar::Date, orders::is_price};

// By their names in the feature table and in the model.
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

impl Fact {
    /// Nobody files a number about days that are still to come.
    fn can_be(&self) -> bool {
        self.value.is_finite() && self.end <= self.filed && self.start.is_none_or(|start| start <= self.end)
    }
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
const SHARES: &[&str] = &["dei:EntityCommonStockSharesOutstanding", "CommonStockSharesOutstanding"];
/// A company with several classes of shares names no count of them all.
const AVERAGE_SHARES: &[&str] = &["WeightedAverageNumberOfDilutedSharesOutstanding"];
/// Every balance sheet has it.
const ASSETS: &[&str] = &["Assets"];

const READ: [&[&str]; 13] = [
    INCOME,
    REVENUE,
    GROSS_PROFIT,
    COST,
    FROM_OPERATIONS,
    INVESTED,
    PER_SHARE,
    EQUITY,
    CURRENT_ASSETS,
    CURRENT_LIABILITIES,
    SHARES,
    AVERAGE_SHARES,
    ASSETS,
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
/// How many days a year has. Many companies count in weeks, and then it is 52 or 53 of them.
const YEAR: [i64; 4] = [364, 365, 366, 371];
const LONGEST: i64 = 371;
/// So many days away from the same day of another year does a year of weeks end.
const WEEK: f64 = 7.0;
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
    close: Option<f64>,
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

    /// The sum over the twelve months until the balance sheet: a whole year, or the last whole year with what this year
    /// has so far in place of the same months of last year. A report has these three sums, however long a company's
    /// quarters are. All three are of one name, because two can mean slightly different things. Only a
    /// company that changed the name in between has none like that, and then each sum goes by the name it has.
    fn year(&self, names: &[&str]) -> Option<f64> {
        let one = names.chunks(1).find_map(|name| self.year_of(name));
        one.or_else(|| self.year_of(names))
    }

    fn year_of(&self, names: &[&str]) -> Option<f64> {
        let spans = self.spans(names, "USD");
        let until = self.day?;
        // The longest comes first.
        let mut new = spans
            .iter()
            .filter(|((from, to), _)| *to == until && length(*from, until) <= LONGEST);
        let ((start, _), (new, _)) = new.next()?;
        if is_year(*start, until) {
            return Some(*new);
        }
        let whole = |((from, to), _): &(&(Date, Date), &Said)| is_year(*from, *to) && to.next() == *start;
        let ((first, _), (year, _)) = spans.iter().find(whole)?;
        // The three together are the days after these months of last year. No day is missing or counts twice.
        let same = |((from, to), _): &(&(Date, Date), &Said)| from == first && is_year(to.next(), until);
        let (_, (same, _)) = spans.iter().find(same)?;
        Some(year - same + new)
    }

    /// By how much the newest whole year is above the one so many years before, for each year between.
    fn growth(&self, names: &[&str], unit: &str, years: i32, splits: &[Split]) -> Option<f64> {
        let spans = self.spans(names, unit).into_iter();
        let whole = spans.filter(|((from, to), _)| is_year(*from, *to));
        let whole: BTreeMap<Date, Said> = whole.map(|((_, end), said)| (end, said)).collect();
        let (last, now) = whole.last_key_value().map(|(end, said)| (*end, *said))?;
        if self.day?.days_since(last) > LONGEST {
            return None;
        }
        let away = |end: Date| (last.days_since(end) as f64 - 365.25 * f64::from(years)).abs();
        let (_, before) = whole.into_iter().find(|(end, _)| away(*end) <= WEEK)?;
        // A report has all its numbers in the shares of the day it was filed.
        let of_today = |(value, filed): Said| Some(value / split(splits, filed, self.on)?);
        let (now, before) = (of_today(now)?, of_today(before)?);
        let grown = (now / before).powf(1.0 / f64::from(years)) - 1.0;
        (before > 0.0 && now > 0.0).then_some(grown.min(MOST_GROWTH))
    }

    /// What all shares cost on the day that is asked for, so with the newest count of them. That is on the first page of a
    /// filing and newer than its balance sheet. Without a count the average of the newest quarter stands for it.
    fn worth(&self) -> Option<f64> {
        let newest = |names: &[&str], average: bool| {
            let counts = self.series(names, "shares").into_iter();
            let counts = counts.filter(|((start, _), _)| start.is_some() == average);
            let ((_, end), (count, filed)) = counts.max_by_key(|((start, end), _)| (*end, *start))?;
            (count > 0.0 && end >= self.day?).then_some((count, end, filed))
        };
        let mut counted = SHARES.chunks(1).filter_map(|name| newest(name, false));
        let (count, end, filed) = counted.next().or_else(|| newest(AVERAGE_SHARES, true))?;
        // Of a split between the two days nobody says whether it is in the count.
        let sure = !self.splits.iter().any(|of| of.day > end && of.day <= filed);
        Some(self.close? * count * split(self.splits, filed, self.on).filter(|_| sure)?)
    }

    fn gross_profit(&self) -> Option<f64> {
        let named = self.year(GROSS_PROFIT);
        named.or_else(|| Some(self.year(REVENUE)? - self.year(COST)?))
    }
}

fn length(start: Date, end: Date) -> i64 {
    end.days_since(start) + 1
}

fn is_year(start: Date, end: Date) -> bool {
    YEAR.contains(&length(start, end))
}

/// How many of today's shares one from that day is. `None` if a split says something that can't be.
fn split(splits: &[Split], day: Date, on: Date) -> Option<f64> {
    let since = splits.iter().filter(|split| split.day > day && split.day <= on);
    since
        .map(|split| Some(split.shares).filter(|shares| shares.is_finite() && *shares > 0.0))
        .product()
}

/// A share of nothing isn't a number, and must not look like a very large one.
fn share(value: f64, of: f64) -> Option<f64> {
    (of != 0.0).then_some(value / of)
}

fn over(value: f64, of: f64) -> Option<f64> {
    (of > 0.0).then_some(value / of)
}

type Figure = fn(&Known<'_>) -> Option<f64>;

/// How each input that comes from filings is computed.
pub const FIGURES: [(&str, Figure); 9] = [
    (RETURN_ON_EQUITY, |of| {
        Some(over(of.year(INCOME)?, of.balance(EQUITY)?)?.clamp(-1.0, 1.0))
    }),
    (GROSS_MARGIN, |of| {
        Some(over(of.gross_profit()?, of.year(REVENUE)?)?.clamp(0.0, 1.0))
    }),
    (CURRENT_RATIO, |of| {
        Some((over(of.balance(CURRENT_ASSETS)?, of.balance(CURRENT_LIABILITIES)?)? / 3.0).clamp(0.0, 3.0))
    }),
    (PRICE_TO_EARNINGS, |of| {
        Some((share(of.worth()?, of.year(INCOME)?)? / 30.0).clamp(-3.0, 3.0))
    }),
    (PRICE_TO_BOOK, |of| {
        Some((share(of.worth()?, of.balance(EQUITY)?)? / 5.0).clamp(-3.0, 3.0))
    }),
    (FREE_CASH_YIELD, |of| {
        Some(share(of.year(FROM_OPERATIONS)? - of.year(INVESTED)?, of.worth()?)?.clamp(-0.5, 0.5))
    }),
    (REVENUE_GROWTH, |of| of.growth(REVENUE, "USD", 3, &[])),
    (EARNINGS_GROWTH, |of| of.growth(PER_SHARE, "USD/shares", 3, of.splits)),
    (INVESTMENT_GROWTH, |of| of.growth(INVESTED, "USD", 5, &[])),
];

/// The `FIGURES` of a stock on a day. What can't be computed is NaN. A fact counts from the day of its filing on, unless
/// it can't be. `close` is the price at the end of the day, for one share as it was that day.
pub fn figures(facts: &[Fact], on: Date, close: f64, splits: &[Split]) -> BTreeMap<&'static str, f64> {
    let mut known = Known {
        facts: facts.iter().filter(|fact| fact.filed <= on && fact.can_be()).collect(),
        on,
        day: None,
        close: Some(close).filter(|close| is_price(*close)),
        splits,
    };
    let sheets = known.series(ASSETS, "USD").into_keys();
    known.day = sheets
        .filter(|(start, _)| start.is_none())
        .map(|(_, end)| end)
        .max()
        .filter(|end| on.days_since(*end) <= OLDEST);
    FIGURES
        .into_iter()
        .map(|(name, figure)| {
            (
                name,
                figure(&known).filter(|value| value.is_finite()).unwrap_or(f64::NAN),
            )
        })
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
        ]
        .into_iter()
        .flat_map(|(concept, value)| months(concept, value))
        .collect();
        facts.extend([
            at("Assets", 1000.0),
            at("StockholdersEquity", 100.0),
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
            (RETURN_ON_EQUITY, 0.2),
            (GROSS_MARGIN, 0.4),
            (CURRENT_RATIO, 0.5),
            (PRICE_TO_EARNINGS, 50.0 / 30.0),
            (PRICE_TO_BOOK, 2.0),
            (FREE_CASH_YIELD, 0.02),
            (REVENUE_GROWTH, 2.0_f64.powf(1.0 / 3.0) - 1.0),
            (EARNINGS_GROWTH, 2.0_f64.powf(1.0 / 3.0) - 1.0),
            (INVESTMENT_GROWTH, 2.0_f64.powf(1.0 / 5.0) - 1.0),
        ];
        let figures = figures(&whole(), date(ON), 10.0, &[]);
        assert_eq!(figures.len(), expected.len());
        for (name, value) in expected {
            assert!((figures[name] - value).abs() < 1e-12, "{name} {}", figures[name]);
            assert!(ALL.contains(&name), "no feature reads {name}");
        }
    }

    #[test]
    fn a_filing_counted_before_its_day_or_an_old_word_after_a_correction() {
        let mut facts = whole();
        let mut corrected = at("StockholdersEquity", 50.0);
        corrected.filed = date(ON);
        facts.insert(0, corrected);
        assert_eq!(figure(&facts, RETURN_ON_EQUITY), 0.4);
        facts[0].filed = date("2026-12-25");
        assert_eq!(figure(&facts, RETURN_ON_EQUITY), 0.2);
    }

    #[test]
    fn a_company_that_changes_the_name_of_a_number_loses_its_past() {
        let mut facts = without("NetIncomeLoss");
        facts.extend(months("ProfitLoss", 20.0));
        let last = facts.len() - 1;
        facts[last].concept = "us-gaap:NetIncomeLoss".into();
        assert_eq!(figure(&facts, RETURN_ON_EQUITY), 0.2);
    }

    #[test]
    fn two_names_with_other_meanings_are_mixed_in_one_sum() {
        let mut facts = without("NetIncomeLoss");
        facts.extend(months("ProfitLoss", 20.0));
        // The name that comes first in our list, but only for the whole year.
        facts.push(over("NetIncomeLoss", "2025-01-01", "2025-12-31", 7.0));
        assert_eq!(figure(&facts, RETURN_ON_EQUITY), 0.2);
        // With all three it counts.
        facts.pop();
        facts.extend(months("NetIncomeLoss", 30.0));
        assert_eq!(figure(&facts, RETURN_ON_EQUITY), 0.3);
    }

    #[test]
    fn a_year_with_a_gap_or_with_months_that_count_twice() {
        let income = months("NetIncomeLoss", 20.0);
        for missing in 0..income.len() {
            let mut facts = without("NetIncomeLoss");
            facts.extend(income.clone());
            facts.remove(facts.len() - income.len() + missing);
            assert!(figure(&facts, RETURN_ON_EQUITY).is_nan(), "{missing}");
        }
        // One of the three doesn't fit, some by a single day.
        for (which, start, end) in [
            // Three days too many: 368 aren't a year.
            (1, "2025-01-01", "2025-09-27"),
            (0, "2026-01-02", "2026-09-30"),
            (0, "2025-12-31", "2026-09-30"),
            (1, "2025-01-02", "2025-09-30"),
            (1, "2025-01-01", "2025-06-30"),
            (1, "2025-01-01", "2025-10-31"),
            (2, "2025-01-01", "2025-12-30"),
        ] {
            let mut income = income.clone();
            (income[which].start, income[which].end) = (Some(date(start)), date(end));
            let mut facts = without("NetIncomeLoss");
            facts.extend(income);
            assert!(figure(&facts, RETURN_ON_EQUITY).is_nan(), "{which} {start} {end}");
        }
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
            assert_eq!(figure(&facts, RETURN_ON_EQUITY), 0.5);
        }
    }

    #[test]
    fn a_figure_made_of_two_reports_or_of_an_old_one() {
        // A new balance sheet without the rest.
        let mut facts = whole();
        facts.push(Fact {
            end: date("2026-10-31"),
            filed: date(ON),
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
    fn a_split_that_changes_what_a_company_is_worth_or_how_it_grows() {
        let facts = whole();
        let split = |day| Split {
            day: date(day),
            shares: 2.0,
        };
        let with = |splits: &[Split], name| figures(&facts, date(ON), 10.0, splits)[name];
        // After the count was filed, before it, and only after today.
        assert_eq!(with(&[split("2026-12-01")], PRICE_TO_BOOK), 3.0);
        assert_eq!(with(&[split("2026-09-30")], PRICE_TO_BOOK), 2.0);
        // Between the day of the count and that of its filing nobody knows.
        assert!(with(&[split("2026-10-01")], PRICE_TO_BOOK).is_nan());
        assert_eq!(with(&[split("2026-12-28")], PRICE_TO_BOOK), 2.0);
        // The older year is from before the split, the newer one from after it: it earns four times as much.
        let grown = with(&[split("2024-06-01")], EARNINGS_GROWTH);
        assert!((grown - (4.0_f64.powf(1.0 / 3.0) - 1.0)).abs() < 1e-12, "{grown}");
        // One that can't be, from before both years.
        let bad = Split {
            shares: 0.0,
            ..split("2021-06-01")
        };
        let mut facts = whole();
        facts.push(Fact {
            unit: "USD/shares".into(),
            ..over("EarningsPerShareDiluted", "2020-01-01", "2020-12-31", 1.0)
        });
        assert!(figures(&facts, date(ON), 10.0, &[bad])[EARNINGS_GROWTH] > 0.0);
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
        assert!(figure(&less, RETURN_ON_EQUITY).is_nan());
        assert!(figure(&of("Revenues", 0.0), GROSS_MARGIN).is_nan());
        assert!(figure(&of("NetIncomeLoss", 0.0), PRICE_TO_EARNINGS).is_nan());
        assert!(figure(&of("StockholdersEquity", 0.0), PRICE_TO_BOOK).is_nan());
    }

    #[test]
    fn a_company_whose_shares_are_counted_on_an_old_day_or_in_a_wrong_way() {
        let count = |concept: &str, start: Option<&str>, end: &str, value| Fact {
            unit: "shares".into(),
            start: start.map(date),
            end: date(end),
            filed: date("2026-11-15"),
            ..at(concept, value)
        };
        let average = "WeightedAverageNumberOfDilutedSharesOutstanding";
        let mut facts = without(SHARES[0]);
        // Of the balance sheet before: too old.
        facts.push(count(SHARES[1], None, "2026-06-30", 999.0));
        assert!(figure(&facts, PRICE_TO_BOOK).is_nan());
        // Two averages until the same day: that of the quarter is newer.
        facts.push(count(average, Some("2026-01-01"), "2026-09-30", 140.0));
        facts.push(count(average, Some("2026-07-01"), "2026-09-30", 125.0));
        assert_eq!(figure(&facts, PRICE_TO_BOOK), 2.5);
        // Then a count, then a newer one on the first page.
        facts.push(count(SHARES[1], None, "2026-09-30", 75.0));
        assert_eq!(figure(&facts, PRICE_TO_BOOK), 1.5);
        facts.push(count(SHARES[0], None, "2026-11-10", 50.0));
        assert_eq!(figure(&facts, PRICE_TO_BOOK), 1.0);
    }

    #[test]
    fn a_number_that_can_not_be_changes_a_figure() {
        let mut facts = whole();
        // A balance sheet of a day to come, one of a span, equity that is no number, and earnings that end before they
        // start.
        let of = |concept, value| Fact {
            filed: date(ON),
            ..at(concept, value)
        };
        facts.push(Fact {
            end: date("2026-12-31"),
            ..of("Assets", 1000.0)
        });
        facts.push(Fact {
            start: Some(date("2026-10-01")),
            end: date("2026-10-31"),
            ..of("Assets", 1000.0)
        });
        facts.push(of("StockholdersEquity", f64::INFINITY));
        facts.push(Fact {
            start: Some(date("2026-10-01")),
            ..of("NetIncomeLoss", 7.0)
        });
        assert_eq!(
            figures(&facts, date(ON), 10.0, &[]),
            figures(&whole(), date(ON), 10.0, &[])
        );
    }

    #[test]
    fn a_price_or_a_split_that_can_not_be_makes_a_figure() {
        let priced = [PRICE_TO_EARNINGS, PRICE_TO_BOOK, FREE_CASH_YIELD];
        for close in [0.0, -10.0, f64::NAN, f64::INFINITY] {
            let figures = figures(&whole(), date(ON), close, &[]);
            for (name, figure) in figures {
                assert_eq!(figure.is_nan(), priced.contains(&name), "{close} {name}");
            }
        }
        for shares in [0.0, -2.0, f64::NAN, f64::INFINITY] {
            let split = Split {
                day: date("2026-12-01"),
                shares,
            };
            let figures = figures(&whole(), date(ON), 10.0, &[split]);
            for (name, figure) in figures {
                let missing = priced.contains(&name) || name == EARNINGS_GROWTH;
                assert_eq!(figure.is_nan(), missing, "{shares} {name}");
            }
        }
    }

    #[test]
    fn a_name_that_is_used_but_never_read() {
        assert!(reads("us-gaap:Assets") && reads(SHARES[0]) && !reads("us-gaap:Goodwill"));
    }
}
