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
/// The days of a year and of a quarter. Many companies count in weeks.
const YEAR: std::ops::RangeInclusive<i64> = 350..=380;
const QUARTER: std::ops::RangeInclusive<i64> = 80..=100;
/// From the end of the first to the end of the last of four quarters in a row.
const FOUR_QUARTERS: std::ops::RangeInclusive<i64> = 255..=290;
/// No growth above this is believed.
const MOST_GROWTH: f64 = 2.0;

const NAN: f64 = f64::NAN;

type Period = (Option<Date>, Date);

/// A number and the day it was filed.
type Said = (f64, Date);

/// The facts of one company that were known on a day.
struct Known<'a> {
    facts: Vec<&'a Fact>,
    on: Date,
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
    fn spans(&self, names: &[&str], unit: &str) -> Spans {
        let series = self.series(names, unit).into_iter();
        Spans(
            series
                .filter_map(|((start, end), said)| Some(((start?, end), said)))
                .collect(),
        )
    }

    fn recent(&self, end: Date) -> bool {
        self.on.days_since(end) <= OLDEST
    }

    /// The newest of a balance's numbers.
    fn balance(&self, names: &[&str]) -> f64 {
        self.newest(names, "USD").map_or(NAN, |(value, _)| value)
    }

    fn newest(&self, names: &[&str], unit: &str) -> Option<Said> {
        let series = self.series(names, unit);
        let newest = series.iter().max_by_key(|((start, end), _)| (*end, *start));
        newest.filter(|((_, end), _)| self.recent(*end)).map(|(_, said)| *said)
    }

    /// The last twelve months, in dollars.
    fn year(&self, names: &[&str]) -> f64 {
        let spans = self.spans(names, "USD");
        match spans.last() {
            Some(end) if self.recent(end) => spans.four_quarters().or_else(|| spans.year_to_date()).unwrap_or(NAN),
            _ => NAN,
        }
    }

    /// By how much the newest whole year is above the one so many years before, for each year between.
    fn growth(&self, names: &[&str], unit: &str, years: i32, splits: &[Split]) -> f64 {
        let spans = self.spans(names, unit).0;
        let whole = spans
            .iter()
            .filter(|((start, end), _)| YEAR.contains(&length(*start, *end)));
        let whole: BTreeMap<Date, f64> = whole
            .map(|((_, end), (value, filed))| (*end, value / shares_since(splits, *filed, self.on)))
            .collect();
        let Some((last, now)) = whole.last_key_value().filter(|(end, _)| self.recent(**end)) else {
            return NAN;
        };
        let away = |end: Date| (last.days_since(end) as f64 - 365.25 * f64::from(years)).abs();
        let before = whole.iter().find(|(end, _)| away(**end) <= 20.0);
        match before {
            Some((_, before)) if *before > 0.0 && *now > 0.0 => {
                ((now / before).powf(1.0 / f64::from(years)) - 1.0).min(MOST_GROWTH)
            }
            _ => NAN,
        }
    }

    /// All that it borrowed, on the day of its newest balance sheet. Companies split it up in many ways.
    fn debt(&self) -> f64 {
        let assets = self.series(ASSETS, "USD");
        let day = assets.keys().map(|(_, end)| *end).max();
        let Some(day) = day.filter(|end| self.recent(*end)) else {
            return NAN;
        };
        let of = |names| {
            let series = self.series(names, "USD");
            series.get(&(None, day)).map(|(value, _)| *value)
        };
        let short = of(BORROWED_SHORT).unwrap_or(0.0) + of(PAPER).unwrap_or(0.0);
        let parts = || {
            Some(match (of(LATER)?, of(SOON), of(ALL_SOON)) {
                (later, None, Some(all_soon)) => later + all_soon,
                (later, soon, _) => later + soon.unwrap_or(0.0) + short,
            })
        };
        let long = |names| of(names).map(|long| long + short);
        let all = of(ALL_DEBT).or_else(|| long(LONG)).or_else(parts);
        all.or_else(|| long(LONG_WITH_LEASES)).unwrap_or(NAN)
    }

    /// In today's shares. The first page of a filing has the newest count.
    fn shares(&self, splits: &[Split]) -> f64 {
        let counts = (0..SHARES.len()).filter_map(|i| self.newest(&SHARES[i..=i], "shares"));
        let mut counts = counts.filter(|(count, _)| *count > 0.0);
        counts
            .next()
            .map_or(NAN, |(count, filed)| count * shares_since(splits, filed, self.on))
    }

    /// Nothing at all about dividends means that it pays none, if it reports the rest.
    fn dividends(&self, income: f64) -> f64 {
        match self.spans(DIVIDENDS, "USD").last() {
            Some(end) if self.recent(end) => self.year(DIVIDENDS),
            _ if income.is_nan() => NAN,
            _ => 0.0,
        }
    }
}

