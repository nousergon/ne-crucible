mod day;

use ne_crucible::{portfolio::Day, recorded, risk::Risk};

#[test]
fn an_invented_recorded_day_reads_and_compares_same() {
    let folder = std::env::temp_dir().join(format!("ne-crucible-{}-{}", std::process::id(), day::DAY));
    let _ = std::fs::remove_dir_all(&folder);
    day::write(&folder);
    let record = recorded::read(&folder).unwrap();
    let day = Day {
        stocks: &record.stocks,
        settings: &record.settings,
        cost: record.recipe.cost,
        notional: record.notional,
        buying: record.buying,
    };
    let book = day.build(&Risk::new(&record.returns).unwrap()).unwrap();
    let comparison = recorded::compare(&record, &book.weights);
    assert!(comparison.same(), "{}", comparison.differences.join("; "));
    std::fs::remove_dir_all(&folder).unwrap();
}
