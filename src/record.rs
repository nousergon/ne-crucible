//! The evening's check record for a console, from the lines that `evening`, `book`, `spread` and `inputs` write. Those
//! lines are the commands' output, which their tests hold them to, so the record reads nothing else.

use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Map, Value, json};

use crate::{Fault, calendar::Date, evening::SHOWN};

/// What a line says, without what every line has.
fn said(line: &Value) -> Option<(&str, Map<String, Value>)> {
    let Value::Object(fields) = line else { return None };
    let message = fields.get("message")?.as_str()?;
    let mut fields = fields.clone();
    for common in ["timestamp", "level", "message", "target", "spans", "span"] {
        fields.remove(common);
    }
    Some((message, fields))
}

fn percent(number: Option<&Value>) -> String {
    number.and_then(Value::as_f64).map_or_else(
        || "not known".to_owned(),
        |number| format!("{}", (number * 10000.0).round() / 100.0),
    )
}

fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => "not known".to_owned(),
        Some(other) => other.to_string(),
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ`.
fn utc(seconds: i64) -> Result<String, Fault> {
    let day = Date::parse("1970-01-01")?.days_later(seconds.div_euclid(86_400));
    let second = seconds.rem_euclid(86_400);
    Ok(format!(
        "{day}T{:02}:{:02}:{:02}Z",
        second / 3600,
        second / 60 % 60,
        second % 60
    ))
}

fn now() -> Result<String, Fault> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Fault::Input("the clock is before 1970".into()))?
        .as_secs();
    utc(i64::try_from(seconds).map_err(|_| Fault::Input("the clock is too far ahead".into()))?)
}

/// In the form of every check record of the fleet. What is said once an evening is of the newest day; a stock or a
/// sector has rows of its own. An input that broke is a finding for as long as its day is among the newest ones said.
/// So is whatever keeps the record from being whole: a command that failed, a line that isn't ours, or an evening that
/// said no day at all. Missing is unknown, never healthy.
pub fn record(output: &str) -> Result<Value, Fault> {
    let parsed: Vec<Option<Value>> = output
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).ok().filter(|line| said(line).is_some()))
        .collect();
    let unreadable = parsed.iter().filter(|line| line.is_none()).count();
    let lines: Vec<Value> = parsed.into_iter().flatten().collect();
    let said: Vec<_> = lines.iter().filter_map(said).collect();
    let of = |message: &str| -> Vec<Map<String, Value>> {
        said.iter()
            .filter(|(said, _)| *said == message)
            .map(|(_, fields)| fields.clone())
            .collect()
    };
    let first = |message: &str| -> Map<String, Value> {
        let mut first = of(message).into_iter().next().unwrap_or_default();
        first.remove("days");
        first
    };
    let day = |row: &Map<String, Value>| row.get("day").and_then(Value::as_str).map(str::to_owned);
    let (days, book) = (of("in the archive"), of("in the book"));
    let inputs: Vec<_> = of("the inputs of a day")
        .into_iter()
        .map(|mut row| {
            row.remove("since");
            row
        })
        .collect();
    let (newest, ended) = (days.first(), book.first());
    let ended_day = ended.and_then(day);
    let both = days
        .iter()
        .find(|row| row.get("alike").is_some_and(|alike| !alike.is_null()));
    let (so_far, market) = (first("the book so far"), first("beside the market"));

    let mut findings = Vec::new();
    for line in lines.iter().filter(|line| line["level"] == "ERROR") {
        let what = line
            .get("error")
            .or_else(|| line.get("fault"))
            .or_else(|| line.get("message"));
        findings.push(json!({"key": "failed", "detail": text(what)}));
    }
    if unreadable > 0 {
        findings.push(json!({"key": "lines", "detail": format!("{unreadable} lines are not a command's JSON line")}));
    }
    if days.is_empty() {
        findings.push(json!({"key": "archive", "detail": "no day of the archive was said"}));
    }
    let whole = findings.len();
    for row in of("an input has more gaps") {
        findings.push(json!({
            "key": format!("{} {}", text(row.get("column")), text(row.get("day"))),
            "detail": format!("{}% of the stocks lack it, {}% on {}", percent(row.get("today")), percent(row.get("before")), text(row.get("since"))),
        }));
    }
    for row in of("an input has one value for all stocks") {
        findings.push(json!({
            "key": format!("{} {}", text(row.get("column")), text(row.get("day"))),
            "detail": format!("all stocks have the same value, unlike on {}", text(row.get("since"))),
        }));
    }

    let mut figures = so_far.clone();
    figures.extend(market.clone());
    figures.extend(first("how the book is spread"));
    figures.insert("day".into(), json!(ended_day));
    let with_day = |row: &Map<String, Value>, of: &[Map<String, Value>]| {
        of.iter()
            .find(|other| day(other) == day(row))
            .cloned()
            .unwrap_or_default()
    };
    let mut rows: Vec<Value> = days
        .iter()
        .map(|row| {
            let mut row = row.clone();
            row.extend(with_day(&row, &book));
            row.extend(with_day(&row, &inputs));
            if day(&row).is_some() && day(&row) == ended_day {
                row.extend(figures.clone());
            }
            Value::Object(row)
        })
        .collect();
    let mut made: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for row in of("made by a stock") {
        let stock = text(row.get("stock"));
        let kind = if row.get("since").and_then(Value::as_str).map(str::to_owned) == ended_day {
            "made"
        } else {
            "made_so_far"
        };
        let entry = made.entry(stock.clone()).or_insert_with(|| {
            let mut entry = Map::new();
            entry.insert("day".into(), json!(ended_day));
            entry.insert("stock".into(), json!(stock));
            entry
        });
        entry.insert(kind.into(), row.get("dollars").cloned().unwrap_or(Value::Null));
    }
    rows.extend(made.into_values().map(Value::Object));
    rows.extend(of("in a sector").into_iter().map(|mut row| {
        row.insert("day".into(), json!(ended_day));
        Value::Object(row)
    }));

    let field = |row: Option<&Map<String, Value>>, name: &str| text(row.and_then(|row| row.get(name)));
    let alike = both
        .and_then(|row| row.get("alike"))
        .and_then(Value::as_f64)
        .map_or_else(
            || "not known".to_owned(),
            |alike| format!("{}", (alike * 10000.0).round() / 10000.0),
        );
    let worth = ended
        .and_then(|row| row.get("worth"))
        .and_then(Value::as_f64)
        .map_or_else(|| "not known".to_owned(), |worth| format!("{}", worth.round()));
    let mut summary = format!(
        "newest day {} with {} stocks; on {} ranked like today's engine: {alike} of 1 over {} stocks; the book is worth {worth} dollars after {}, in {} stocks",
        field(newest, "day"),
        field(newest, "stocks"),
        field(both, "day"),
        field(both, "stocks_in_both"),
        field(ended, "day"),
        field(ended, "holdings"),
    );
    if so_far.get("total").is_some_and(|total| !total.is_null()) {
        let benchmark = match market.get("market_total") {
            Some(total) if !total.is_null() => format!("{}%", percent(Some(total))),
            _ => "is unknown".to_owned(),
        };
        summary += &format!(
            "; it made {}% so far, its benchmark {benchmark}",
            percent(so_far.get("total"))
        );
    }
    if findings.len() > whole {
        summary += &format!(
            "; the model's inputs broke {} times in {SHOWN} days",
            findings.len() - whole
        );
    }
    if whole > 0 {
        summary += &format!(
            "; the record is not whole: {}",
            findings[..whole]
                .iter()
                .map(|one| format!("{}: {}", text(one.get("key")), text(one.get("detail"))))
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    let ran = now()?;
    Ok(json!({
        "schema_version": 1, "check_id": "ne-crucible-scores", "label": "Scores and book of the new Crucible",
        "ran_at": ran, "status": if findings.is_empty() { "ok" } else { "attention" },
        "cadence_minutes": 1440, "deep_link": null, "findings": findings, "generated_utc": ran,
        "rows": rows, "summary": summary,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENING: &str = r#"{"message":"in the archive","day":"2026-12-31","stocks":480,"alike":null,"stocks_in_both":null,"spans":[{"id":"r"}]}
{"message":"in the archive","day":"2026-12-30","stocks":479,"alike":0.99912,"stocks_in_both":470}
{"message":"in the book","day":"2026-12-31","worth":100523.6,"holdings":20}
{"message":"the book so far","days":2,"total":0.005236}
{"message":"beside the market","days":2,"market_total":null}
{"message":"made by a stock","since":"2026-12-30","stock":"AAA","dollars":50}
{"message":"made by a stock","since":"2026-12-31","stock":"AAA","dollars":20}
{"message":"how the book is spread","day":"2026-12-31","invested":0.9}
{"message":"in a sector","sector":"Tech","weight":0.3}
{"level":"WARN","message":"an input has more gaps","day":"2026-12-31","since":"2026-12-30","column":"mom_20","before":0.01,"today":0.0512}"#;

    fn rows<'a>(record: &'a Value, table: &str) -> Vec<&'a Value> {
        record["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row.get(table).is_some())
            .collect()
    }

    #[test]
    fn the_newest_day_of_the_book_carries_the_evening_figures() {
        let record = record(EVENING).unwrap();
        let days = rows(&record, "stocks");
        assert_eq!(days[0]["worth"], 100523.6);
        assert_eq!(
            (days[0]["invested"].as_f64(), days[0]["total"].as_f64()),
            (Some(0.9), Some(0.005236))
        );
        assert!(days[1].get("worth").is_none());
        let made = rows(&record, "stock");
        assert_eq!(made.len(), 1);
        assert_eq!(
            (made[0]["made"].as_i64(), made[0]["made_so_far"].as_i64()),
            (Some(20), Some(50))
        );
        assert_eq!(rows(&record, "sector")[0]["day"], "2026-12-31");
        assert!(
            record["summary"]
                .as_str()
                .unwrap()
                .contains("on 2026-12-30 ranked like today's engine: 0.9991 of 1 over 470")
        );
        assert!(
            record["summary"]
                .as_str()
                .unwrap()
                .contains("it made 0.52% so far, its benchmark is unknown")
        );
    }

    #[test]
    fn a_broken_input_asks_for_attention() {
        let record = record(EVENING).unwrap();
        assert_eq!(record["status"], "attention");
        assert_eq!(
            record["findings"],
            json!([{"key": "mom_20 2026-12-31", "detail": "5.12% of the stocks lack it, 1% on 2026-12-30"}])
        );
    }

    #[test]
    fn an_evening_without_a_day_to_compare_still_has_a_record() {
        let record = record(r#"{"message":"in the archive","day":"2026-12-31","stocks":480,"alike":null}"#).unwrap();
        assert_eq!(record["status"], "ok");
        assert!(
            record["summary"]
                .as_str()
                .unwrap()
                .contains("on not known ranked like today's engine: not known of 1")
        );
    }

    #[test]
    fn a_failed_command_or_a_stray_line_is_no_healthy_record() {
        let failed = record(
            r#"{"message":"in the archive","day":"2026-12-31","stocks":480}
{"level":"ERROR","message":"the inputs of a day can't be compared","fault":"no features"}
half a line"#,
        )
        .unwrap();
        assert_eq!(failed["status"], "attention");
        let keys: Vec<_> = failed["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|one| one["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["failed", "lines"]);
        assert_eq!(record("").unwrap()["findings"][0]["key"], "archive");
    }

    #[test]
    fn the_time_is_written_in_utc() {
        assert_eq!(utc(1_767_225_661).unwrap(), "2026-01-01T00:01:01Z");
    }
}
