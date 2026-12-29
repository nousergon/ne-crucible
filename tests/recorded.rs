mod day;

use std::{fs, path::Path};

use ne_crucible::{
    Fault,
    portfolio::Day,
    recorded::{self, Comparison},
    risk::Risk,
};

fn compare(folder: &Path) -> Result<Comparison, Fault> {
    let record = recorded::read(folder)?;
    let day = Day {
        stocks: &record.stocks,
        settings: &record.settings,
        cost: record.recipe.cost,
        notional: record.notional,
        buying: record.buying,
    };
    Ok(recorded::compare(&record, &day.build(&Risk::new(&record.returns)?)?))
}

#[test]
fn an_invented_recorded_day_reads_and_compares_same() {
    let folder = std::env::temp_dir().join(format!("ne-crucible-{}-{}", std::process::id(), day::DAY));
    let _ = fs::remove_dir_all(&folder);
    day::write(&folder);
    let comparison = compare(&folder).unwrap();
    assert!(comparison.same(), "{}", comparison.differences.join("; "));

    // The day leaves nothing out. One that says otherwise isn't the same, and one that says only a part isn't read.
    let book = folder.join("result_order_book.json");
    let whole = fs::read_to_string(&book).unwrap();
    let kept = |names: &str| format!(r#""rebalance_band": {{"held": [{names}]}}, "#);
    let put_off = |names: &str| format!(r#""aim_adjustment": {{"entries_deferred": [{names}]}}, "#);
    for (said, same) in [
        (kept("") + &put_off(""), Some(true)),
        (kept(r#"{"ticker": "AAA"}"#) + &put_off(""), Some(false)),
        (kept("") + &put_off(r#""CCC""#), Some(false)),
        (kept(""), None),
        (put_off(""), None),
    ] {
        fs::write(
            &book,
            whole.replace(r#""solved": {"#, &format!(r#""solved": {{{said}"#)),
        )
        .unwrap();
        assert_eq!(compare(&folder).ok().map(|of| of.same()), same, "{said}");
    }
    fs::remove_dir_all(&folder).unwrap();
}
