//! The one place with an optimizer: the best weights inside the limits.

use clarabel::{
    algebra::CscMatrix,
    solver::{
        DefaultSettings, DefaultSolver, IPSolver, SolverStatus,
        SupportedConeT::{self, NonnegativeConeT, PowerConeT, ZeroConeT},
    },
};

use crate::Fault;

/// One name that can have a weight.
pub struct Name {
    pub alpha: f64,
    pub held: f64,
    pub least: f64,
    pub most: f64,
    /// The largest trade that its volume bears, as a weight.
    pub trade: Option<f64>,
    /// What trading a weight of 1 costs, and what a weight to the power of 1.5 costs on top.
    pub cost: (f64, f64),
}

/// A row says: the sum of these, plus a number that is not negative (or is in the cone), is `limit`.
#[derive(Default)]
struct Rows {
    entries: Vec<(usize, usize, f64)>,
    limits: Vec<f64>,
}

impl Rows {
    fn add(&mut self, sum: &[(usize, f64)], limit: f64) {
        let row = self.limits.len();
        self.entries
            .extend(sum.iter().map(|(column, times)| (row, *column, *times)));
        self.limits.push(limit);
    }
}

/// Maximizes alpha less risk and costs, with all weights adding up to 1. `None` if no weights fit the limits.
/// `risk` is the covariance of two names, times the aversion to risk.
pub fn best_weights(names: &[Name], risk: impl Fn(usize, usize) -> f64) -> Result<Option<Vec<f64>>, Fault> {
    let n = names.len();
    // The columns: the weight of each name, the size of its trade, and that to the power of 1.5 for some.
    let steep: Vec<usize> = (0..n).filter(|i| names[*i].cost.1 > 0.0).collect();
    let columns = 2 * n + steep.len();

    let mut rows = Rows::default();
    let all: Vec<_> = (0..n).map(|i| (i, 1.0)).collect();
    rows.add(&all, 1.0);
    let fixed = |name: &Name| name.least >= name.most;
    for (i, name) in names.iter().enumerate().filter(|(_, name)| fixed(name)) {
        rows.add(&[(i, 1.0)], name.most);
    }
    let equal = rows.limits.len();
    for (i, name) in names.iter().enumerate() {
        if !fixed(name) {
            rows.add(&[(i, 1.0)], name.most);
            rows.add(&[(i, -1.0)], -name.least);
        }
        rows.add(&[(i, 1.0), (n + i, -1.0)], name.held);
        rows.add(&[(i, -1.0), (n + i, -1.0)], -name.held);
        if let Some(trade) = name.trade {
            rows.add(&[(n + i, 1.0)], trade);
        }
    }
    let mut cones: Vec<SupportedConeT<f64>> = vec![ZeroConeT(equal), NonnegativeConeT(rows.limits.len() - equal)];
    for (extra, i) in steep.iter().enumerate() {
        rows.add(&[(2 * n + extra, -1.0)], 0.0);
        rows.add(&[], 1.0);
        rows.add(&[(*i, -1.0)], -names[*i].held);
        cones.push(PowerConeT(2.0 / 3.0));
    }

    let mut linear: Vec<f64> = names.iter().map(|name| -name.alpha).collect();
    linear.extend(names.iter().map(|name| name.cost.0));
    linear.extend(steep.iter().map(|i| names[*i].cost.1));
    let upper = (0..n).flat_map(|b| (0..=b).map(move |a| (a, b)));
    let (mut from, mut to, mut values) = (Vec::new(), Vec::new(), Vec::new());
    for (a, b) in upper {
        from.push(a);
        to.push(b);
        values.push(2.0 * risk(a, b));
    }
    let quadratic = CscMatrix::new_from_triplets(columns, columns, from, to, values);
    let (mut row, mut column, mut values) = (Vec::new(), Vec::new(), Vec::new());
    for (r, c, value) in rows.entries {
        row.push(r);
        column.push(c);
        values.push(value);
    }
    let limits = CscMatrix::new_from_triplets(rows.limits.len(), columns, row, column, values);
    let settings = DefaultSettings {
        verbose: false,
        tol_gap_abs: 1e-12,
        tol_gap_rel: 1e-12,
        tol_feas: 1e-12,
        ..DefaultSettings::default()
    };
    let mut solver = DefaultSolver::new(&quadratic, &linear, &limits, &rows.limits, &cones, settings)
        .map_err(|e| Fault::Solver(e.to_string()))?;
    solver.solve();
    match solver.solution.status {
        SolverStatus::Solved | SolverStatus::AlmostSolved => Ok(Some(solver.solution.x[..n].to_vec())),
        SolverStatus::PrimalInfeasible | SolverStatus::AlmostPrimalInfeasible => Ok(None),
        other => Err(Fault::Solver(format!("{other:?}"))),
    }
}
