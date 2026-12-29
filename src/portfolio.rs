//! The rules that turn alphas and the book held into the next book. The rule numbers are those of `crucible-rules.md`.

use crate::{
    Fault,
    risk::Risk,
    settings::{Cost, Settings},
    solve::{Name, best_weights},
};

/// Weights this close count as equal.
const DUST: f64 = 1e-6;
const FORCED: f64 = 1e-9;
/// The budget always leaves a bit more than the trades that must happen.
const ROOM: f64 = 1e-6;
const HALVINGS: usize = 50;
/// New names whose aims differ by less than this want the same weight.
const TIE: f64 = 1e-9;

/// All that is known of one name on the day. The last two of a book are the benchmark and cash.
#[derive(Clone, Debug, Default)]
pub struct Stock {
    pub alpha: f64,
    /// How far off the alpha may be.
    pub doubt: Option<f64>,
    pub eligible: bool,
    pub most: f64,
    /// Its weight in the book held.
    pub held: f64,
    /// For how many sessions it has been held.
    pub age: u32,
    /// Hard risk sells it whole.
    pub exit: bool,
    /// Dollars traded in a day, over the last 20 days.
    pub volume: Option<f64>,
}

/// The day's book, and whether no book fitted the limits so the one held was kept, less what must go.
#[derive(Clone, Debug, PartialEq)]
pub struct Book {
    pub weights: Vec<f64>,
    /// By how much each name would have changed if its step weren't too small for a trade. For a new name that is its
    /// whole weight in the best book. 0 for all that did change, or had nowhere to go.
    pub left_out: Vec<f64>,
    pub fallback: bool,
}

pub struct Day<'a> {
    /// In ticker order, then the benchmark and cash.
    pub stocks: &'a [Stock],
    pub settings: &'a Settings,
    pub cost: Cost,
    pub notional: f64,
    /// 1 on a good day. Less when a loss from the peak has cut the room to buy.
    pub buying: f64,
}

/// What a name may weigh.
struct Limits {
    least: Vec<f64>,
    most: Vec<f64>,
    /// Sold whole: hard risk, or a very negative alpha.
    out: Vec<bool>,
    /// May be in the book, also only until it is sold.
    open: Vec<bool>,
}

struct Step {
    weights: Vec<f64>,
    /// The weight of the positions that were too small to keep.
    dropped: f64,
}

fn sum(of: impl Iterator<Item = f64>) -> f64 {
    of.sum()
}

/// One way: what is sold and what is bought count half each.
fn turnover(from: &[f64], to: &[f64]) -> f64 {
    sum(from.iter().zip(to).map(|(a, b)| (a - b).abs())) / 2.0
}