struct Spans(BTreeMap<(Date, Date), Said>);

fn length(start: Date, end: Date) -> i64 {
    end.days_since(start) + 1
}

impl Spans {
    fn last(&self) -> Option<Date> {
        self.0.keys().map(|(_, end)| *end).max()
    }

    /// The year or the four quarters after which nothing newer came. The later quarters of a year are often
    /// only in sums since its start.
    fn four_quarters(&self) -> Option<f64> {
        let mut quarters: BTreeMap<Date, f64> = BTreeMap::new();
        let mut years: BTreeMap<Date, f64> = BTreeMap::new();
        for ((start, end), (value, _)) in &self.0 {
            if QUARTER.contains(&length(*start, *end)) {
                quarters.insert(*end, *value);
            }
            if YEAR.contains(&length(*start, *end)) {
                years.insert(*end, *value);
            }
        }
        // In order of their start, and with the same start in order of their end.
        for (((start, end), (value, _)), ((next_start, next_end), (next, _))) in
            self.0.iter().zip(self.0.iter().skip(1))
        {
            if start == next_start && QUARTER.contains(&next_end.days_since(*end)) {
                quarters.entry(*next_end).or_insert(next - value);
            }
        }
        let newest = self.last()?;
        if let Some(year) = years.get(&newest) {
            return Some(*year);
        }
        let last: Vec<(&Date, &f64)> = quarters.iter().rev().take(4).collect();
        let [(end, _), _, _, (oldest, _)] = last.as_slice() else {
            return None;
        };
        let in_a_row = **end == newest && FOUR_QUARTERS.contains(&newest.days_since(**oldest));
        in_a_row.then(|| last.iter().map(|(_, value)| **value).sum())
    }

    /// The last whole year, with what this year has so far in place of the same months of last year. For companies
    /// whose quarters are of 12 and 16 weeks.
    fn year_to_date(&self) -> Option<f64> {
        let end = self.last()?;
        let (&(start, _), (so_far, _)) = self
            .0
            .iter()
            .find(|((from, to), _)| *to == end && length(*from, end) <= *YEAR.end())?;
        let days = length(start, end);
        if YEAR.contains(&days) {
            return Some(*so_far);
        }
        let near = |a: Date, b: Date| a.days_since(b).abs() <= 7;
        let mut whole = self
            .0
            .iter()
            .filter(|((from, to), _)| YEAR.contains(&length(*from, *to)) && near(start, to.next()));
        let (&(year_start, _), (year, _)) = whole.next()?;
        let mut same = self
            .0
            .iter()
            .filter(|((from, to), _)| near(*from, year_start) && (length(*from, *to) - days).abs() <= 10);
        same.next().map(|(_, (before, _))| year - before + so_far)
    }
}

/// How many of today's shares one from that day is.
fn shares_since(splits: &[Split], day: Date, on: Date) -> f64 {
    let since = splits.iter().filter(|split| split.day > day && split.day <= on);
    since.map(|split| split.shares).product()
}

