//! How the book is spread across stocks and sectors.

use std::{collections::BTreeMap, path::Path};

use tracing::info;

use crate::{Fault, calendar::Date, collected, dry_run, learn::Archive, orders::ByName};

/// Logs how the book is spread at the end of its newest day. The sectors are those that `store` has for that day.
pub fn spread(store: &Path, archive: &Archive) -> Result<(), Fault> {
    let Some(day) = archive.traded()?.last().copied() else {
        return Err(Fault::Input("the book has no day yet".into()));
    };
    let spread = of(&held(archive, day)?, &collected::sectors(store, day)?)?;
    info!(
        %day,
        invested = spread.invested,
        largest = spread.largest,
        effective = spread.effective,
        "how the book is spread"
    );
    for (sector, weight) in &spread.sectors {
        info!(%day, sector, weight, "in a sector");
    }
    Ok(())
}

/// What part of the book's worth is in each stock at the end of the day.
fn held(archive: &Archive, day: Date) -> Result<ByName<f64>, Fault> {
    let ended = dry_run::ended(&archive.book_of(day), day)?;
    let part = |(name, of): (String, crate::why::Stock)| (name, of.after.shares * of.after.price / ended.worth);
    Ok(ended
        .stocks
        .into_iter()
        .map(part)
        .filter(|(_, weight)| *weight != 0.0)
        .collect())
}

struct Exposure {
    invested: f64,
    largest: f64,
    /// How many equal holdings would be as spread. Nothing for a book of cash alone.
    effective: Option<f64>,
    sectors: BTreeMap<String, f64>,
}

/// `held` has a part of the whole account for each stock.
fn of(held: &ByName<f64>, sectors: &ByName<String>) -> Result<Exposure, Fault> {
    if held.values().any(|weight| !weight.is_finite() || *weight < 0.0) {
        return Err(Fault::Input(
            "a holding's part of the book isn't a number from 0".into(),
        ));
    }
    let mut parts = BTreeMap::new();
    for (name, weight) in held {
        let sector = sectors.get(name).map_or("unknown", String::as_str);
        *parts.entry(sector.to_string()).or_default() += weight;
    }
    let invested = held.values().fold(0.0, |sum, weight| sum + weight);
    let squares: f64 = held.values().map(|weight| (weight / invested).powi(2)).sum();
    Ok(Exposure {
        invested,
        largest: held.values().copied().fold(0.0, f64::max),
        effective: (invested > 0.0).then(|| 1.0 / squares),
        sectors: parts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weights(of: &[(&str, f64)]) -> ByName<f64> {
        of.iter().map(|(name, weight)| (name.to_string(), *weight)).collect()
    }

    #[test]
    fn a_partly_invested_book_counts_as_whole_or_a_stock_without_a_sector_is_lost() -> Result<(), Fault> {
        let sectors = [("A", "tech"), ("B", "energy"), ("C", "tech")];
        let sectors = sectors.map(|(name, sector)| (name.into(), sector.into())).into();
        let book = of(&weights(&[("A", 0.2), ("B", 0.3), ("C", 0.05), ("D", 0.05)]), &sectors)?;
        let near = |a: f64, b: f64| (a - b).abs() < 1e-12;
        assert!(near(book.invested, 0.6) && near(book.largest, 0.3));
        assert!(near(book.effective.unwrap(), 0.36 / 0.135));
        let parts: Vec<_> = book.sectors.iter().map(|(name, part)| (name.as_str(), *part)).collect();
        assert_eq!(parts, [("energy", 0.3), ("tech", 0.25), ("unknown", 0.05)]);
        Ok(())
    }

    #[test]
    fn a_book_of_cash_alone_fails_or_is_said_to_be_spread() -> Result<(), Fault> {
        let book = of(&ByName::new(), &ByName::new())?;
        assert_eq!((book.invested, book.largest, book.effective), (0.0, 0.0, None));
        assert!(book.sectors.is_empty());
        Ok(())
    }

    #[test]
    fn a_book_of_no_worth_is_reported() {
        for weight in [-0.1, f64::NAN, f64::INFINITY] {
            assert!(of(&weights(&[("A", weight)]), &ByName::new()).is_err());
        }
    }
}