impl Day<'_> {
    fn cash(&self) -> usize {
        self.stocks.len() - 1
    }

    /// Neither the benchmark nor cash.
    fn is_stock(&self, i: usize) -> bool {
        i + 2 < self.stocks.len()
    }

    fn held(&self) -> Vec<f64> {
        self.stocks.iter().map(|stock| stock.held).collect()
    }

    /// On a day with less room to buy, what a forced sale brings may stay in cash (E10).
    fn cash_may_grow(&self) -> bool {
        self.buying < 1.0
    }

    pub fn build(&self, risk: &Risk) -> Result<Book, Fault> {
        let limits = self.limits();
        let budget = self.budget(&limits);
        let Some(best) = self.solve(&limits, risk)? else {
            return Ok(Book {
                weights: self.nearest_to_held(&limits),
                left_out: vec![0.0; self.stocks.len()],
                fallback: true,
            });
        };
        let aim = self.clean(best, &limits);
        let (step, budget) = self.towards(&aim, &limits, budget)?;
        let traded = turnover(&step.weights, &self.held());
        if budget.is_some_and(|budget| traded > budget + step.dropped + DUST) {
            return Err(Fault::Rule(format!(
                "it trades {traded:.6} of the book, over the budget"
            )));
        }
        let weights = self.without_small_trades(step.weights.clone(), &limits);
        let left_out = |i: usize| {
            let held = self.stocks[i].held;
            let change = if held <= 0.0 { aim[i] } else { step.weights[i] - held };
            let stays = self.is_stock(i) && (weights[i] - held).abs() < DUST;
            if stays && change.abs() >= DUST { change } else { 0.0 }
        };
        Ok(Book {
            left_out: (0..weights.len()).map(left_out).collect(),
            weights,
            fallback: false,
        })
    }

    /// The part of a holding that the day's volume can't sell. None of an exit, which is sold whole.
    fn unsold(&self, i: usize, out: bool) -> f64 {
        match self.tradable(i) {
            Some(trade) if !out => (self.stocks[i].held - trade).max(0.0),
            _ => 0.0,
        }
    }

    /// The most of a name that may trade today, as a share of the book, when the day's volume limits it.
    fn tradable(&self, i: usize) -> Option<f64> {
        let volume = self.stocks[i]
            .volume
            .filter(|volume| self.is_stock(i) && *volume > 0.0)?;
        Some(self.settings.max_pct_adv? * volume / self.notional)
    }

    /// The rank of each eligible name by its alpha. Equal ones share the better rank.
    fn rank(&self, i: usize) -> Option<usize> {
        let ranked = |i: usize| self.is_stock(i) && self.stocks[i].eligible;
        let better = |j: &usize| ranked(*j) && self.stocks[*j].alpha > self.stocks[i].alpha;
        ranked(i).then(|| 1 + (0..self.stocks.len()).filter(better).count())
    }

    /// E11, E16, E21 to E24: caps, exits, and what must stay.
    fn limits(&self) -> Limits {
        let set = self.settings;
        let very_negative = |alpha: f64| set.negative_alpha_exit_below.is_some_and(|below| alpha < below);
        let mut limits = Limits {
            least: vec![0.0; self.stocks.len()],
            most: Vec::new(),
            out: Vec::new(),
            open: Vec::new(),
        };
        for (i, stock) in self.stocks.iter().enumerate() {
            let out = self.is_stock(i) && (stock.exit || very_negative(stock.alpha));
            let cap = set
                .max_position_pct
                .filter(|_| self.is_stock(i))
                .unwrap_or(1.0)
                .min(stock.most);
            // A held name that isn't eligible any more is sold down inside the budget, and never bought.
            let most = match (out, stock.eligible) {
                (true, _) => 0.0,
                (false, true) => cap,
                (false, false) => cap.min(stock.held),
            };
            // A sale the day's volume can't take in full goes as far as it can; the rest is kept for the next day.
            // A hard-risk or very negative exit is sold whole, whatever the volume.
            let unsold = self.unsold(i, out);
            let most = most.max(unsold);
            let room = (most - stock.held).max(0.0);
            let throttled = most.min(stock.held.min(most) + self.buying * room);
            limits.most.push(if i == self.cash() { most } else { throttled });
            limits.out.push(out);
            limits.open.push(!out && (stock.eligible || stock.held > 0.0));

            let young = set.min_hold_days.is_some_and(|days| stock.age < days);
            let ranks_well = || {
                set.exit_rank_buffer
                    .is_some_and(|last| self.rank(i).is_some_and(|rank| rank <= last))
            };
            let kept = self.is_stock(i) && stock.held > 0.0 && stock.eligible && !out && stock.alpha >= 0.0;
            if kept && (young || ranks_well()) {
                limits.least[i] = stock.held.min(limits.most[i]);
            }
        }
        let room = (1.0 - set.cash_sleeve_pct) * (1.0 - ROOM);
        let kept = sum(limits.least.iter().copied());
        if kept > room {
            limits.least.iter_mut().for_each(|least| *least *= room / kept);
        }
        // What the volume can't sell today is kept, however small, and isn't scaled away.
        for (i, least) in limits.least.iter_mut().enumerate() {
            *least = least.max(self.unsold(i, limits.out[i]));
        }
        limits
    }

    /// E17 and E19: how much of the book may trade today. Trades that must happen are always inside.
    fn budget(&self, limits: &Limits) -> Option<f64> {
        let budget = self.settings.max_daily_turnover.filter(|budget| *budget > 0.0)?;
        let sleeve = self.settings.cash_sleeve_pct;
        let must = self.stocks.iter().enumerate().map(|(i, stock)| match i == self.cash() {
            true if self.cash_may_grow() => stock.held.max(sleeve),
            true => sleeve,
            false => stock.held.clamp(0.0, limits.most[i]),
        });
        let must: Vec<f64> = must.collect();
        let rest = (1.0 - sum(must.iter().copied())).abs() / 2.0;
        let must = turnover(&must, &self.held()) + rest;
        Some((budget * self.conviction(limits)).max(must * (1.0 + 1e-6) + 1e-9))
    }

    /// The part of the budget that the alphas have earned: how far they lie apart, against how far off they may be.
    fn conviction(&self, limits: &Limits) -> f64 {
        let set = self.settings;
        let open = |i: &usize| self.is_stock(*i) && limits.open[*i];
        let alphas: Vec<f64> = (0..self.stocks.len())
            .filter(open)
            .map(|i| self.stocks[i].alpha)
            .collect();
        let doubts = (0..self.stocks.len()).filter(open).filter_map(|i| self.stocks[i].doubt);
        let mut doubts: Vec<f64> = doubts.filter(|doubt| *doubt > 0.0).collect();
        let few = set.conviction_gate_min_names.max(2);
        if !set.conviction_budget_gate_enabled || alphas.len() < few || doubts.len() < few {
            return 1.0;
        }
        let count = alphas.len() as f64;
        let mean = sum(alphas.iter().copied()) / count;
        let apart = (sum(alphas.iter().map(|alpha| (alpha - mean).powi(2))) / count).sqrt();
        doubts.sort_by(f64::total_cmp);
        let half = doubts.len() / 2;
        let doubt = if doubts.len() % 2 == 1 {
            doubts[half]
        } else {
            (doubts[half - 1] + doubts[half]) / 2.0
        };
        let share = (apart / doubt - set.conviction_ir_floor) / (set.conviction_ir_full - set.conviction_ir_floor);
        share.max(set.conviction_budget_min_multiple).min(1.0)
    }

    /// The best book inside the limits, without a budget (E26). Names that can't have a weight are left out.
    fn solve(&self, limits: &Limits, risk: &Risk) -> Result<Option<Vec<f64>>, Fault> {
        let set = self.settings;
        let some: Vec<usize> = (0..self.stocks.len())
            .filter(|i| limits.most[*i] > 0.0 || self.stocks[*i].held > 0.0)
            .collect();
        let names: Vec<Name> = some
            .iter()
            .map(|&i| {
                let stock = &self.stocks[i];
                let volume = stock.volume.filter(|volume| self.is_stock(i) && *volume > 0.0);
                let cost = match self.cost {
                    Cost::Flat(round_trip) => (round_trip / 1e4 / 2.0, 0.0),
                    Cost::SquareRoot { linear, impact } => {
                        let steep = volume.map_or(0.0, |volume| impact / 1e4 * (self.notional / volume).sqrt());
                        (linear / 1e4, steep)
                    }
                };
                let sleeve = i == self.cash();
                Name {
                    alpha: stock.alpha,
                    held: stock.held,
                    least: if sleeve { set.cash_sleeve_pct } else { limits.least[i] },
                    most: if sleeve && !self.cash_may_grow() {
                        set.cash_sleeve_pct
                    } else {
                        limits.most[i]
                    },
                    trade: self.tradable(i).filter(|_| !limits.out[i]),
                    cost,
                }
            })
            .collect();
        let times = set.risk_aversion * set.sigma_horizon_days;
        let found = best_weights(&names, |a, b| times * risk.of(some[a], some[b]))?;
        Ok(found.map(|found| {
            let mut weights = vec![0.0; self.stocks.len()];
            some.iter().zip(found).for_each(|(i, weight)| weights[*i] = weight);
            weights
        }))
    }

    /// If no book fits the limits: the one held, without what must go.
    fn nearest_to_held(&self, limits: &Limits) -> Vec<f64> {
        let sleeve = self.settings.cash_sleeve_pct;
        let mut weights = self.held();
        weights[self.cash()] = 0.0;
        let all = sum(weights.iter().copied());
        let times = if all > 0.0 { (1.0 - sleeve) / all } else { 1.0 };
        let mut sold = 0.0;
        for (weight, out) in weights.iter_mut().zip(&limits.out) {
            *weight *= times;
            if *out {
                sold += std::mem::take(weight);
            }
        }
        weights[self.cash()] = sleeve + sold;
        weights
    }

    /// Takes out what the optimizer left just above zero or a cap.
    fn clean(&self, mut weights: Vec<f64>, limits: &Limits) -> Vec<f64> {
        for (i, weight) in weights.iter_mut().enumerate() {
            *weight = weight.max(0.0).min(limits.most[i] + 1e-8);
            if *weight < self.settings.min_position_pct && i != self.cash() && limits.least[i] <= 0.0 {
                *weight = 0.0;
            }
        }
        if self.cash_may_grow() {
            weights[self.cash()] += 1.0 - sum(weights.iter().copied());
        }
        let all = sum(weights.iter().copied());
        if all > 0.0 {
            weights.iter_mut().for_each(|weight| *weight /= all);
        }
        weights
    }

    /// E26: a part of the way from the book held to the best one, and less if that is over the budget. What must
    /// happen is done in full, so it can raise the budget.
    fn towards(&self, aim: &[f64], limits: &Limits, budget: Option<f64>) -> Result<(Step, Option<f64>), Fault> {
        let held = self.held();
        let first = !(0..held.len()).any(|i| self.is_stock(i) && held[i] > 0.0);
        let pace = if first { 1.0 } else { self.settings.aim_adjustment_rate };
        let step = |pace: f64| self.step(pace, aim, limits, !first);
        let traded = |step: &Step| turnover(&step.weights, &held) - step.dropped;
        let Some(budget) = budget else {
            return Ok((step(pace)?, None));
        };
        let least = step(0.0)?;
        let budget = budget.max(traded(&least));
        let full = step(pace)?;
        if traded(&full) <= budget {
            return Ok((full, Some(budget)));
        }
        let (mut low, mut high, mut best) = (0.0, pace, least);
        for _ in 0..HALVINGS {
            let middle = f64::midpoint(low, high);
            let tried = step(middle)?;
            if traded(&tried) <= budget {
                (low, best) = (middle, tried);
            } else {
                high = middle;
            }
        }
        let best = self.best_forecast_first(aim, best);
        Ok((best, Some(budget)))
    }

    /// When the budget is short, new names that want the same weight would be bought in the order rounding noise
    /// puts them in. What the step buys of them is handed out by the best forecast first instead, then by ticker,
    /// each up to its aim or to what the step gave it, if more. The group buys no more than the step did, so the
    /// budget still holds; a remainder too small to keep, or that no name of the group can take, stays in cash.
    /// A name with no tie is left as the step set it.
    fn best_forecast_first(&self, aim: &[f64], mut best: Step) -> Step {
        let new = |i: usize| self.is_stock(i) && self.stocks[i].held <= 0.0 && aim[i] >= self.settings.min_position_pct;
        let cash = self.cash();
        let mut done = vec![false; self.stocks.len()];
        for i in (0..self.stocks.len()).filter(|i| new(*i)) {
            if done[i] {
                continue;
            }
            let mut group: Vec<usize> = (0..self.stocks.len())
                .filter(|j| new(*j) && (aim[*j] - aim[i]).abs() <= TIE)
                .collect();
            for &j in &group {
                done[j] = true;
            }
            if group.len() < 2 {
                continue;
            }
            let mut money: f64 = group.iter().map(|j| best.weights[*j]).sum();
            // The stocks come in ticker order, and the sort keeps it among equal forecasts.
            group.sort_by(|a, b| self.stocks[*b].alpha.total_cmp(&self.stocks[*a].alpha));
            for j in group {
                let mut weight = money.min(aim[j].max(best.weights[j])).max(0.0);
                money -= weight;
                if weight < self.settings.min_position_pct {
                    best.dropped += weight;
                    best.weights[cash] += std::mem::take(&mut weight);
                }
                best.weights[j] = weight;
            }
            best.weights[cash] += money.max(0.0);
        }
        best
    }

    fn step(&self, pace: f64, aim: &[f64], limits: &Limits, pace_cash: bool) -> Result<Step, Fault> {
        let cash = self.cash();
        let names = 0..self.stocks.len();
        let mut weights = Vec::new();
        let mut moves = Vec::new();
        let mut dropped = 0.0;
        for (i, stock) in self.stocks.iter().enumerate() {
            let must = i != cash && (limits.out[i] || stock.held > limits.most[i] + FORCED);
            let negative = self.is_stock(i) && stock.held > 0.0 && stock.alpha < 0.0 && !must;
            let mut weight = stock.held + pace * (aim[i] - stock.held);
            if must {
                weight = weight.min(limits.most[i]);
            }
            if negative {
                weight = weight.min(aim[i]);
            }
            if i == cash && !pace_cash {
                weight = aim[i];
            }
            let small = i != cash && limits.least[i] <= 0.0 && weight > 0.0 && weight < self.settings.min_position_pct;
            if small {
                dropped += std::mem::take(&mut weight);
            }
            weights.push(weight);
            moves.push(i != cash && !must && !negative && !small);
        }
        let rest = 1.0 - sum(weights.iter().copied());
        if rest > 0.0 {
            // First to the names below their aim, then to cash, or if cash has its aim, to the names below their cap.
            let below: Vec<f64> = names
                .clone()
                .map(|i| if moves[i] { aim[i] - weights[i] } else { 0.0 })
                .collect();
            let mut left = spread(&mut weights, rest, &below);
            if !pace_cash {
                let wanted = |i: usize| moves[i] && aim[i] > 0.0;
                let below = names.map(|i| if wanted(i) { limits.most[i] - weights[i] } else { 0.0 });
                let below: Vec<f64> = below.collect();
                left = spread(&mut weights, left, &below);
            }
            weights[cash] += left;
        } else {
            let from_cash = (-rest).min(weights[cash].max(0.0));
            weights[cash] -= from_cash;
            let above: Vec<f64> = names
                .map(|i| if i == cash { 0.0 } else { weights[i] - limits.least[i] })
                .collect();
            let mut less: Vec<f64> = weights.iter().map(|weight| -weight).collect();
            if spread(&mut less, -rest - from_cash, &above) > FORCED {
                return Err(Fault::Rule("what must be kept is more than the whole book".into()));
            }
            weights = less.iter().map(|weight| -weight).collect();
        }
        Ok(Step { weights, dropped })
    }

    /// E25: a small change of a name isn't worth a trade. Cash takes the difference, and never pays for it, unless it is only rounding.
    fn without_small_trades(&self, solved: Vec<f64>, limits: &Limits) -> Vec<f64> {
        let band = self.settings.rebalance_band_pct.unwrap_or(0.0).max(DUST);
        let cash = self.cash();
        let change = |i: usize| solved[i] - self.stocks[i].held;
        let is_small = |i: &usize| {
            let size = change(*i).abs();
            let inside = self.stocks[*i].held <= limits.most[*i] + DUST;
            *i != cash && size < band && solved[*i] > 0.0 && inside
        };
        let small: Vec<usize> = (0..solved.len()).filter(is_small).collect();
        let mut weights = solved.clone();
        for &i in &small {
            weights[i] = self.stocks[i].held;
            weights[cash] += change(i);
        }
        let mut sales: Vec<usize> = small.into_iter().filter(|i| change(*i) <= -DUST).collect();
        sales.sort_by(|a, b| change(*a).total_cmp(&change(*b)));
        for i in sales {
            if weights[cash] >= solved[cash] - DUST {
                break;
            }
            weights[i] = solved[i];
            weights[cash] -= change(i);
        }
        weights
    }
}