/// The company inputs of a stock on a day, by their feature names. What can't be computed is NaN. A fact counts from the
/// day of its filing on. `close` is the price at the end of the day, for one share as it was that day.
pub fn figures(facts: &[Fact], on: Date, close: f64, splits: &[Split]) -> BTreeMap<&'static str, f64> {
    let known = Known {
        facts: facts.iter().filter(|fact| fact.filed <= on).collect(),
        on,
    };
    let income = known.year(INCOME);
    let revenue = known.year(REVENUE);
    let gross = Some(known.year(GROSS_PROFIT)).filter(|gross| !gross.is_nan());
    let gross = gross.unwrap_or_else(|| revenue - known.year(COST));
    let equity = known.balance(EQUITY);
    let worth = close * known.shares(splits);
    let free_cash = known.year(FROM_OPERATIONS) - known.year(INVESTED);
    // A share of nothing isn't a number, and must not look like a very large one.
    let share = |value: f64, of: f64| if of == 0.0 { NAN } else { value / of };
    let over = |value: f64, of: f64| if of > 0.0 { value / of } else { NAN };
    BTreeMap::from([
        ("roe_ratio", over(income, equity).clamp(-1.0, 1.0)),
        (
            "debt_to_equity_div2_ratio",
            (over(known.debt(), equity) / 2.0).clamp(-3.0, 3.0),
        ),
        ("gross_margin_ratio", over(gross, revenue).clamp(0.0, 1.0)),
        (
            "current_ratio_div3_ratio",
            (over(known.balance(CURRENT_ASSETS), known.balance(CURRENT_LIABILITIES)) / 3.0).clamp(0.0, 3.0),
        ),
        ("pe_div30_ratio", (share(worth, income) / 30.0).clamp(-3.0, 3.0)),
        ("pb_div5_ratio", (share(worth, equity) / 5.0).clamp(-3.0, 3.0)),
        ("fcf_yield_ratio", share(free_cash, worth).clamp(-0.5, 0.5)),
        ("revenue_growth_3y_ratio", known.growth(REVENUE, "USD", 3, &[])),
        ("eps_growth_3y_ratio", known.growth(PER_SHARE, "USD/shares", 3, splits)),
        ("capex_growth_5y_ratio", known.growth(INVESTED, "USD", 5, &[])),
        ("payout_ratio", over(known.dividends(income), income).clamp(0.0, 2.0)),
    ])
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

    fn shares(count: f64) -> Fact {
        Fact {
            concept: SHARES[0].into(),
            unit: "shares".into(),
            ..at("", count)
        }
    }

    fn quarters(concept: &str, value: f64) -> Vec<Fact> {
        vec![
            over(concept, "2026-07-01", "2026-09-30", value),
            over(concept, "2026-04-01", "2026-06-30", value),
            over(concept, "2026-01-01", "2026-03-31", value),
            // The last quarter of a year is only in sums.
            over(concept, "2025-01-01", "2025-09-30", 3.0 * value),
            over(concept, "2025-01-01", "2025-12-31", 4.0 * value),
        ]
    }

    fn known(facts: &[Fact]) -> Known<'_> {
        Known {
            facts: facts.iter().collect(),
            on: date(ON),
        }
    }

    fn figure(facts: &[Fact], name: &str) -> f64 {
        figures(facts, date(ON), 10.0, &[])[name]
    }

    #[test]
    fn a_filing_counted_before_its_day_or_an_old_word_after_a_correction() {
        let mut facts = quarters("NetIncomeLoss", 5.0);
        facts.push(at("StockholdersEquity", 100.0));
        assert_eq!(figure(&facts, "roe_ratio"), 0.2);
        let mut corrected = at("StockholdersEquity", 50.0);
        corrected.filed = date(ON);
        facts.insert(0, corrected.clone());
        assert_eq!(figure(&facts, "roe_ratio"), 0.4);
        facts[0].filed = date("2026-12-25");
        assert_eq!(figure(&facts, "roe_ratio"), 0.2);
    }

    #[test]
    fn a_company_that_changes_the_name_of_a_number_loses_its_past() {
        let mut facts = quarters("SalesRevenueNet", 5.0);
        facts[0].concept = "us-gaap:Revenues".into();
        assert_eq!(known(&facts).year(REVENUE), 20.0);
        // Both names for one quarter: the first in our list counts, however new the other is.
        facts.push(over("SalesRevenueNet", "2026-07-01", "2026-09-30", 7.0));
        assert_eq!(known(&facts).year(REVENUE), 20.0);
    }

    #[test]
    fn a_year_of_quarters_that_do_not_follow_each_other() {
        let mut facts = quarters("NetIncomeLoss", 5.0);
        facts.remove(1);
        assert!(known(&facts).year(INCOME).is_nan());
    }

    #[test]
    fn a_company_with_quarters_of_twelve_weeks_has_no_year() {
        let facts = [
            over("NetIncomeLoss", "2025-08-31", "2026-08-29", 100.0),
            over("NetIncomeLoss", "2025-08-31", "2025-11-22", 20.0),
            over("NetIncomeLoss", "2026-08-30", "2026-11-21", 25.0),
        ];
        assert_eq!(known(&facts).year(INCOME), 105.0);
        // Its first quarter has 16 weeks.
        let long = [
            over("NetIncomeLoss", "2025-08-31", "2026-08-29", 100.0),
            over("NetIncomeLoss", "2025-08-31", "2025-12-20", 20.0),
            over("NetIncomeLoss", "2026-08-30", "2026-12-19", 25.0),
        ];
        assert_eq!(known(&long).year(INCOME), 105.0);
        assert!(known(&facts[1..]).year(INCOME).is_nan());
    }

    #[test]
    fn a_company_that_stopped_reporting_keeps_its_last_numbers() {
        let mut facts = vec![over("NetIncomeLoss", "2024-11-01", "2025-10-31", 5.0)];
        facts.push(Fact {
            start: None,
            ..over("StockholdersEquity", "2025-10-01", "2025-10-31", 50.0)
        });
        assert!(figure(&facts, "roe_ratio").is_nan());
    }

    #[test]
    fn no_word_about_dividends_read_as_none_when_nothing_else_is_known() {
        let mut facts = quarters("NetIncomeLoss", 5.0);
        assert_eq!(figure(&facts, "payout_ratio"), 0.0);
        facts.extend(quarters("PaymentsOfDividends", 1.0));
        assert_eq!(figure(&facts, "payout_ratio"), 0.2);
        // It pays, but how much in a year isn't known.
        facts.remove(6);
        assert!(figure(&facts, "payout_ratio").is_nan());
        assert!(figure(&[], "payout_ratio").is_nan());
    }

    #[test]
    fn a_debt_that_counts_twice_or_not() {
        let assets = at("Assets", 1000.0);
        let debt = |parts: &[(&str, f64)]| {
            let parts = parts.iter().map(|(name, value)| at(name, *value));
            known(&parts.chain([assets.clone()]).collect::<Vec<_>>()).debt()
        };
        let (later, soon, short) = ("LongTermDebtNoncurrent", "LongTermDebtCurrent", "ShortTermBorrowings");
        assert_eq!(debt(&[(later, 100.0), (soon, 10.0), (short, 5.0)]), 115.0);
        // DebtCurrent has both the others in it.
        assert_eq!(
            debt(&[(later, 100.0), (soon, 10.0), (short, 5.0), ("DebtCurrent", 15.0)]),
            115.0
        );
        assert_eq!(debt(&[(later, 100.0), (short, 5.0), ("DebtCurrent", 15.0)]), 115.0);
        assert_eq!(debt(&[("LongTermDebt", 110.0), (later, 100.0), (short, 5.0)]), 115.0);
        // Nobody says anything, or only short-term debt: that isn't the same as none.
        assert!(debt(&[]).is_nan() && debt(&[(short, 5.0)]).is_nan());
        // A number of an older balance sheet.
        let mut old = at("LongTermDebt", 110.0);
        old.end = date("2026-06-30");
        assert!(known(&[old, assets.clone()]).debt().is_nan());
    }

    #[test]
    fn a_split_that_changes_what_a_company_is_worth_or_how_it_grows() {
        let mut facts = quarters("NetIncomeLoss", 5.0);
        facts.push(shares(30.0));
        for (start, end, earned) in [("2022-01-01", "2022-12-31", 8.0), ("2025-01-01", "2025-12-31", 8.0)] {
            facts.push(Fact {
                unit: "USD/shares".into(),
                ..over("EarningsPerShareDiluted", start, end, earned)
            });
        }
        let split = |day| Split {
            day: date(day),
            shares: 2.0,
        };
        let with = |splits: &[Split], name| figures(&facts, date(ON), 10.0, splits)[name];
        assert_eq!(with(&[], "pe_div30_ratio"), 0.5);
        // After the count was filed, before it, and only after today.
        assert_eq!(with(&[split("2026-12-01")], "pe_div30_ratio"), 1.0);
        assert_eq!(with(&[split("2026-10-01")], "pe_div30_ratio"), 0.5);
        assert_eq!(with(&[split("2026-12-28")], "pe_div30_ratio"), 0.5);
        assert_eq!(with(&[], "eps_growth_3y_ratio"), 0.0);
        // The older year is from before the split, the newer one from after it: it doubled.
        let grown = with(&[split("2024-06-01")], "eps_growth_3y_ratio");
        assert!((grown - (2.0_f64.powf(1.0 / 3.0) - 1.0)).abs() < 1e-12, "{grown}");
    }

    #[test]
    fn a_ratio_to_nothing_or_less_that_looks_like_a_number() {
        let mut facts = quarters("NetIncomeLoss", -5.0);
        facts.push(at("StockholdersEquity", -100.0));
        for name in [
            "roe_ratio",
            "payout_ratio",
            "debt_to_equity_div2_ratio",
            "gross_margin_ratio",
        ] {
            assert!(figure(&facts, name).is_nan(), "{name}");
        }
        let mut nothing = quarters("NetIncomeLoss", 0.0);
        nothing.extend([at("StockholdersEquity", 0.0), shares(100.0)]);
        assert!(figure(&nothing, "pe_div30_ratio").is_nan());
        assert!(figure(&nothing, "pb_div5_ratio").is_nan());
        let mut worthless = quarters("NetCashProvidedByUsedInOperatingActivities", 5.0);
        worthless.extend(quarters("PaymentsToAcquirePropertyPlantAndEquipment", 1.0));
        worthless.push(shares(100.0));
        assert_eq!(figure(&worthless, "fcf_yield_ratio"), 0.016);
        worthless.last_mut().unwrap().value = 0.0;
        assert!(figure(&worthless, "fcf_yield_ratio").is_nan());
    }

    #[test]
    fn a_name_that_is_used_but_never_read() {
        assert!(reads("us-gaap:Assets") && reads(SHARES[0]) && !reads("us-gaap:Goodwill"));
    }
}
