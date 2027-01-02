//! From what is known before a session to the orders of the day.

use std::collections::BTreeSet;

use crate::{
    Fault,
    broker::Account,
    calendar::Date,
    features::Bar,
    hard_risk::Limits,
    lineup::{Known, lineup},
    opening::{Notes, Position, opening},
    orders::{ByName, Inputs, ROUNDING, Refused, floor, is_price, plan, price},
    portfolio::{DUST, Day},
    risk::Risk,
    session::Session,
    settings::{Recipe, Settings},
    small_order::{LeftOut, Small, small_order},
    trading_day::Waiting,
};

/// No ticker has brackets.
const CASH: &str = "(cash)";
/// So many days without a lower price make the lowest one a support.
const SUPPORT_DAYS: usize = 20;

/// What is known before the session.
pub struct Before<'a> {
    pub day: Date,
    pub account: &'a Account,
    pub positions: &'a ByName<Position>,
    pub notes: Option<&'a Notes>,
    /// What the model says at the end of the day before.
    pub session: &'a Session,
    /// Until the session before, in shares of the day itself. The reader of ne-data's prices has refused what can't be a price. A missing one is NaN.
    pub bars: &'a [Bar],
    /// Whether somebody knows what splits on the day. If not, a split looks like a fall, so no name is sold because it fell.
    pub splits_known: bool,
    /// Dollars traded in a day, over the last 20 days.
    pub volumes: &'a ByName<f64>,
}

/// What the operator has set.
pub struct Rules {
    pub book: Settings,
    /// The most money that the book uses.
    pub money: f64,
    pub recipe: Recipe,
    pub hard_risk: Limits,
    pub max_order: f64,
    pub max_session: f64,
    /// A name that fell by this share since the close is sold whole.
    pub gap: f64,
    /// The one small order of a quiet day is worth at least this much.
    pub least_small: f64,
}

/// The day's book. Its orders need prices of more names than those held.
pub struct Morning {
    /// To be written down before any order goes.
    pub notes: Notes,
    /// No book fitted the limits, so it is the one held, less what must go.
    pub fallback: bool,
    /// Without a close or a volume of the session before, or without a mean volume. They may be sold, but not bought, and somebody must look
    /// why.
    pub unknown: BTreeSet<String>,
    wanted: Inputs,
    left_out: LeftOut,
    support: ByName<f64>,
}

