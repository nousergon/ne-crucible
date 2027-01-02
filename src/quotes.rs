//! The prices of now, from a file that somebody else replaces about every minute with what ne-data's `quotes --names` prints.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    time::{Duration, SystemTime},
};

use serde::Deserialize;

use crate::{
    broker::journal,
    calendar::Date,
    orders::{ByName, is_price},
};

/// Prices that nobody has renewed for so long aren't those of now.
const OLD: Duration = Duration::from_secs(300);

#[derive(Deserialize)]
struct Quotes {
    quotes: BTreeMap<String, Quote>,
}

#[derive(Deserialize)]
struct Quote {
    last: f64,
    day: Date,
    /// ne-data doubts it.
    #[serde(default)]
    suspect: bool,
}

/// The names that have a price of now, on `day`. None at all if the file isn't there, is old or can't be read: the next one
/// may be fine. With them comes how old the file is. Before its first trade of the day a name has the price of another one, which doesn't count.
pub fn now(file: &Path, day: Date) -> (Duration, ByName<f64>) {
    let written = fs::metadata(file).and_then(|of| of.modified());
    let age = written.map_or(OLD, |at| SystemTime::now().duration_since(at).unwrap_or_default());
    if age >= OLD {
        return (age, ByName::new());
    }
    let read = journal::text(file).and_then(|text| serde_json::from_slice::<Quotes>(&text).ok());
    let all = read.map(|of| of.quotes).unwrap_or_default();
    let good = all
        .into_iter()
        .filter(|(_, of)| of.day == day && !of.suspect && is_price(of.last));
    (age, good.map(|(name, of)| (name, of.last)).collect())
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    #[test]
    fn a_price_of_another_day_a_doubtful_one_or_one_that_nobody_renews_counts() {
        let file = std::env::temp_dir().join(format!("ne-crucible-quotes-{}", uuid::Uuid::new_v4()));
        let day = Date::parse("2026-03-04").unwrap();
        assert!(now(&file, day).1.is_empty());
        let text = r#"{"quotes": {"GOOD": {"last": 5.0, "day": "2026-03-04"}, "OLD": {"last": 5.0, "day": "2026-03-03"},
            "DOUBT": {"last": 5.0, "day": "2026-03-04", "suspect": true}, "ZERO": {"last": 0.0, "day": "2026-03-04"}}}"#;
        fs::write(&file, text).unwrap();
        assert_eq!(now(&file, day).1, [("GOOD".to_owned(), 5.0)].into());
        let open = File::options().write(true).open(&file).unwrap();
        open.set_modified(SystemTime::now() - OLD / 2).unwrap();
        assert!(now(&file, day).0 >= OLD / 2);
        open.set_modified(SystemTime::now() - OLD).unwrap();
        assert!(now(&file, day).1.is_empty());
        fs::write(&file, "{").unwrap();
        assert!(now(&file, day).1.is_empty());
        fs::remove_file(file).unwrap();
    }
}
