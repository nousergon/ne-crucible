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

fn copied_day(tag: &str) -> std::path::PathBuf {
    let folder = std::env::temp_dir().join(format!("ne-crucible-{}-{}-{tag}", std::process::id(), day::DAY));
    let _ = std::fs::remove_dir_all(&folder);
    day::write(&folder);
    folder
}

fn change_book(folder: &std::path::Path, change: impl FnOnce(&mut serde_json::Value)) {
    let path = folder.join("result_order_book.json");
    let mut book: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    change(&mut book);
    std::fs::write(&path, serde_json::to_vec(&book).unwrap()).unwrap();
}

fn row_mut<'a>(book: &'a mut serde_json::Value, ticker: &str) -> &'a mut serde_json::Value {
    book["rows"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["ticker"] == ticker)
        .unwrap()
}

fn compare_day(folder: &std::path::Path) -> recorded::Comparison {
    let record = recorded::read(folder).unwrap();
    let day = Day {
        stocks: &record.stocks,
        settings: &record.settings,
        cost: record.recipe.cost,
        notional: record.notional,
        buying: record.buying,
    };
    let book = day.build(&Risk::new(&record.returns).unwrap()).unwrap();
    recorded::compare(&record, &book.weights)
}

#[test]
fn an_order_two_shares_off_is_not_same_and_names_the_ticker_with_both_counts() {
    let folder = copied_day("two-shares-off");
    change_book(&folder, |book| {
        row_mut(book, "AAA")["trade_shares"] = serde_json::json!(-1998);
    });
    let comparison = compare_day(&folder);
    assert!(!comparison.same(), "{}", comparison.differences.join("; "));
    assert!(
        comparison
            .differences
            .iter()
            .any(|difference| difference.contains("AAA")
                && difference.contains("-2000")
                && difference.contains("-1998")),
        "{}",
        comparison.differences.join("; ")
    );
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn an_order_one_share_off_is_still_same() {
    let folder = copied_day("one-share-off");
    change_book(&folder, |book| {
        row_mut(book, "AAA")["trade_shares"] = serde_json::json!(-1999);
    });
    let comparison = compare_day(&folder);
    assert!(comparison.same(), "{}", comparison.differences.join("; "));
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn an_extra_recorded_order_for_an_untraded_name_is_not_same() {
    let folder = copied_day("extra-order");
    change_book(&folder, |book| {
        book["rows"].as_array_mut().unwrap().push(serde_json::json!({
            "ticker": "DDD",
            "action": "buy",
            "alpha_rank": null,
            "target_weight": 0.0,
            "trade_shares": 100,
            "previous_shares": 0,
            "previous_weight": 0.0,
            "share_price_usd": 10.0,
            "held_sessions": null
        }));
    });
    let comparison = compare_day(&folder);
    assert!(!comparison.same(), "{}", comparison.differences.join("; "));
    std::fs::remove_dir_all(&folder).unwrap();
}
