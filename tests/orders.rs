//! Runs invented cases through the order part. The expected answers come from the trader that the rules were taken
//! from. A case has only what differs from `common`, and its name says what goes wrong if it fails.

use std::collections::BTreeMap;

use ne_crucible::{
    orders::{Again, Inputs, Order, Refused, Side, buy_again, plan},
    small_order::{LeftOut, Small, small_order},
    stops::{Holdings, stops},
    timing::{Moments, Seen, Time, Timing},
    trading_day::{Go, TradingDay, Waiting},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// Asks for the answer to each case, and names every case that got another one.
fn run(cases: &str, count: usize, answer: impl Fn(&Value) -> Value) {
    let file: Value = serde_json::from_str(cases).unwrap();
    let list = file["cases"].as_array().unwrap();
    assert_eq!(list.len(), count);
    let mut wrong = Vec::new();
    for case in list {
        let mut whole = file["common"].clone();
        for (key, value) in case.as_object().unwrap() {
            whole[key] = value.clone();
        }
        let found = answer(&whole);
        if found != case["expected"] {
            wrong.push(format!("{}: {found} instead of {}", case["name"], case["expected"]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn read<T: DeserializeOwned>(case: &Value) -> T {
    serde_json::from_value(case.clone()).unwrap()
}

/// The cases leave out what is empty. The code does not, so that nothing is forgotten in silence.
fn inputs(case: &Value) -> Inputs {
    let mut whole = json!({"ours": [], "unbanded": [], "forced": [], "no_buys": false, "closes": {}});
    for (key, value) in case.as_object().unwrap() {
        whole[key] = value.clone();
    }
    read(&whole)
}

fn side(side: Side) -> &'static str {
    match side {
        Side::Buy => "buy",
        Side::Sell => "sell",
    }
}

fn row(order: &Order) -> Value {
    json!([order.name, side(order.side), order.shares])
}

#[test]
fn weights_become_other_orders_than_the_trader_makes() {
    run(include_str!("orders/plan.json"), 32, |case| match plan(&inputs(case)) {
        Ok(plan) => {
            let at_once: Vec<&String> = plan.orders[..plan.at_once].iter().map(|order| &order.name).collect();
            json!({"orders": plan.orders.iter().map(row).collect::<Vec<_>>(), "at_once": at_once})
        }
        Err(refused) => json!({"refused": refused.to_string().split(':').next()}),
    });
}

#[test]
fn money_or_a_limit_that_is_no_number_sells_or_buys_everything() {
    let case = json!({"money": 1000.0, "band": 0.02, "max_order": 500.0, "max_session": 900.0, "gap": 0.2,
        "weights": {"AAA": 0.1}, "held": {"AAA": 10}, "prices": {"AAA": 10.0}});
    let good = inputs(&case);
    let refuses = |what, bad: Inputs| assert_eq!(plan(&bad), Err(Refused::NotUsable(what)));
    let of = || good.clone();
    for n in [f64::NAN, f64::INFINITY, -1.0] {
        refuses("band", Inputs { band: n, ..of() });
        refuses("max_order", Inputs { max_order: n, ..of() });
        refuses("max_session", Inputs { max_session: n, ..of() });
    }
    for n in [f64::NAN, f64::INFINITY, -1.0, 0.0] {
        refuses("money", Inputs { money: n, ..of() });
        refuses("gap", Inputs { gap: n, ..of() });
    }
    assert!(plan(&Inputs { band: 0.0, ..of() }).is_ok());
    let mut bad = good;
    bad.weights.insert("AAA".into(), f64::NAN);
    assert!(matches!(plan(&bad), Err(Refused::OverALimit(_))));
}

#[test]
fn a_price_or_a_holding_of_zero_counts_as_one() {
    let of = inputs(
        &json!({"money": 1000.0, "band": 0.02, "max_order": 500.0, "max_session": 900.0, "gap": 0.2,
        "weights": {"AAA": 1.0, "BBB": 0.0}, "held": {"AAA": 100, "BBB": 0, "CCC": 0},
        "prices": {"AAA": 10.0, "BBB": 1.0}, "closes": {"BBB": 9.0}, "forced": ["BBB"]}),
    );
    // The whole book is in one name and nothing changes. The other two aren't held.
    assert!(plan(&of).unwrap().orders.is_empty());
    for price in [0.0, f64::NAN, f64::INFINITY] {
        let mut bad = of.clone();
        bad.prices.insert("AAA".into(), price);
        assert_eq!(plan(&bad), Err(Refused::NoPrice("AAA".into())), "{price}");
    }
}

#[test]
fn the_small_order_of_a_quiet_day_is_another() {
    run(include_str!("orders/sign_of_life.json"), 14, |case| {
        let mut left = case.clone();
        if left.get("buy_multiplier").is_none() {
            left["buy_multiplier"] = json!(1.0);
        }
        match small_order(&inputs(case), &read::<LeftOut>(&left)).unwrap() {
            Small::NotNeeded => json!("not needed"),
            Small::Nothing => json!("none"),
            Small::Taken(plan) => row(&plan.orders[0]),
        }
    });
}

#[test]
fn money_that_came_free_buys_something_else() {
    run(include_str!("orders/again.json"), 10, |case| {
        let orders = buy_again(&read::<Again>(case)).unwrap();
        orders.iter().map(|order| json!([order.name, order.shares])).collect()
    });
    let unknown: Again = read(
        &json!({"money": 1000.0, "weights": {"AAA": 0.1}, "held": {}, "prices": {"AAA": 10.0},
        "free": 100.0, "band": 0.02, "max_order": 500.0, "not": []}),
    );
    let unknown = Again {
        free: f64::NAN,
        ..unknown
    };
    assert_eq!(buy_again(&unknown), Err(Refused::NotUsable("free")));
}

fn time(text: &str) -> Time {
    let parts: Vec<Time> = text.split(':').map(|part| part.parse().unwrap()).collect();
    parts[0] * 3600 + parts[1] * 60 + parts.get(2).unwrap_or(&0)
}

fn timing(case: &Value) -> Timing {
    let mut set = case.clone();
    for key in ["near_price_from", "all_from"] {
        set[key] = json!(time(case[key].as_str().unwrap()));
    }
    let at = |key: &str| time(case[key].as_str().unwrap());
    Timing::new(read::<Moments>(&set), at("open"), at("close")).unwrap()
}

#[test]
fn an_order_goes_at_another_moment() {
    run(include_str!("orders/timing.json"), 31, |case| {
        let at = time(case["at"].as_str().unwrap());
        let sized = case["sized"].as_f64().unwrap();
        json!(timing(case).reason(read(&case["side"]), at, sized, &read::<Seen>(case)))
    });
}

#[test]
fn settings_without_sense_are_used() {
    let good = Moments {
        near_price_from: time("14:00"),
        all_from: time("15:00"),
        from_high: 0.1,
        above_support: 0.1,
        from_low: 0.1,
        near_price: 0.1,
    };
    let new = |set: Moments, open: &str, close: &str| Timing::new(set, time(open), time(close));
    assert!(new(good.clone(), "09:30", "16:00").is_ok());
    let bad = |change: fn(&mut Moments)| {
        let mut set = good.clone();
        change(&mut set);
        assert!(new(set, "09:30", "16:00").is_err());
    };
    bad(|set| set.from_high = -0.1);
    bad(|set| set.above_support = 1.1);
    bad(|set| set.from_low = f64::NAN);
    bad(|set| set.near_price = 2.0);
    bad(|set| set.near_price_from = set.all_from);
    bad(|set| set.all_from = time("16:00"));
    // So short a day has no place for the settings' times.
    assert!(new(good, "09:30", "11:30").is_err());
}

type Row = (String, Side, u64, f64);

#[test]
fn a_day_of_orders_takes_another_course() {
    run(include_str!("orders/session.json"), 11, |case| {
        let orders = read::<Vec<Row>>(&case["orders"]).into_iter();
        let orders = orders.map(|(name, side, shares, sized)| Waiting {
            order: Order { name, side, shares },
            sized,
            support: None,
        });
        let number = |key: &str| case[key].as_f64().unwrap();
        let (cash, max_order, max_session) = (number("cash"), number("max_order"), number("max_session"));
        let mut day = TradingDay::new(timing(case), cash, max_order, max_session, orders.collect()).unwrap();
        let fills: BTreeMap<String, Option<f64>> = read(&case["fills"]);
        let fill = |day: &mut TradingDay, gone: &[Go]| {
            for Go { order, .. } in gone {
                if let Some(Some(price)) = fills.get(&order.name) {
                    day.fill(&order.name, order.shares, *price).unwrap();
                }
            }
        };
        let mut minutes = Vec::new();
        for (at, prices) in read::<Vec<(String, BTreeMap<String, f64>)>>(&case["polls"]) {
            let mut gone = day.sells(time(&at), prices);
            fill(&mut day, &gone);
            let buys = day.buys().unwrap();
            fill(&mut day, &buys);
            gone.extend(buys);
            let rows = gone.iter().map(|go| {
                let order = &go.order;
                json!([order.name, side(order.side), order.shares, go.reason])
            });
            minutes.push(rows.collect::<Value>());
        }
        json!(minutes)
    });
}

#[test]
fn the_stops_at_the_broker_are_others() {
    run(include_str!("orders/stops.json"), 12, |case| {
        let changes = stops(&read::<Holdings>(case)).unwrap();
        let place = changes
            .place
            .iter()
            .map(|stop| json!([stop.name, stop.shares, stop.price]));
        json!({"cancel": changes.cancel, "place": place.collect::<Vec<_>>(), "without": changes.without})
    });
}
