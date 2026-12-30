//! The monthly choice between models: how each recipe did on the days it lived and on the days the book tried,
//! and whether another recipe is better in both ways.

use std::collections::BTreeMap;

use tracing::info;

use crate::{
    Fault, alone, better,
    calendar::Date,
    graded::{self, Graded},
    learn::Archive,
    recipe::Recipe,
};

/// The mixture parameter that makes the confidence sequence tightest after 60 days.
const RHO: f64 = 0.3826;
const ALPHA: f64 = 0.05;

/// What one way of grading says.
#[derive(Debug, Clone, PartialEq)]
pub struct Way {
    pub how: &'static str,
    pub days: usize,
    pub mean: Option<f64>,
    pub lower: Option<f64>,
    pub upper: Option<f64>,
}

/// What is logged for one way of comparing another recipe with the one in use.
#[derive(Debug, Clone, PartialEq)]
pub struct Compared {
    pub name: String,
    pub against: String,
    pub how: &'static str,
    pub days: usize,
    pub mean: Option<f64>,
    pub lower: Option<f64>,
    pub upper: Option<f64>,
    pub better: u8,
}

/// A recipe is better only if it is better in both ways: with too few days in either way it is not better.
pub fn decide(ways: &[Way]) -> u8 {
    let all = ways.len() == 2 && ways.iter().all(|way| way.lower.is_some_and(|lower| lower > 0.0));
    u8::from(all)
}

/// The two comparison rows for one other recipe, both carrying the decision that needs both ways.
pub fn compared_rows(other: &str, against: &str, ways: &[Way]) -> Vec<Compared> {
    let better = decide(ways);
    ways.iter()
        .map(|way| Compared {
            name: other.to_owned(),
            against: against.to_owned(),
            how: way.how,
            days: way.days,
            mean: way.mean,
            lower: way.lower,
            upper: way.upper,
            better,
        })
        .collect()
}

/// Makes the choice: reads every recipe and grades it both on the days it lived and on the days the book tried.
/// Writes nothing and holds the archive's lock while it reads.
pub fn choose(archive: &Archive, name: &Recipe, others: &[Recipe]) -> Result<(), Fault> {
    // Two recipes can only be compared when they foresee the same thing over the same horizon.
    if others
        .iter()
        .any(|other| other.ahead != name.ahead || other.target != name.target)
    {
        return Err(Fault::Input(
            "a recipe has another horizon or target than the one in use".into(),
        ));
    }
    let _alone = alone(&archive.folder)?;
    let results = archive.results(&name.target, name.ahead)?;
    let tried_days = archive.tried()?;
    let mut all: Vec<&Recipe> = Vec::with_capacity(others.len() + 1);
    all.push(name);
    all.extend(others);
    let mut grades: BTreeMap<String, BTreeMap<&'static str, Graded>> = BTreeMap::new();
    for recipe in &all {
        let scores = archive.whole(recipe)?;
        let lived = graded::days(&scores, &results, recipe.ahead)?;
        let tried_scores: BTreeMap<Date, crate::model::Scores> = scores
            .iter()
            .filter(|(day, _)| tried_days.contains(day))
            .map(|(day, scores)| (*day, scores.clone()))
            .collect();
        let tried = graded::days(&tried_scores, &results, recipe.ahead)?;
        for (how, graded) in [("lived", &lived), ("tried", &tried)] {
            match (graded.mean, graded.error) {
                (Some(mean), Some(error)) => {
                    info!(
                        name = recipe.name.as_str(),
                        how,
                        days = graded.days,
                        mean,
                        error,
                        "graded"
                    );
                }
                _ => {
                    info!(name = recipe.name.as_str(), how, days = graded.days, "graded");
                }
            }
        }
        grades.insert(
            recipe.name.clone(),
            BTreeMap::from([("lived", lived), ("tried", tried)]),
        );
    }
    for other in others {
        let mut ways = Vec::new();
        for how in ["lived", "tried"] {
            let other_grades = &grades[&other.name][how];
            let name_grades = &grades[&name.name][how];
            let pair = graded::paired(&other_grades.daily, &name_grades.daily, name.ahead)?;
            let bound = match (pair.mean, pair.spread()) {
                (Some(mean), Some(sigma)) => Some((mean, better::sequence(pair.days, mean, sigma, RHO, ALPHA)?)),
                _ => None,
            };
            ways.push(Way {
                how,
                days: pair.days,
                mean: bound.map(|(mean, _)| mean),
                lower: bound.map(|(_, bound)| bound.lower),
                upper: bound.map(|(_, bound)| bound.upper),
            });
        }
        for row in compared_rows(&other.name, &name.name, &ways) {
            match (row.mean, row.lower, row.upper) {
                (Some(mean), Some(lower), Some(upper)) => {
                    info!(
                        name = row.name.as_str(),
                        against = row.against.as_str(),
                        how = row.how,
                        days = row.days,
                        mean,
                        lower,
                        upper,
                        better = row.better,
                        "compared"
                    );
                }
                _ => {
                    info!(
                        name = row.name.as_str(),
                        against = row.against.as_str(),
                        how = row.how,
                        days = row.days,
                        better = row.better,
                        "compared"
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn way(how: &'static str, days: usize, lower: Option<f64>) -> Way {
        Way {
            how,
            days,
            mean: lower.map(|_| 0.1),
            lower,
            upper: lower.map(|_| 0.2),
        }
    }

    #[test]
    fn better_in_one_way_only_gives_zero() {
        let ways = [way("lived", 10, Some(0.1)), way("tried", 10, Some(-0.1))];
        assert_eq!(decide(&ways), 0);
    }

    #[test]
    fn better_in_both_gives_one() {
        let ways = [way("lived", 10, Some(0.1)), way("tried", 10, Some(0.2))];
        assert_eq!(decide(&ways), 1);
    }

    #[test]
    fn too_few_lived_days_gives_zero_and_the_tried_line_is_still_there() {
        let ways = [way("lived", 1, None), way("tried", 10, Some(0.2))];
        let rows = compared_rows("other", "name", &ways);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].how, rows[0].days, rows[0].mean, rows[0].better),
            ("lived", 1, None, 0)
        );
        assert_eq!((rows[1].how, rows[1].days, rows[1].better), ("tried", 10, 0));
        assert!(rows[1].lower.is_some());
    }
}