impl Morning {
    pub fn new(of: &Before, rules: &Rules) -> Result<Self, Fault> {
        let (set, recipe) = (&rules.book, &rules.recipe);
        let alphas: ByName<f64> = by_name(&of.session.tickers, &of.session.alpha);
        let limits = &rules.hard_risk;
        let mut open = opening(of.day, of.account, of.positions, of.notes, limits, &alphas, rules.money)?;
        open.held.insert(CASH.into(), open.cash);
        let forced: BTreeSet<String> = open.risk.forced.into_keys().collect();
        let last = of.bars.iter().map(|bar| bar.day.as_str()).max().unwrap_or_default();
        let end = Date::parse(last)?;
        let mut next = end.next();
        while !next.is_trading_day()? {
            next = next.next();
        }
        if !end.is_trading_day()? || next != of.day {
            return Err(Fault::Input("the prices don't end with the session before".into()));
        }
        let closes = of.bars.iter().filter(|bar| bar.day == last);
        let closes: ByName<f64> = closes.map(|bar| (bar.ticker.clone(), bar.close)).collect();
        let closed = |name: &String| price(&closes, name).is_some();
        if !closed(&recipe.benchmark) {
            return Err(Fault::Input(
                "the benchmark has no price at the end of the session before".into(),
            ));
        }
        let mut names = lineup(&Known {
            day: last,
            session: of.session,
            held: &open.held,
            ages: &open.ages,
            min_hold: set.min_hold_days,
            forced: &forced,
            volumes: of.volumes,
            bars: of.bars,
            benchmark: &recipe.benchmark,
            cash: CASH,
        })?;
        // Nobody can tell whether such a name fell over night, or how much of it can be traded.
        let counted = of.bars.iter().filter(|bar| bar.day == last && !bar.volume.is_nan());
        let counted: BTreeSet<&String> = counted.map(|bar| &bar.ticker).collect();
        let volume = |name: &String| counted.contains(name) && price(of.volumes, name).is_some();
        let mut unknown = BTreeSet::new();
        for (name, stock) in names.names.iter().zip(&mut names.stocks) {
            if name != CASH && *name != recipe.benchmark && !(closed(name) && volume(name)) {
                stock.eligible = false;
                // Without this, a known volume would hold back a sale.
                stock.volume = None;
                unknown.insert(name.clone());
            }
        }
        let mut book = Day {
            stocks: &names.stocks,
            settings: set,
            cost: recipe.cost,
            notional: open.money,
            buying: open.risk.buy_multiplier,
        }
        .build(&Risk::new(&names.returns)?)?;

        // The last steps to a book hand out what others leave, also to them.
        let mut left = 0.0;
        for ((name, stock), weight) in names.names.iter().zip(&names.stocks).zip(&mut book.weights) {
            if name == CASH {
                *weight += left;
            } else if unknown.contains(name) {
                left += (*weight - stock.held).max(0.0);
                *weight = weight.min(stock.held);
            }
        }
        // If the holdings are worth more than the book may be, each goes to its weight, and their shares tell that: the
        // weights held are of what they are worth together. The plan rounds each name by itself.
        let worth = |of: &Position| of.shares as f64 * of.price;
        let rounding = ROUNDING * of.positions.len() as f64;
        let fits = of.positions.values().map(worth).sum::<f64>() <= open.money + rounding;
        let changes = names.names.iter().zip(&names.stocks).zip(&book.weights);
        let kept = changes.filter(|((_, stock), weight)| fits && (*weight - stock.held).abs() < DUST);
        let kept = kept.map(|((name, _), _)| name.clone()).collect();
        let mut weights: ByName<f64> = by_name(&names.names, &book.weights);
        let cash = weights.remove(CASH).unwrap_or_default();
        // It stands for the market in the model. Nobody trades it.
        weights.remove(&recipe.benchmark);
        let steps = by_name(&names.names, &book.left_out).into_iter();
        let eligible = names
            .names
            .iter()
            .zip(&names.stocks)
            .filter(|(_, stock)| stock.eligible);
        Ok(Self {
            notes: open.notes,
            fallback: book.fallback,
            unknown,
            left_out: LeftOut {
                steps: steps.filter(|(_, step)| *step != 0.0).collect(),
                cash,
                largest: set.max_position_pct.unwrap_or(1.0),
                eligible: eligible.map(|(name, _)| name.clone()).collect(),
                forecasts: alphas,
                buy_multiplier: open.risk.buy_multiplier,
                band: set.rebalance_band_pct.unwrap_or_default(),
                band_least: rules.least_small,
            },
            wanted: Inputs {
                money: open.money,
                weights,
                held: of
                    .positions
                    .iter()
                    .map(|(name, of)| (name.clone(), of.shares))
                    .collect(),
                prices: of.positions.iter().map(|(name, of)| (name.clone(), of.price)).collect(),
                ours: BTreeSet::new(),
                kept,
                band: set.rebalance_band_pct.unwrap_or_default() * open.money,
                cash_kept: set.cash_sleeve_pct,
                max_order: rules.max_order,
                max_session: rules.max_session,
                forced,
                no_buys: open.risk.circuit_breaker,
                // Without them there is no gap stop.
                closes: if of.splits_known { closes } else { ByName::new() },
                live: None,
                gap: rules.gap,
            },
            support: support(of.bars),
        })
    }

    /// The names that need a price now, beside those held.
    pub fn unpriced(&self) -> BTreeSet<String> {
        let weights = self.wanted.weights.iter().filter(|(_, weight)| **weight > 0.0);
        let names = weights.map(|(name, _)| name).chain(self.left_out.steps.keys());
        names
            .filter(|name| !self.wanted.held.contains_key(*name))
            .cloned()
            .collect()
    }

    /// The price of each holding at which it is sold whole during the day, as it would have been at the start.
    pub fn floors(&self) -> ByName<f64> {
        let held = self.wanted.held.keys();
        let closes = held.filter_map(|name| Some((name.clone(), price(&self.wanted.closes, name)?)));
        closes
            .map(|(name, close)| (name, floor(close, self.wanted.gap)))
            .collect()
    }

