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

/// Companies name the same thing in different ways, and change the name now and then. The first one here comes first.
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
const SHARES: &[&str] = &["dei:EntityCommonStockSharesOutstanding", "CommonStockSharesOutstanding"];
const AVERAGE_SHARES: &[&str] = &["WeightedAverageNumberOfDilutedSharesOutstanding"];
/// What a balance sheet says of debt: all long-term debt, what of it is due later than within a year, and what is due
/// within it. Then all that is due within a year, short-term debt alone, and commercial paper, which is a part of that.
const DEBT: [&[&str]; 6] = [
    &["LongTermDebt"],
    &["LongTermDebtNoncurrent"],
    &["LongTermDebtCurrent"],
    &["DebtCurrent"],
    &["ShortTermBorrowings"],
    &["CommercialPaper"],
];
/// Long-term debt that is due later, and what is due within a year, with what is owed for leases that count as debt. Most
/// companies mean the same by it, but some say both.
const WITH_LEASES: [&[&str]; 2] = [
    &["LongTermDebtAndCapitalLeaseObligations"],
    &["LongTermDebtAndCapitalLeaseObligationsCurrent"],
];
/// All of it in one number, the second with what is owed for leases that count as debt.
const ALL_DEBT: [&[&str]; 2] = [
    &["DebtLongtermAndShorttermCombinedAmount"],
    &["DebtAndCapitalLeaseObligations"],
];
/// Every balance sheet has it.
const ASSETS: &[&str] = &["Assets"];

const READ: [&[&str]; 14] = [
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
    AVERAGE_SHARES,
    ASSETS,
];

fn plain(concept: &str) -> &str {
    concept.strip_prefix("us-gaap:").unwrap_or(concept)
}

/// Whether `figures` looks at such a number. A filing has some thousand others.
pub fn reads(concept: &str) -> bool {
    READ.iter()
        .chain(&DEBT)
        .chain(&WITH_LEASES)
        .chain(&ALL_DEBT)
        .any(|names| names.contains(&plain(concept)))
}

/// A company that reports no more isn't kept at its last numbers for longer than this.
const OLDEST: i64 = 400;
/// How many days a year has. Many companies count in weeks, and then it is 52 or 53 of them.
const YEAR: [i64; 4] = [364, 365, 366, 371];
/// So many days away from the same day of another year does a year of weeks end.
const WEEK: f64 = 7.0;
/// Reports round. Numbers for the same debt that are apart by at most this share of all debt are equal.
const ROUNDED: f64 = 0.01;
/// No growth above this is believed.
const MOST_GROWTH: f64 = 2.0;

type Period = (Option<Date>, Date);

/// A number and the day it was filed.
type Said = (f64, Date);

/// Numbers about time spans, by their first and last day.
type Spans = BTreeMap<(Date, Date), Said>;

