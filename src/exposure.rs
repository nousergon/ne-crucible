//! How the book is spread and how much it may swing in a year.

use std::collections::BTreeMap;

use crate::{Fault, earned::yearly_spread};

#[derive(Debug, Default)]
pub struct Exposure {
    pub invested: f64,
    pub largest: f64,
    /// How many equal holdings would be as spread.
    pub effective: f64,
    pub sectors: BTreeMap<String, f64>,
    pub swing_yearly: f64,
}

/// Weights are parts of the whole account. `together` gives daily covariance as in [crate::risk::Risk::of].
pub fn of(
    weights: &[f64],
    sectors: &[Option<&str>],
    together: impl Fn(usize, usize) -> f64,
) -> Result<Exposure, Fault> {
    if weights.len() != sectors.len() || weights.iter().any(|w| !w.is_finite() || *w < 0.0) {
        return Err(Fault::Input("invalid weights or missing sectors".into()));
    }

    let mut book = Exposure::default();
    for (&weight, sector) in weights.iter().zip(sectors) {
        if weight > 0.0 {
            book.invested += weight;
            book.largest = book.largest.max(weight);
            *book.sectors.entry(sector.unwrap_or("unknown").into()).or_default() += weight;
        }
    }
    if book.invested == 0.0 {
        return Ok(book);
    }

    let mut variance = 0.0;
    for (a, x) in weights.iter().enumerate() {
        for (b, y) in weights.iter().enumerate() {
            variance += x * y * together(a, b);
        }
    }
    if !variance.is_finite() || variance < -1e-12 {
        return Err(Fault::Input("invalid book variance".into()));
    }
    book.swing_yearly = yearly_spread(variance.max(0.0));
    let squares: f64 = weights.iter().map(|w| (w / book.invested).powi(2)).sum();
    book.effective = 1.0 / squares;
    if !book.effective.is_finite() {
        return Err(Fault::Input("exposure is out of range".into()));
    }
    Ok(book)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEIGHTS: [f64; 3] = [0.2, 0.3, 0.1];
    const SECTORS: [Option<&str>; 3] = [Some("tech"), Some("energy"), Some("tech")];

    #[test]
    fn treating_a_partly_invested_book_as_fully_invested() {
        let book = of(&WEIGHTS, &SECTORS, |a, b| if a == b { 0.0004 } else { 0.0 }).unwrap();
        assert!((book.invested - 0.6).abs() < 1e-10);
        assert!((book.largest - 0.3).abs() < 1e-10);
        assert!((book.effective - 2.57142857143).abs() < 1e-10);
        assert!((book.sectors["tech"] - 0.3).abs() < 1e-10);
        assert!((book.sectors["energy"] - 0.3).abs() < 1e-10);
        assert!((book.swing_yearly - 0.11879393924).abs() < 1e-10);
    }

    #[test]
    fn understating_the_swing_when_all_names_move_together() {
        let book = of(&WEIGHTS, &SECTORS, |_, _| 0.0004).unwrap();
        assert!((book.swing_yearly - 0.6 * yearly_spread(0.0004)).abs() < 1e-10);
    }

    #[test]
    fn dividing_by_zero_for_an_empty_book() {
        for n in 0..=1 {
            let book = of(&[0.0][..n], &SECTORS[..n], |_, _| unreachable!()).unwrap();
            assert_eq!(
                (book.invested, book.largest, book.effective, book.swing_yearly),
                (0.0, 0.0, 0.0, 0.0)
            );
            assert!(book.sectors.is_empty());
        }
    }

    #[test]
    fn losing_an_unknown_sector_or_counting_an_unheld_one() {
        let book = of(&[0.0, 0.2], &[Some("tech"), None], |_, _| 0.0).unwrap();
        assert_eq!(book.sectors, BTreeMap::from([("unknown".into(), 0.2)]));
    }

    #[test]
    fn reporting_exposure_from_invalid_inputs() {
        assert!(of(&[0.0], &[], |_, _| 0.0).is_err());
        for weight in [-0.1, f64::NAN, f64::INFINITY] {
            assert!(of(&[weight], &[None], |_, _| 0.0).is_err());
        }
        let book = |variance| of(&[1.0], &[None], |_, _| variance);
        for variance in [-2e-12, f64::NAN, f64::INFINITY] {
            assert!(book(variance).is_err());
        }
        assert_eq!(book(-1e-12).unwrap().swing_yearly, 0.0);
    }
}