    /// `prices` of the names that had none. Those held keep the price that the book was made with.
    /// Names in `without` keep their shares and leave any money for new shares in cash.
    pub fn orders(&self, prices: &ByName<f64>, without: &BTreeSet<String>) -> Result<Vec<Waiting>, Fault> {
        let mut wanted = self.wanted.clone();
        let mut left = self.left_out.clone();
        for name in without {
            left.steps.remove(name);
            // A holding still takes up room in the book. Neither a gap nor hard risk may sell it.
            if wanted.held.contains_key(name) {
                wanted.kept.insert(name.clone());
                wanted.forced.remove(name);
                wanted.closes.remove(name);
            } else {
                wanted.weights.remove(name);
            }
        }
        for (name, price) in prices {
            wanted.prices.entry(name.clone()).or_insert(*price);
        }
        if let Some(name) = self
            .unpriced()
            .into_iter()
            .find(|name| !without.contains(name) && price(&wanted.prices, name).is_none())
        {
            return Err(Refused::NoPrice(name).into());
        }
        let plan = match small_order(&wanted, &left)? {
            Small::Taken(plan) => plan,
            Small::NotNeeded | Small::Nothing => plan(&wanted)?,
        };
        let orders = plan.orders.into_iter().enumerate().map(|(i, order)| {
            let sized =
                price(&wanted.prices, &order.name).ok_or_else(|| Fault::Input("an order has no price".into()))?;
            Ok(Waiting {
                sized,
                support: self.support.get(&order.name).copied(),
                at_once: i < plan.at_once,
                order,
            })
        });
        orders.collect()
    }
}

fn by_name(names: &[String], of: &[f64]) -> ByName<f64> {
    names.iter().cloned().zip(of.iter().copied()).collect()
}

