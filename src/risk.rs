//! How the prices of the names move together, estimated from their last returns.

use crate::Fault;

/// Fewer days than this say too little.
const ENOUGH: usize = 30;

/// Ledoit and Wolf's estimate: the sample covariance, drawn towards a multiple of the identity, by as much as the
/// sample is noise. `returns` has one list of days for each name, with 0 where a name has none.
pub struct Risk {
    centred: Vec<Vec<f64>>,
    days: f64,
    shrink: f64,
    level: f64,
}

impl Risk {
    pub fn new(returns: &[Vec<f64>]) -> Result<Self, Fault> {
        let days = returns.first().map_or(0, Vec::len);
        if days < ENOUGH {
            return Err(Fault::Input(format!("{days} days of returns are too few")));
        }
        let (n, names) = (days as f64, returns.len() as f64);
        let centred: Vec<Vec<f64>> = returns
            .iter()
            .map(|of| {
                let mean = of.iter().sum::<f64>() / n;
                of.iter().map(|r| r - mean).collect()
            })
            .collect();
        // Everything that the estimate needs follows from the products of the days, and they are fewer than the names.
        let mut products = vec![0.0; days * days];
        for of in &centred {
            for (row, a) in products.chunks_exact_mut(days).zip(of) {
                for (sum, b) in row.iter_mut().zip(of) {
                    *sum += a * b;
                }
            }
        }
        let own: Vec<f64> = (0..days).map(|day| products[day * days + day]).collect();
        let squares = products.iter().map(|p| p * p).sum::<f64>();
        let level = own.iter().sum::<f64>() / n / names;
        let distance = squares / (n * n) / names - level * level;
        let noise = (own.iter().map(|p| p * p).sum::<f64>() - squares / n) / (n * n) / names;
        let shrink = if distance > 0.0 {
            noise.min(distance) / distance
        } else {
            0.0
        };
        Ok(Self {
            centred,
            days: n,
            shrink,
            level,
        })
    }

    /// The covariance of two names over one day.
    pub fn of(&self, a: usize, b: usize) -> f64 {
        let sum: f64 = self.centred[a].iter().zip(&self.centred[b]).map(|(a, b)| a * b).sum();
        let own = if a == b { self.shrink * self.level } else { 0.0 };
        own + (1.0 - self.shrink) * sum / self.days
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_short_way_gives_another_covariance() {
        // Against the definition, with every product written out.
        let noise = |i: usize, t: usize| (((i * 37 + t * 101 + i * t * 13) % 97) as f64 / 97.0 - 0.5) * 0.04;
        let returns: Vec<Vec<f64>> = (0..5).map(|i| (0..40).map(|t| noise(i, t)).collect()).collect();
        let (n, p) = (40.0, 5.0);
        let risk = Risk::new(&returns).unwrap();
        let x = &risk.centred;
        let sample = |a: usize, b: usize| (0..40).map(|t| x[a][t] * x[b][t]).sum::<f64>() / n;
        let level = (0..5).map(|a| sample(a, a)).sum::<f64>() / p;
        let pairs = || (0..5).flat_map(|a| (0..5).map(move |b| (a, b)));
        let one = |a, b| f64::from(u8::from(a == b));
        let distance = pairs()
            .map(|(a, b)| (sample(a, b) - level * one(a, b)).powi(2))
            .sum::<f64>()
            / p;
        let day = |t: usize| {
            pairs()
                .map(|(a, b)| (x[a][t] * x[b][t] - sample(a, b)).powi(2))
                .sum::<f64>()
        };
        let shrink = ((0..40).map(day).sum::<f64>() / (n * n) / p).min(distance) / distance;
        for (a, b) in pairs() {
            let expected = shrink * level * one(a, b) + (1.0 - shrink) * sample(a, b);
            assert!((risk.of(a, b) - expected).abs() < 1e-15);
        }
    }
}