/// What was known about one company on a day.
struct Known<'a> {
    /// All that was filed, also what can't be. Only so does `named` see all that there is.
    facts: Vec<&'a Fact>,
    on: Date,
    /// The day of its newest balance sheet. What it has, owes and earns is of this day or of the twelve months until it, so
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
        for fact in self.facts.iter().filter(|fact| fact.can_be()) {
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

    fn spans(&self, names: &[&str], unit: &str) -> Spans {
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
    /// quarters are.
    fn year(&self, names: &[&str]) -> Option<f64> {
        self.months(names).map(|(sum, _)| sum)
    }

    /// The same with the first day of these twelve months.
    fn months(&self, names: &[&str]) -> Option<(f64, Date)> {
        by_name(names, |names| self.months_of(&self.spans(names, "USD")))
    }

    fn months_of(&self, spans: &Spans) -> Option<(f64, Date)> {
        let until = self.day?;
        let mut new = spans.iter().filter(|((_, to), _)| *to == until);
        let sum = |((start, _), (new, _)): (&(Date, Date), &Said)| {
            if is_year(*start, until) {
                return Some((*new, *start));
            }
            let whole = |((from, to), _): &(&(Date, Date), &Said)| is_year(*from, *to) && to.next() == *start;
            let ((first, _), (year, _)) = spans.iter().find(whole)?;
            // The three together are the days after these months of last year. No day is missing or counts twice.
            let same = |((from, to), _): &(&(Date, Date), &Said)| from == first && is_year(to.next(), until);
            let ((_, to), (same, _)) = spans.iter().find(same)?;
            Some((year - same + new, to.next()))
        };
        new.find_map(sum)
    }

    /// The whole years, by their last day.
    fn years(&self, names: &[&str], unit: &str) -> BTreeMap<Date, Said> {
        let spans = self.spans(names, unit).into_iter();
        let whole = spans.filter(|((from, to), _)| is_year(*from, *to));
        whole.map(|((_, end), said)| (end, said)).collect()
    }

    /// All numbers that any report has about these since a day, also those that can't be used.
    fn named(&self, names: &[&str], since: Date) -> impl Iterator<Item = &Fact> {
        let of =
            move |fact: &&Fact| names.contains(&plain(&fact.concept)) && fact.start.max(Some(fact.end)) >= Some(since);
        self.facts.iter().copied().filter(of)
    }

    /// A company that paid none doesn't say so. So its dividends are 0 if it has the cash flow statements of the twelve months
    /// and no report has a number about any in them.
    fn dividends(&self) -> Option<f64> {
        let none = || {
            let (_, first) = self.months(FROM_OPERATIONS)?;
            self.named(DIVIDENDS, first).next().is_none().then_some(0.0)
        };
        self.year(DIVIDENDS).or_else(none)
    }

    /// All that it borrowed. That has three parts: long-term debt that is due later, long-term debt that is due within a
    /// year, and short-term debt. A report names some of them or sums of two.
    ///
    /// The parts come from what is named. A company without short-term debt, or with none due soon, doesn't say so, so what
    /// isn't named counts as none, but long-term debt must be named. Then every number about debt must be what the parts
    /// say. If they don't fit, as where a company uses a name in its own way, the sum of all that it names counts, unless a
    /// part is above it. At last the sums with leases are left out, unless one is below the part that it holds. Otherwise
    /// nobody knows.
    fn debt(&self) -> Option<f64> {
        let day = self.day?;
        // Nothing, if one of them can't be used.
        let said = |names: &[&str]| {
            let usable = |fact: &Fact| fact.can_be() && fact.unit == "USD" && fact.start.is_none() && fact.value >= 0.0;
            let values = |fact: &Fact| (fact.end == day).then_some(fact.value);
            let all_usable = self.named(names, day).all(usable);
            all_usable.then(|| self.named(names, day).filter_map(values).collect::<Vec<_>>())
        };
        let (plain, leases) = (DEBT.map(said), WITH_LEASES.map(said));
        if plain.iter().chain(&leases).any(Option::is_none) {
            return None;
        }
        let (plain, leases) = (
            plain.map(Option::unwrap_or_default),
            leases.map(Option::unwrap_or_default),
        );
        let mut parts = plain.clone();
        parts[1].extend(&leases[0]);
        parts[2].extend(&leases[1]);
        let without_leases = || {
            let parts = Self::of_parts(&plain)?;
            let below = |sum: f64, other: f64| other - sum > ROUNDED * other;
            // Two that differ are as doubtful as one below its part.
            let doubtful = leases.iter().zip(parts).any(|(sums, part)| {
                let others = || sums.iter().chain([&part]);
                sums.iter().any(|sum| others().any(|other| below(*sum, *other)))
            });
            (!doubtful).then_some(parts)
        };
        let whole = || {
            let all = ALL_DEBT
                .map(said)
                .into_iter()
                .find(|all| all.as_ref().is_none_or(|all| !all.is_empty()))??;
            let most = all.iter().copied().fold(0.0, f64::max);
            let near = |value: &f64| most - value <= ROUNDED * most;
            let within = |value: &f64| value - most <= ROUNDED * most;
            (all.iter().all(near) && parts.iter().flatten().all(within)).then_some(most)
        };
        let all = |parts: [f64; 3]| parts.iter().sum();
        Self::of_parts(&parts)
            .map(all)
            .or_else(whole)
            .or_else(|| without_leases().map(all))
    }

    /// The three parts, as the numbers about them in the order of `DEBT` say together: due later, due soon, and short-term.
    fn of_parts(said: &[Vec<f64>; 6]) -> Option<[f64; 3]> {
        let most = |values: &Vec<f64>| values.iter().copied().reduce(f64::max);
        let [long, later, soon, due, short, paper] = said.each_ref().map(most);
        let without = |sum: Option<f64>, part: Option<f64>| Some(sum? - part?);
        let soon = soon.or(without(long, later)).or(without(due, short));
        if soon.is_none() && long.is_some() && due.is_some() {
            // How much of it is in both isn't said.
            return None;
        }
        let soon = soon.unwrap_or(0.0);
        let later = later.or(without(long, Some(soon)))?;
        let short = short.or(without(due, Some(soon))).or(paper).unwrap_or(0.0);
        let paper = paper.unwrap_or(0.0);

        let all = later + soon + short;
        let near = |a: f64, b: f64| (a - b).abs() <= ROUNDED * all;
        let parts = [later + soon, later, soon, soon + short, short, paper];
        let agree = |(of, part): (&Vec<f64>, f64)| of.iter().all(|value| near(*value, part));
        let least = [(later, 0.0), (soon, 0.0), (short, paper)];
        let fits =
            said.iter().zip(parts).all(agree) && least.iter().all(|(part, least)| part >= least || near(*part, *least));
        fits.then_some([later, soon, short])
    }

    /// By how much the newest whole year is above the one so many years before, for each year between.
    fn growth(&self, names: &[&str], unit: &str, between: i32, splits: &[Split]) -> Option<f64> {
        let (newest, _) = self.years(names, unit).pop_last()?;
        if self.day?.days_since(newest) > OLDEST {
            return None;
        }
        let away = |end: Date| (newest.days_since(end) as f64 - 365.25 * f64::from(between)).abs();
        let (now, before) = by_name(names, |names| {
            let years = self.years(names, unit);
            let now = *years.get(&newest)?;
            let (_, before) = years.into_iter().find(|(end, _)| away(*end) <= WEEK)?;
            Some((now, before))
        })?;
        // A report has all its numbers in the shares of the day it was filed.
        let of_today = |(value, filed): Said| Some(value / split(splits, filed, self.on)?);
        let (now, before) = (of_today(now)?, of_today(before)?);
        let grown = (now / before).powf(1.0 / f64::from(between)) - 1.0;
        (before > 0.0 && now > 0.0).then_some(grown.min(MOST_GROWTH))
    }

    /// The newest count of all shares, with its day and that of its filing. Mostly it is on the first page of a filing and
    /// newer than the balance sheet.
    ///
    /// A company with several classes of shares names no count of them all. Then the average until the balance sheet stands
    /// for it, over the shortest time that there is: a quarter, or the year in a 10-K, which has no other.
    fn shares(&self) -> Option<(f64, Date, Date)> {
        let day = self.day?;
        let counts = self.series(SHARES, "shares").into_iter();
        let mut counts = counts.filter(|((start, end), _)| start.is_none() && *end >= day);
        let averages = self.spans(AVERAGE_SHARES, "shares").into_iter();
        let mut averages = averages.filter(|((_, end), _)| *end == day);
        // Both are sorted by their days, so the last is the newest and the shortest.
        let count = counts.next_back().map(|((_, end), said)| (end, said));
        let (end, (count, filed)) = count.or_else(|| Some((day, averages.next_back()?.1)))?;
        (count > 0.0).then_some((count, end, filed))
    }

    /// What all shares cost on the day that is asked for.
    fn worth(&self) -> Option<f64> {
        let (count, end, filed) = self.shares()?;
        // Of a split between the two days nobody says whether it is in the count.
        let sure = !self.splits.iter().any(|of| of.day > end && of.day <= filed);
        let today = split(self.splits, filed, self.on).filter(|_| sure)?;
        Some(self.close? * count * today)
    }

    fn gross_profit(&self) -> Option<f64> {
        let named = self.year(GROSS_PROFIT);
        named.or_else(|| Some(self.year(REVENUE)? - self.year(COST)?))
    }
}

/// Finds numbers that all have one name, because two names can mean slightly different things. Only a company
/// that changed the name in between has none like that, and then each number goes by the name it has. `of` is
/// `None` only if a number isn't there, whatever it says, so that a bad one isn't passed over.
fn by_name<T>(names: &[&str], of: impl Fn(&[&str]) -> Option<T>) -> Option<T> {
    names.chunks(1).find_map(&of).or_else(|| of(names))
}

fn is_year(start: Date, end: Date) -> bool {
    YEAR.contains(&(end.days_since(start) + 1))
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
const FIGURES: [(&str, Figure); 11] = [
    (RETURN_ON_EQUITY, |of| {
        Some(over(of.year(INCOME)?, of.balance(EQUITY)?)?.clamp(-1.0, 1.0))
    }),
    (DEBT_TO_EQUITY, |of| {
        Some((over(of.debt()?, of.balance(EQUITY)?)? / 2.0).clamp(-3.0, 3.0))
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
        Some(over(of.year(FROM_OPERATIONS)? - of.year(INVESTED)?, of.worth()?)?.clamp(-0.5, 0.5))
    }),
    (REVENUE_GROWTH, |of| of.growth(REVENUE, "USD", 3, &[])),
    (EARNINGS_GROWTH, |of| of.growth(PER_SHARE, "USD/shares", 3, of.splits)),
    (INVESTMENT_GROWTH, |of| of.growth(INVESTED, "USD", 5, &[])),
    (PAYOUT, |of| {
        Some(over(of.dividends()?, of.year(INCOME)?)?.clamp(0.0, 2.0))
    }),
];

/// The company inputs of a stock on a day that `FIGURES` has. What can't be computed is NaN. A fact counts from the day of its filing on, unless
/// it can't be. `close` is the price at the end of the day, for one share as it was that day.
pub fn figures(facts: &[Fact], on: Date, close: f64, splits: &[Split]) -> BTreeMap<&'static str, f64> {
    let mut known = Known {
        facts: facts.iter().filter(|fact| fact.filed <= on).collect(),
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

    /// Of shares, filed at the end of October.
    fn count(concept: &str, start: Option<&str>, end: &str, value: f64) -> Fact {
        Fact {
            concept: concept.into(),
            unit: "shares".into(),
            start: start.map(date),
            end: date(end),
            filed: date("2026-10-30"),
            ..at("", value)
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

    const CAPEX: &str = "PaymentsToAcquirePropertyPlantAndEquipment";

    /// A company of which everything is known.
    fn whole() -> Vec<Fact> {
        let mut facts: Vec<Fact> = [
            ("NetIncomeLoss", 20.0),
            ("Revenues", 100.0),
            ("CostOfRevenue", 60.0),
            (FROM_OPERATIONS[0], 30.0),
            (CAPEX, 10.0),
            (DIVIDENDS[0], 4.0),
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
            count(SHARES[0], None, "2026-09-30", 100.0),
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
            (DEBT_TO_EQUITY, 0.25),
            (GROSS_MARGIN, 0.4),
            (CURRENT_RATIO, 0.5),
            (PRICE_TO_EARNINGS, 50.0 / 30.0),
            (PRICE_TO_BOOK, 2.0),
            (FREE_CASH_YIELD, 0.02),
            (REVENUE_GROWTH, 2.0_f64.powf(1.0 / 3.0) - 1.0),
            (EARNINGS_GROWTH, 2.0_f64.powf(1.0 / 3.0) - 1.0),
            (INVESTMENT_GROWTH, 2.0_f64.powf(1.0 / 5.0) - 1.0),
            (PAYOUT, 0.2),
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
        // Growth too: the first name has only the newer year.
        let mut facts = without("Revenues");
        for (concept, end, value) in [
            (REVENUE[1], "2025", 70.0),
            (REVENUE[2], "2025", 60.0),
            (REVENUE[2], "2022", 60.0),
        ] {
            facts.push(over(concept, &format!("{end}-01-01"), &format!("{end}-12-31"), value));
        }
        assert_eq!(figure(&facts, REVENUE_GROWTH), 0.0);
        // It has both, and one of them is nothing: that is no reason to take another.
        facts.iter_mut().rev().nth(1).unwrap().value = 0.0;
        assert!(figure(&facts, REVENUE_GROWTH).is_nan());
        facts.iter_mut().rev().nth(1).unwrap().value = 60.0;
        // A name that lacks the newest year doesn't tell of an older one.
        facts.extend(
            [("2024", 90.0), ("2021", 30.0)]
                .map(|(year, value)| over(REVENUE[0], &format!("{year}-01-01"), &format!("{year}-12-31"), value)),
        );
        assert_eq!(figure(&facts, REVENUE_GROWTH), 0.0);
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
    fn a_split_that_changes_how_a_company_grows_or_takes_its_growth_away() {
        let mut facts = whole();
        facts.push(Fact {
            unit: "USD/shares".into(),
            ..over("EarningsPerShareDiluted", "2020-01-01", "2020-12-31", 1.0)
        });
        let grown = |day, shares| {
            let day = date(day);
            figures(&facts, date(ON), 10.0, &[Split { day, shares }])[EARNINGS_GROWTH]
        };
        let years = |times: f64| times.powf(1.0 / 3.0) - 1.0;
        // The older year is from before the split, the newer one from after it: it earns four times as much.
        assert!((grown("2024-06-01", 2.0) - years(4.0)).abs() < 1e-12);
        // Both are from before it, both from after it, and it is still to come.
        for day in ["2026-12-01", "2021-06-01", "2026-12-28"] {
            assert!((grown(day, 2.0) - years(2.0)).abs() < 1e-12, "{day}");
        }
        // One that can't be takes the growth away only if one of the two years needs it.
        for shares in [0.0, -2.0, f64::NAN, f64::INFINITY] {
            assert!(grown("2024-06-01", shares).is_nan(), "{shares}");
            assert!((grown("2021-06-01", shares) - years(2.0)).abs() < 1e-12, "{shares}");
        }
    }

    #[test]
    fn a_share_count_of_an_old_day_or_of_a_longer_time_than_needed() {
        let mut facts = without(SHARES[0]);
        let book = |facts: &[Fact]| figure(facts, PRICE_TO_BOOK);
        // Of an older balance sheet, and an average until then.
        facts.push(count(SHARES[1], None, "2026-06-30", 10.0));
        facts.push(count(AVERAGE_SHARES[0], Some("2026-04-01"), "2026-06-30", 10.0));
        assert!(book(&facts).is_nan());
        // The average of the quarter goes before the longer one.
        facts.push(count(AVERAGE_SHARES[0], Some("2026-07-01"), "2026-09-30", 125.0));
        facts.push(count(AVERAGE_SHARES[0], Some("2026-01-01"), "2026-09-30", 140.0));
        assert_eq!(book(&facts), 2.5);
        // Any count goes before it, and the newest first, whatever its name.
        facts.push(count(SHARES[1], None, "2026-09-30", 75.0));
        assert_eq!(book(&facts), 1.5);
        for (name, day, value) in [(SHARES[0], "2026-10-20", 50.0), (SHARES[1], "2026-10-21", 25.0)] {
            facts.push(count(name, None, day, value));
            assert_eq!(book(&facts), value / 50.0);
        }
        facts.push(count(SHARES[1], None, "2026-10-22", 0.0));
        assert!(book(&facts).is_nan());
    }

    #[test]
    fn a_price_or_a_split_that_changes_what_the_shares_cost_in_a_wrong_way() {
        let priced = [PRICE_TO_EARNINGS, PRICE_TO_BOOK, FREE_CASH_YIELD];
        for close in [0.0, -10.0, f64::NAN, f64::INFINITY] {
            for (name, figure) in figures(&whole(), date(ON), close, &[]) {
                assert_eq!(figure.is_nan(), priced.contains(&name), "{close} {name}");
            }
        }
        let book = |day, shares| {
            let day = date(day);
            figures(&whole(), date(ON), 10.0, &[Split { day, shares }])[PRICE_TO_BOOK]
        };
        // After the filing, on the day of the count, and still to come.
        assert_eq!(book("2026-12-01", 1.25), 2.5);
        assert_eq!(book("2026-09-30", 1.25), 2.0);
        assert_eq!(book("2026-12-28", 1.25), 2.0);
        // Between the count and its filing nobody knows.
        assert!(book("2026-10-01", 1.25).is_nan() && book("2026-10-30", 1.25).is_nan());
        assert!(book("2026-12-01", 0.0).is_nan() && book("2026-12-01", f64::NAN).is_nan());
    }

    #[test]
    fn dividends_that_nobody_knows_look_like_none() {
        // The last whole year, the months of it that this year has too, and those.
        let ends = ["2025-12-31", "2025-09-30", "2026-09-30"].map(date);
        for named in 0..8 {
            let mut facts = whole();
            facts.retain(|fact| {
                let i = ends.iter().position(|end| *end == fact.end);
                plain(&fact.concept) != DIVIDENDS[0] || i.is_some_and(|i| named >> i & 1 == 1)
            });
            // The months of last year are before the twelve that count, so alone they say nothing about those.
            let expected = match named {
                0b000 | 0b010 => Some(0.0),
                0b111 => Some(0.2),
                _ => None,
            };
            let payout = figure(&facts, PAYOUT);
            assert_eq!((!payout.is_nan()).then_some(payout), expected, "{named:03b}");
            if expected != Some(0.0) {
                continue;
            }
            // One paid on the first of the twelve months, also if its number is of no use.
            for change in [
                |_: &mut Fact| (),
                |of: &mut Fact| of.unit = "EUR".into(),
                |of: &mut Fact| of.value = f64::NAN,
                |of: &mut Fact| of.start = Some(date("2025-12-31")),
                |of: &mut Fact| (of.start, of.end) = (Some(of.end), date("2025-07-01")),
                |of: &mut Fact| of.end = date("2030-01-01"),
            ] {
                let mut of = over(DIVIDENDS[1], "2025-07-01", "2025-10-01", 1.0);
                change(&mut of);
                let some: Vec<Fact> = facts.iter().cloned().chain([of]).collect();
                assert!(figure(&some, PAYOUT).is_nan());
            }
            // Without the cash flow statements nobody knows.
            facts.retain(|fact| plain(&fact.concept) != FROM_OPERATIONS[0]);
            assert!(figure(&facts, PAYOUT).is_nan());
        }
    }

    #[test]
    fn a_debt_that_counts_twice_or_not() {
        // It has 100 that is due later, 10 of its long-term debt that is due soon, and 5 of short-term debt, 3 of them paper.
        const ALL: [f64; 6] = [110.0, 100.0, 10.0, 15.0, 5.0, 3.0];
        let debt = |values: [Option<f64>; 6]| {
            let mut facts = without(DEBT[0][0]);
            let named = DEBT
                .iter()
                .zip(values)
                .filter_map(|(names, value)| Some(at(names[0], value?)));
            facts.extend(named);
            let ratio = figure(&facts, DEBT_TO_EQUITY);
            (!ratio.is_nan()).then_some((ratio * 200.0).round())
        };
        for named in 0..64 {
            let has = |i: usize| named >> i & 1 == 1;
            let (long, later, soon, due, short, paper) = (has(0), has(1), has(2), has(3), has(4), has(5));
            // Only if nothing else tells them does what isn't named count as none.
            let short_term = match (due || short, paper) {
                (true, _) => 5.0,
                (false, true) => 3.0,
                (false, false) => 0.0,
            };
            let expected = match (long, later) {
                (false, false) => None,
                (true, false) if due && !soon && !short => None,
                (false, true) if !due && !soon => Some(100.0 + short_term),
                _ => Some(110.0 + short_term),
            };
            let values = std::array::from_fn(|i| has(i).then_some(ALL[i]));
            assert_eq!(debt(values), expected, "{values:?}");
        }
        let some = |values: [f64; 6]| debt(values.map(|value| (!value.is_nan()).then_some(value)));
        const NO: f64 = f64::NAN;
        for contradiction in [
            [NO, 100.0, 10.0, 8.0, NO, NO],
            [NO, 100.0, NO, 5.0, 10.0, NO],
            [NO, 100.0, NO, 5.0, NO, 10.0],
            [NO, 100.0, NO, NO, 5.0, 8.0],
            [NO, 100.0, 10.0, 25.0, 5.0, NO],
            [90.0, 100.0, NO, NO, NO, NO],
            [110.0, 100.0, NO, 5.0, NO, NO],
            [110.0, 100.0, NO, 12.0, NO, 5.0],
            [110.0, 100.0, 20.0, NO, NO, NO],
            [9.0, NO, 15.0, NO, NO, NO],
            [9.0, NO, NO, 15.0, 0.0, NO],
            [NO, -100.0, NO, NO, NO, NO],
            [1000.0, NO, NO, NO, -5.0, NO],
        ] {
            assert_eq!(some(contradiction), None, "{contradiction:?}");
        }
        assert_eq!(some([110.0, 100.0, 9.9, NO, NO, NO]), Some(110.0), "a rounded number");
        // Three reports of one number, the first and the last too far apart, in whatever order.
        for values in [[100.0, 101.0, 102.0], [101.0, 100.0, 102.0], [102.0, 101.0, 100.0]] {
            let facts = without(DEBT[0][0]).into_iter();
            let facts: Vec<Fact> = facts.chain(values.map(|value| at(DEBT[0][0], value))).collect();
            assert!(figure(&facts, DEBT_TO_EQUITY).is_nan(), "{values:?}");
        }
        // Paper that is said to be none and also 10.
        for paper in [[0.0, 10.0], [10.0, 0.0]] {
            let papers = paper.map(|value| at("CommercialPaper", value));
            let facts: Vec<Fact> = whole().into_iter().chain(papers).collect();
            assert!(figure(&facts, DEBT_TO_EQUITY).is_nan(), "{paper:?}");
        }
        // What a later day says is another debt.
        let later = Fact {
            end: date(ON),
            filed: date(ON),
            ..at(DEBT[0][0], 999.0)
        };
        let papers = [at("ShortTermBorrowings", 20.0), at("CommercialPaper", 10.0)];
        let facts: Vec<Fact> = whole().into_iter().chain(papers).chain([later]).collect();
        assert!(!figure(&facts, DEBT_TO_EQUITY).is_nan());
        // Beside a number that can't be used or says something else, one that can isn't sure either.
        for names in DEBT.iter().chain(&WITH_LEASES) {
            for name in *names {
                let foreign = Fact {
                    unit: "EUR".into(),
                    ..at(name, 1.0)
                };
                let span = Fact {
                    start: Some(date("2025-10-01")),
                    ..at(name, 1.0)
                };
                // The last says something else than the number before it.
                for of in [foreign, span, at(name, f64::NAN), at(name, 999.0)] {
                    let facts: Vec<Fact> = whole().into_iter().chain([at(name, 1.0), of]).collect();
                    assert!(figure(&facts, DEBT_TO_EQUITY).is_nan(), "{name}");
                }
            }
        }
    }

    #[test]
    fn a_debt_that_a_report_sums_up_is_unknown_or_below_its_parts() {
        let [all, leases] = ALL_DEBT.map(|names| names[0]);
        let [later_leases, soon_leases] = WITH_LEASES.map(|names| names[0]);
        let debt = |named: &[(&str, f64)]| {
            let mut facts = without(DEBT[0][0]);
            facts.extend(named.iter().map(|(name, value)| at(name, *value)));
            let ratio = figure(&facts, DEBT_TO_EQUITY);
            (!ratio.is_nan()).then_some((ratio * 200.0).round())
        };
        // This company calls only the part that is due later its long-term debt.
        let (long, later, soon) = (("LongTermDebt", 100.0), (DEBT[1][0], 100.0), (DEBT[2][0], 10.0));
        for (named, expected) in [
            (&[(all, 110.0)][..], Some(110.0)),
            (&[(leases, 120.0)], Some(120.0)),
            (&[(leases, 120.0), (all, 110.0)], Some(110.0)),
            (&[long, later, soon, (all, 110.0)], Some(110.0)),
            (&[later, soon, (all, 300.0)], Some(110.0)),
            (&[long, later, soon, (all, 90.0)], None),
            (&[long, later, soon], None),
            (&[(all, 110.0), (all, 120.0)], None),
            // A sum that can't be used leaves the parts as they are, and no other sum takes its place.
            (&[(all, -1.0), later, soon], Some(110.0)),
            (&[(all, -1.0), (leases, 120.0)], None),
            // Sums with leases, 15 and 3 of them, beside the parts alone. A company may also say with them all that is long-term.
            (&[later, soon, (later_leases, 115.0), (soon_leases, 13.0)], Some(110.0)),
            (&[later, soon, (later_leases, 110.0)], Some(110.0)),
            (&[long, (later_leases, 130.0)], Some(100.0)),
            (&[later, soon, (later_leases, 90.0)], None),
            (&[later, soon, (soon_leases, 8.0)], None),
            (&[later, soon, (later_leases, -1.0)], None),
            // Here the parts that they are below follow from other numbers.
            (&[("LongTermDebt", 110.0), later, (soon_leases, 5.0)], None),
            (&[("LongTermDebt", 110.0), soon, (later_leases, 90.0)], None),
            (
                &[
                    later,
                    ("DebtCurrent", 15.0),
                    ("ShortTermBorrowings", 5.0),
                    (soon_leases, 8.0),
                ],
                None,
            ),
            (&[("LongTermDebt", 110.0), later, (soon_leases, 13.0)], Some(110.0)),
            (&[later, soon, (later_leases, 130.0), (all, 140.0)], Some(140.0)),
        ] {
            assert_eq!(debt(named), expected, "{named:?}");
        }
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
        assert!(figure(&less, RETURN_ON_EQUITY).is_nan() && figure(&less, DEBT_TO_EQUITY).is_nan());
        assert!(figure(&of("Revenues", 0.0), GROSS_MARGIN).is_nan());
        assert!(figure(&of("NetIncomeLoss", 0.0), PRICE_TO_EARNINGS).is_nan());
        assert!(figure(&of("StockholdersEquity", 0.0), PRICE_TO_BOOK).is_nan());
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
    fn a_number_that_a_figure_needs_is_not_read() {
        let mut read = whole();
        read.retain(|fact| reads(&fact.concept));
        assert_eq!(
            figures(&read, date(ON), 10.0, &[]),
            figures(&whole(), date(ON), 10.0, &[])
        );
        assert!(!reads("us-gaap:Goodwill"));
    }
}