/// The lowest price of each name's last days, if it has so many.
fn support(bars: &[Bar]) -> ByName<f64> {
    let mut lows: ByName<Vec<(&str, f64)>> = ByName::new();
    for bar in bars {
        lows.entry(bar.ticker.clone()).or_default().push((&bar.day, bar.low));
    }
    let lowest = |(name, mut lows): (String, Vec<(&str, f64)>)| {
        lows.sort_by(|a, b| b.0.cmp(a.0));
        let last = lows.get(..SUPPORT_DAYS)?;
        // One low that nobody knows may be the lowest.
        let known = last.iter().all(|(_, low)| is_price(*low));
        known.then(|| (name, last.iter().map(|(_, low)| *low).fold(f64::INFINITY, f64::min)))
    };
    lows.into_iter().filter_map(lowest).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{hard_risk, orders::Side, settings};

    pub(crate) const SETTINGS: &str = "portfolio: {risk_aversion: 1.0, cash_sleeve_pct: 0.1, \
        min_position_pct: 0.0, max_position_pct: 0.5, max_pct_adv: null, max_daily_turnover: null, \
        sigma_horizon_days: 1, conviction_budget_gate_enabled: false, conviction_ir_floor: 0.1, \
        conviction_ir_full: 0.2, conviction_budget_min_multiple: 0.5, conviction_gate_min_names: 2, \
        min_hold_days: null, exit_rank_buffer: null, rebalance_band_pct: BAND, aim_adjustment_rate: 1.0, \
        negative_alpha_exit_below: null, covariance_shrinkage: ledoit_wolf, vol_target_annual: null, \
        alpha_uncertainty_penalty: 0.0, ineligible_held_exit: discretionary, position_loss_floor_pct: -0.5, \
        hard_risk_reentry_lockout_sessions: 1, drawdown_circuit_breaker_at: null, drawdown_half_size_at: null, \
        drawdown_quarter_size_at: null, drawdown_forced_exits_at_half: null, \
        drawdown_forced_exits_at_quarter: null}";
    pub(crate) const RECIPE: &str = "spec: {benchmark: FUND, cost_model: {name: flat_bps_v0, \
        params: {half_spread_bps: 1.0, commission_bps: 1.0, slippage_bps: 1.0}}}";

    /// March has a session on each of these days. Each name costs 10 at the end of the last one.
    pub(crate) fn bars() -> Vec<Bar> {
        let names = ["AAA", "BBB", "CCC", "FUND"].into_iter().enumerate();
        let bar = |(i, name): (usize, &str), on: usize| {
            let close = 10.0 + ((i * 5 + on * 7) % 11) as f64 * 0.01 * (30 - on) as f64 / 30.0;
            Bar {
                day: format!("2026-{:02}-{:02}", 2 + on / 28, on % 28 + 1),
                ticker: name.into(),
                high: close,
                low: if on == 10 { 9.0 } else { close },
                close: if on == 30 { 10.0 } else { close },
                volume: 1.0,
            }
        };
        names.flat_map(|of| (0..=30).map(move |on| bar(of, on))).collect()
    }

    /// The orders of 2026-03-04, with 500 in cash and 50 shares of AAA that cost `price` now. AAA and BBB have the best
    /// forecasts.
    fn orders(band: &str, price: f64, bars: &[Bar]) -> Result<Vec<Waiting>, Fault> {
        let morning = morning(&SETTINGS.replace("BAND", band), 1000.0, price, bars)?;
        assert_eq!(morning.unpriced(), ["BBB".to_owned()].into());
        assert!(matches!(
            morning.orders(&ByName::new(), &BTreeSet::new()),
            Err(Fault::Refused(Refused::NoPrice(name))) if name == "BBB"
        ));
        // Another price of a name held doesn't count, or its order wouldn't fit the book.
        morning.orders(
            &[("AAA".to_owned(), 1.0), ("BBB".to_owned(), 10.0)].into(),
            &BTreeSet::new(),
        )
    }

    fn morning(yaml: &str, money: f64, price: f64, bars: &[Bar]) -> Result<Morning, Fault> {
        morning_if(true, yaml, money, price, bars)
    }

    fn morning_if(splits_known: bool, yaml: &str, money: f64, price: f64, bars: &[Bar]) -> Result<Morning, Fault> {
        let position = Position {
            shares: 50,
            cost: 10.0,
            price,
        };
        let last = bars.iter().filter(|bar| bar.day == "2026-03-03");
        // One that is missing in a bar isn't seen here.
        let volume = |bar: &Bar| if bar.volume.is_nan() { 1.0 } else { bar.volume };
        let volumes = last.map(|bar| (bar.ticker.clone(), volume(bar))).collect();
        Morning::new(
            &Before {
                day: Date::parse("2026-03-04")?,
                account: &Account {
                    id: "PAPER".into(),
                    cash: 500.0,
                    worth: 500.0 + 50.0 * price,
                },
                positions: &[("AAA".to_owned(), position)].into(),
                notes: None,
                session: &Session {
                    tickers: ["AAA", "BBB", "CCC"].map(str::to_owned).into(),
                    alpha: vec![0.3, 0.2, 0.0],
                    spread: None,
                    eligible: vec![true; 3],
                    stance_cap: vec![1.0; 3],
                },
                bars,
                splits_known,
                volumes: &volumes,
            },
            &Rules {
                book: settings::settings(yaml)?,
                money,
                recipe: settings::recipe(RECIPE)?,
                hard_risk: hard_risk::limits(yaml)?,
                max_order: 1e6,
                max_session: 1e6,
                gap: 0.15,
                least_small: 20.0,
            },
        )
    }

    fn said(orders: &[Waiting]) -> Vec<(&str, Side, u64, bool)> {
        let said = |of: &'_ Waiting| (of.order.side, of.order.shares, of.at_once);
        let names = orders.iter().map(|of| of.order.name.as_str());
        names
            .zip(orders.iter().map(said))
            .map(|(name, (side, shares, now))| (name, side, shares, now))
            .collect()
    }

    #[test]
    fn a_day_without_an_order_or_a_fall_that_waits() -> Result<(), Fault> {
        let bars = bars();
        let day = orders("null", 10.0, &bars)?;
        assert_eq!(said(&day), [("BBB", Side::Buy, 40, false)]);
        // Three weeks ago it was at 9, which is more than 20 sessions before.
        assert!(day[0].sized == 10.0 && day[0].support.is_some_and(|support| support > 9.9));
        // Everything is too small for a trade, so the largest step goes after all.
        let quiet = orders("0.95", 10.0, &bars)?;
        assert_eq!(said(&quiet), said(&day));
        // It lost a fifth over night.
        let fell = orders("null", 8.0, &bars)?;
        assert_eq!(said(&fell)[0], ("AAA", Side::Sell, 50, true));
        assert!(fell[1..].iter().all(|of| !of.at_once));
        // Unless it may only have split.
        let day = morning_if(false, &SETTINGS.replace("BAND", "null"), 1000.0, 8.0, &bars)?;
        let prices = day.unpriced().into_iter().map(|name| (name, 10.0)).collect();
        assert!(day.orders(&prices, &BTreeSet::new())?.iter().all(|of| !of.at_once));
        Ok(())
    }

    #[test]
    fn a_quiet_day_trades_a_holding_without_a_price() -> Result<(), Fault> {
        let day = morning(&SETTINGS.replace("BAND", "0.95"), 1000.0, 9.0, &bars())?;
        let without = ["AAA".to_owned(), "BBB".to_owned()].into();
        assert!(day.left_out.steps.contains_key("AAA"));
        assert!(day.orders(&ByName::new(), &without)?.is_empty());
        Ok(())
    }

    #[test]
    fn prices_of_the_session_itself_or_old_ones_make_its_book() {
        let mut later = bars();
        later[30].day = "2026-03-04".into();
        let mut old = bars();
        old.retain(|bar| bar.day != "2026-03-03");
        let mut no_benchmark = bars();
        no_benchmark.retain(|bar| bar.ticker != "FUND" || bar.day != "2026-03-03");
        for bars in [later, old, no_benchmark] {
            assert!(orders("null", 10.0, &bars).is_err());
        }
    }

    #[test]
    fn a_name_is_bought_that_may_have_fallen_or_without_a_known_volume() -> Result<(), Fault> {
        let yaml = SETTINGS.replace("BAND", "null");
        let spoil: [fn(&mut Bar); 3] = [
            |bar| bar.close = f64::NAN,
            |bar| bar.volume = f64::NAN,
            |bar| bar.volume = 0.0,
        ];
        for spoil in spoil {
            let mut some = bars();
            let last = some.iter_mut().filter(|bar| bar.day == "2026-03-03");
            last.filter(|bar| bar.ticker != "FUND").for_each(spoil);
            let day = morning(&yaml, 1000.0, 10.0, &some)?;
            assert_eq!(day.unknown, ["AAA", "BBB", "CCC"].map(str::to_owned).into());
            let sales = |of: &Waiting| of.order.side == Side::Sell;
            assert!(day.orders(&ByName::new(), &BTreeSet::new())?.iter().all(sales));
        }
        Ok(())
    }

    #[test]
    fn a_name_without_a_known_close_can_not_be_sold() -> Result<(), Fault> {
        // It weighs more than half of the book, and hardly any of it is traded.
        let yaml = SETTINGS
            .replace("BAND", "null")
            .replace("max_pct_adv: null", "max_pct_adv: 1e-9");
        let mut some = bars();
        let last = some
            .iter_mut()
            .filter(|bar| bar.day == "2026-03-03" && bar.ticker == "AAA");
        last.for_each(|bar| bar.close = f64::NAN);
        let orders = |bars: &[Bar]| -> Result<_, Fault> {
            let day = morning(&yaml, 1000.0, 10.4, bars)?;
            let prices = day.unpriced().into_iter().map(|name| (name, 10.0)).collect();
            Ok(day
                .orders(&prices, &BTreeSet::new())?
                .into_iter()
                .map(|of| of.order)
                .find(|of| of.side == Side::Sell))
        };
        assert_eq!(orders(&bars())?, None);
        assert!(orders(&some)?.is_some_and(|sale| sale.name == "AAA" && sale.shares >= 2));
        Ok(())
    }

    #[test]
    fn a_change_that_is_only_rounding_sells_a_whole_share() -> Result<(), Fault> {
        // It is worth half of the book, and may be a twentieth of a cent less.
        let yaml = SETTINGS.replace("BAND", "null");
        let yaml = yaml.replace("max_position_pct: 0.5", "max_position_pct: 0.4999995");
        let day =
            morning(&yaml, 1000.0, 10.0, &bars())?.orders(&[("BBB".to_owned(), 10.0)].into(), &BTreeSet::new())?;
        assert!(!day.is_empty() && day.iter().all(|of| of.order.name != "AAA"));
        Ok(())
    }

    #[test]
    fn a_sale_of_less_than_the_band_goes_or_one_of_more_does_not() -> Result<(), Fault> {
        // It weighs more than half of the book, which is the most, by two shares.
        let sells = |band: &str| -> Result<Vec<u64>, Fault> {
            let day = orders(band, 10.4, &bars())?;
            let day = day.iter().filter(|of| of.order.name == "AAA");
            Ok(day.map(|of| of.order.shares).collect())
        };
        assert_eq!((sells("0.02")?, sells("0.03")?), (vec![2], vec![]));
        // It is worth 600, and the book may be 595 in all, half of it in one name.
        let yaml = SETTINGS.replace("BAND", "0.02");
        let day = morning(&yaml, 595.0, 12.0, &bars())?.orders(&[("BBB".to_owned(), 10.0)].into(), &BTreeSet::new())?;
        assert_eq!(said(&day)[0], ("AAA", Side::Sell, 26, false));
        // The holding is the whole book and stays, but it is worth a fraction of a cent too much.
        let mut yaml = SETTINGS.replace("BAND", "0.95");
        for (from, to) in [
            ("cash_sleeve_pct: 0.1", "cash_sleeve_pct: 0.0"),
            ("max_position_pct: 0.5", "max_position_pct: null"),
            ("exit_rank_buffer: null", "exit_rank_buffer: 1"),
        ] {
            yaml = yaml.replace(from, to);
        }
        let day =
            morning(&yaml, 499.9999, 10.0, &bars())?.orders(&[("BBB".to_owned(), 10.0)].into(), &BTreeSet::new())?;
        assert_eq!(said(&day), [("AAA", Side::Sell, 1, false)]);
        Ok(())
    }
}
