//! Which names the book may hold: the universe cut, ranked from the day's features.

use serde::Deserialize;

use crate::{Fault, features::Features};

/// The pillars the attractiveness cut blends, each with the column it reads.
const PILLARS: [(&str, &str); 6] = [
    ("quality", "quality_pillar_pct"),
    ("value", "value_pillar_pct"),
    ("momentum", "momentum_pillar_pct"),
    ("growth", "growth_pillar_pct"),
    ("stewardship", "stewardship_pillar_pct"),
    ("defensiveness", "defensiveness_pillar_pct"),
];

/// A pillar's z-score is held to this many standard deviations either way.
const CLIP: f64 = 3.0;

/// The cut's recipe: how many names it keeps and each pillar's weight, in the order of `PILLARS`.
#[derive(Debug, Clone, PartialEq)]
pub struct Cut {
    pub top_n: usize,
    pub weights: [f64; 6],
}

/// Reads the cut's recipe. Only the six-pillar blend is built; any other ranker is refused, as is a weight
/// that is missing, not finite or not above zero, because each of those would be a different cut under
/// the same name.
pub fn cut(yaml: &str) -> Result<Cut, Fault> {
    #[derive(Deserialize)]
    struct File {
        ranker: String,
        params: std::collections::BTreeMap<String, f64>,
    }
    let file: File = serde_yaml_ng::from_str(yaml).map_err(|e| Fault::Input(e.to_string()))?;
    if file.ranker != "attractiveness_blend" {
        return Err(Fault::Input(format!("the ranker {} is not built", file.ranker)));
    }
    let top_n = *file
        .params
        .get("top_n")
        .ok_or(Fault::Input("the cut has no top_n".into()))?;
    if top_n < 1.0 || top_n.fract() != 0.0 {
        return Err(Fault::Input(format!("top_n {top_n} is not a whole number above zero")));
    }
    let mut weights = [0.0; 6];
    for (weight, (pillar, _)) in weights.iter_mut().zip(PILLARS) {
        let key = format!("{pillar}_weight");
        *weight = *file
            .params
            .get(&key)
            .ok_or(Fault::Input(format!("the cut has no {key}")))?;
        if !weight.is_finite() || *weight <= 0.0 {
            return Err(Fault::Input(format!("{key} {weight} is not a number above zero")));
        }
    }
    Ok(Cut {
        top_n: top_n as usize,
        weights,
    })
}

/// The names the cut keeps, best first. Each pillar is z-scored over the liquid names, held to ±3, and the
/// blend averages the pillars a name has, by weight. A name with no pillar is left out, never put last.
/// A pillar without spread among the liquid names is refused, because dropping it would make another cut.
pub fn members(features: &Features, cut: &Cut) -> Result<Vec<String>, Fault> {
    let column = |name: &str| match features.columns.get(name) {
        Some(column) if column.len() == features.tickers.len() => Ok(column),
        Some(_) => Err(Fault::Input(format!("{name} doesn't have one value per name"))),
        None => Err(Fault::Input(format!("the features have no {name}"))),
    };
    let liquid: Vec<usize> = column("liquidity_pass_raw")?
        .iter()
        .enumerate()
        .filter(|(_, pass)| **pass == 1.0)
        .map(|(i, _)| i)
        .collect();
    let mut sum = vec![0.0; liquid.len()];
    let mut weight = vec![0.0; liquid.len()];
    for ((_, name), w) in PILLARS.iter().zip(cut.weights) {
        let values: Vec<f64> = liquid
            .iter()
            .map(|&i| column(name).map(|c| c[i]))
            .collect::<Result<_, _>>()?;
        let present: Vec<f64> = values.iter().copied().filter(|x| !x.is_nan()).collect();
        let count = present.len() as f64;
        let mean = present.iter().sum::<f64>() / count;
        let spread = (present.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / count).sqrt();
        if present.is_empty() || spread.is_nan() || spread <= 0.0 {
            return Err(Fault::Input(format!("{name} has no spread among the liquid names")));
        }
        for (k, value) in values.iter().enumerate() {
            if !value.is_nan() {
                sum[k] += ((value - mean) / spread).clamp(-CLIP, CLIP) * w;
                weight[k] += w;
            }
        }
    }
    let mut scored: Vec<(f64, &String)> = liquid
        .iter()
        .enumerate()
        .filter(|(k, _)| weight[*k] > 0.0)
        .map(|(k, &i)| (sum[k] / weight[k], &features.tickers[i]))
        .collect();
    // Equal scores keep the features' ticker order.
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(scored.into_iter().take(cut.top_n).map(|(_, t)| t.clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECIPE: &str = "ranker: attractiveness_blend\nparams:\n  top_n: 2\n  quality_weight: 1\n  value_weight: 1\n  momentum_weight: 1\n  growth_weight: 1\n  stewardship_weight: 1\n  defensiveness_weight: 1\n";

    #[test]
    fn a_pillar_at_weight_zero_passing_for_the_same_cut() {
        assert!(cut(&RECIPE.replace("value_weight: 1", "value_weight: 0")).is_err());
    }

    #[test]
    fn a_name_without_pillars_ranked_last_instead_of_left_out() {
        let mut columns = std::collections::BTreeMap::new();
        columns.insert("liquidity_pass_raw", vec![1.0, 1.0, 1.0]);
        for (_, name) in PILLARS {
            columns.insert(name, vec![0.2, 0.8, f64::NAN]);
        }
        let features = Features {
            day: "d".into(),
            tickers: vec!["A".into(), "B".into(), "C".into()],
            columns,
        };
        assert_eq!(members(&features, &cut(RECIPE).unwrap()).unwrap(), ["B", "A"]);
    }
}