/// Adds an amount to the weights, each by its part of the room. Returns what didn't fit.
fn spread(weights: &mut [f64], amount: f64, room: &[f64]) -> f64 {
    let all = sum(room.iter().map(|room| room.max(0.0)));
    if amount <= 0.0 || all <= 0.0 {
        return amount;
    }
    let placed = amount.min(all);
    for (weight, room) in weights.iter_mut().zip(room) {
        *weight += room.max(0.0) * (placed / all);
    }
    amount - placed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::settings;

    #[test]
    fn a_sale_that_is_only_rounding_pays_for_a_purchase() {
        let settings = |band: &str| {
            settings(&format!(
                "portfolio: {{risk_aversion: 1.0, cash_sleeve_pct: 0.0, min_position_pct: 0.0, \
                sigma_horizon_days: 1, conviction_budget_gate_enabled: false, conviction_ir_floor: 0.1, \
                conviction_ir_full: 0.2, conviction_budget_min_multiple: 0.5, conviction_gate_min_names: 2, \
                rebalance_band_pct: {band}, aim_adjustment_rate: 1.0, covariance_shrinkage: ledoit_wolf, \
                alpha_uncertainty_penalty: 0.0, ineligible_held_exit: discretionary}}"
            ))
        };
        let held = |held| Stock {
            held,
            ..Stock::default()
        };
        // Two that are held, one to buy, the benchmark and cash.
        let stocks = [0.3, 0.3, 0.0, 0.0, 0.4].map(held);
        let limits = Limits {
            least: vec![0.0; 5],
            most: vec![1.0; 5],
            out: vec![false; 5],
            open: vec![true; 5],
        };
        let small = 0.6 * DUST;
        for band in ["null", "0.01"] {
            let day = Day {
                stocks: &stocks,
                settings: &settings(band).unwrap(),
                cost: Cost::Flat(0.0),
                notional: 1.0,
                buying: 1.0,
            };
            let solved = vec![0.3 - small, 0.3 - small, 0.4 + 2.0 * small, 0.0, 0.0];
            let weights = day.without_small_trades(solved, &limits);
            assert_eq!(weights[..2], [0.3, 0.3], "{band}");
        }
    }
}
