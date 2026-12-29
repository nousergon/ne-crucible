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
    // So near a stop would sell what hasn't fallen at all.
    refuses("gap", Inputs { gap: 1e-9, ..of() });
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
fn a_buy_that_will_not_go_holds_back_a_sell() {
    let of = |more: Value| {
        let mut whole = json!({"money": 1000.0, "band": 0.02, "max_order": 500.0, "max_session": 300.0, "gap": 0.2,
            "weights": {"AAA": 0.0, "BBB": 0.4}, "held": {"AAA": 30}, "prices": {"AAA": 10.0, "BBB": 10.0}});
        for (key, value) in more.as_object().unwrap() {
            whole[key] = value.clone();
        }
        plan(&inputs(&whole)).map(|plan| plan.orders.iter().map(row).collect::<Value>())
    };
    assert!(matches!(of(json!({})), Err(Refused::OverALimit(_))));
    assert_eq!(of(json!({"no_buys": true})), Ok(json!([["AAA", "sell", 30]])));
    // Nor does a stop count against the limit, and it needs no other price than its own.
    let gone = json!({"weights": {"BBB": 0.3}, "ours": ["AAA"], "closes": {"AAA": 20.0}, "live": {"AAA": 9.0},
        "prices": {"BBB": 10.0}});
    assert_eq!(of(gone), Ok(json!([["AAA", "sell", 30], ["BBB", "buy", 30]])));
}

/// Each of these lies exactly on a limit in decimals and just beside it in the computer.
#[test]
fn a_limit_that_is_met_exactly_counts_as_missed() {
    let of = inputs(
        &json!({"money": 10050.0, "band": 0.02, "max_order": 1005.0, "max_session": 1005.0, "gap": 0.2,
        "weights": {"AAA": 0.1, "BBB": 0.0}, "held": {"BBB": 10}, "prices": {"AAA": 10.05, "BBB": 8.08},
        "closes": {"BBB": 10.10}}),
    );
    let orders: Vec<Value> = plan(&of).unwrap().orders.iter().map(row).collect();
    assert_eq!(orders, [json!(["BBB", "sell", 10]), json!(["AAA", "buy", 100])]);

    let set = json!({"open": "09:30", "close": "16:00", "near_price_from": "14:00", "all_from": "15:00",
        "from_high": 0.03, "above_support": 0.02, "from_low": 0.03, "near_price": 0.015});
    let reason = |side, at, sized, last, high, low, support| {
        let seen = Seen {
            last: Some(last),
            high,
            low,
            support,
        };
        json!(timing(&set).reason(side, time(at), sized, &seen))
    };
    assert_eq!(
        reason(Side::Buy, "10:00", 12.0, 11.64, Some(12.0), None, None),
        "fell from high"
    );
    assert_eq!(
        reason(Side::Buy, "10:00", 1.0, 1.122, None, None, Some(1.1)),
        "near support"
    );
    assert_eq!(
        reason(Side::Sell, "10:00", 1.1, 1.133, None, Some(1.1), None),
        "rose from low"
    );
    assert_eq!(reason(Side::Buy, "14:00", 1.2, 1.218, None, None, None), "near price");
    assert_eq!(reason(Side::Sell, "14:00", 1.4, 1.379, None, None, None), "near price");

    let held = json!({"day": "2026-03-06", "below": 0.2, "held": {"AAA": 1}, "prices": {"AAA": 10.35},
        "other_sells": {}, "stops": []});
    assert_eq!(stops(&read(&held)).unwrap().place[0].price, 8.28);
}

#[test]
fn a_stop_is_placed_at_the_price_or_at_nothing() {
    for below in [0.0, 1e-9, 1.0, f64::NAN] {
        let of = json!({"day": "", "below": 0.5, "held": {}, "prices": {}, "other_sells": {}, "stops": []});
        let of = Holdings { below, ..read(&of) };
        assert!(stops(&of).is_err(), "{below}");
    }
}

#[test]
fn the_small_order_of_a_quiet_day_is_another() {
    run(include_str!("orders/sign_of_life.json"), 14, |case| {
        let mut left = json!({"buy_multiplier": 1.0, "band_least": 1000.0});
        for (key, value) in case.as_object().unwrap() {
            left[key] = value.clone();
        }
        match small_order(&inputs(case), &read::<LeftOut>(&left)).unwrap() {
            Small::NotNeeded => json!("not needed"),
            Small::Nothing => json!("none"),
            Small::Taken(plan) => row(&plan.orders[0]),
        }
    });
    // The holding is a step below its weight, so its order would close that gap too and be larger than allowed.
    let behind = json!({"money": 100000.0, "band": 0.02, "max_order": 30000.0, "max_session": 90000.0, "gap": 0.2,
        "weights": {"AAA": 0.1}, "held": {"AAA": 90}, "prices": {"AAA": 100.0}, "put_off": {}, "band_least": 1000.0,
        "inside_band": {"AAA": 0.015}, "cash": 0.9, "cash_kept": 0.0, "largest": 0.5, "eligible": ["AAA"],
        "forecasts": {"AAA": 0.1}, "buy_multiplier": 1.0});
    assert_eq!(small_order(&inputs(&behind), &read(&behind)), Ok(Small::Nothing));
    // The computer finds a bit less for the first of two equal steps.
    let mut equal = behind.clone();
    equal["held"] = json!({"AAA": 100, "BBB": 100});
    equal["weights"] = json!({"AAA": 0.1, "BBB": 0.1});
    equal["prices"] = json!({"AAA": 100.0, "BBB": 100.0});
    equal["inside_band"] = json!({"AAA": -0.015, "BBB": -(0.315 - 0.3)});
    let Ok(Small::Taken(plan)) = small_order(&inputs(&equal), &read(&equal)) else {
        panic!("no order");
    };
    assert_eq!(plan.orders[0].name, "AAA");
    // Above 1 it would lift the most that one name may weigh.
    let lifted = LeftOut {
        buy_multiplier: 1.1,
        ..read(&behind)
    };
    let refused = Err(Refused::NotUsable("buy_multiplier"));
    assert_eq!(small_order(&inputs(&behind), &lifted), refused);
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
fn half_a_fill_above_the_price_leaves_too_much_money() {
    let set = json!({"open": "09:30", "close": "16:00", "near_price_from": "14:00", "all_from": "15:00",
        "from_high": 0.1, "above_support": 0.1, "from_low": 0.1, "near_price": 0.1});
    let buy = |name: &str, shares| Waiting {
        order: Order {
            name: name.into(),
            side: Side::Buy,
            shares,
        },
        sized: 100.0,
        support: None,
    };
    let new = |cash, max_session, orders| TradingDay::new(timing(&set), cash, 9000.0, max_session, orders).unwrap();
    for (cash, session) in [(1500.0, 9000.0), (9000.0, 1500.0)] {
        let mut day = new(cash, session, vec![buy("AAA", 10), buy("BBB", 10)]);
        assert!(day.buys().is_err(), "the sells of the minute weren't asked for");
        day.sells(time("14:00"), BTreeMap::from([("AAA".into(), 100.0)]));
        assert_eq!(day.buys().unwrap().len(), 1);
        assert!(day.fill("BBB", 1, 100.0).is_err() && day.fill("AAA", 11, 100.0).is_err());
        day.fill("AAA", 5, 120.0).unwrap();
        // Five shares cost 600, and five more may cost 500: 400 of the 1500 are left.
        day.sells(time("15:00"), BTreeMap::new());
        let last: Vec<u64> = day.buys().unwrap().iter().map(|go| go.order.shares).collect();
        assert_eq!(last, [4]);
    }
    // The other five get dearer too: 600 and 600 of 1500.
    let mut day = new(1500.0, 9000.0, vec![buy("AAA", 10), buy("BBB", 10)]);
    day.sells(time("14:00"), BTreeMap::from([("AAA".into(), 100.0)]));
    day.buys().unwrap();
    day.fill("AAA", 5, 120.0).unwrap();
    day.sells(time("15:00"), BTreeMap::from([("AAA".into(), 120.0)]));
    assert_eq!(day.buys().unwrap()[0].order.shares, 3);
    // A sell that waits keeps room for what it is worth now, not for what it was worth when its shares were counted.
    let mut sell = buy("AAA", 10);
    sell.order.side = Side::Sell;
    let mut day = new(9000.0, 2000.0, vec![sell, buy("BBB", 10)]);
    day.sells(time("10:00"), BTreeMap::from([("AAA".into(), 120.0)]));
    day.buys().unwrap();
    day.sells(time("14:00"), BTreeMap::from([("BBB".into(), 100.0)]));
    assert_eq!(day.buys().unwrap()[0].order.shares, 8);
    assert!(TradingDay::new(timing(&set), f64::NAN, 1.0, 1.0, vec![]).is_err());
    assert!(TradingDay::new(timing(&set), 1.0, f64::NAN, 1.0, vec![]).is_err());
    assert!(TradingDay::new(timing(&set), 1.0, 1.0, 1.0, vec![buy("AAA", 1), buy("AAA", 1)]).is_err());
}

/// Money for ten shares at 100, and a buy of ten that waits.
fn day_with_a_buy(cash: f64, max_session: f64) -> TradingDay {
    let set = json!({"open": "09:30", "close": "16:00", "near_price_from": "14:00", "all_from": "15:00",
        "from_high": 0.1, "above_support": 0.1, "from_low": 0.1, "near_price": 0.1});
    let buy = Waiting {
        order: order("BBB", Side::Buy, 10),
        sized: 100.0,
        support: None,
    };
    TradingDay::new(timing(&set), cash, 9000.0, max_session, vec![buy]).unwrap()
}

fn order(name: &str, side: Side, shares: u64) -> Order {
    Order {
        name: name.into(),
        side,
        shares,
    }
}

fn bought(day: &mut TradingDay) -> u64 {
    day.sells(time("15:00"), BTreeMap::new());
    day.buys().unwrap()[0].order.shares
}

#[test]
fn an_order_that_did_not_wait_is_forgotten() {
    // A stop sold ten shares. What it brings counts once it is filled, and its room is gone from the start.
    let mut day = day_with_a_buy(200.0, 1700.0);
    day.sent(order("AAA", Side::Sell, 10), 100.0).unwrap();
    day.fill("AAA", 3, 90.0).unwrap();
    assert_eq!(bought(&mut day), 4, "200 and three times 90");
    let mut day = day_with_a_buy(9000.0, 1700.0);
    day.sent(order("AAA", Side::Sell, 10), 100.0).unwrap();
    assert_eq!(bought(&mut day), 7);
    // A buy of an earlier run keeps its money.
    let mut day = day_with_a_buy(1000.0, 9000.0);
    day.sent(order("AAA", Side::Buy, 6), 100.0).unwrap();
    assert_eq!(bought(&mut day), 4);
    // It counts at the price of the minute in which it is told: 900 of 1000.
    let mut day = day_with_a_buy(1000.0, 9000.0);
    day.sells(time("15:00"), BTreeMap::from([("AAA".into(), 150.0)]));
    day.sent(order("AAA", Side::Buy, 6), 100.0).unwrap();
    assert_eq!(day.buys().unwrap()[0].order.shares, 1);
    // Also when that minute is over and the next has no price for it.
    let mut day = day_with_a_buy(1000.0, 9000.0);
    day.sells(time("13:00"), BTreeMap::from([("AAA".into(), 150.0)]));
    day.buys().unwrap();
    day.sent(order("AAA", Side::Buy, 6), 100.0).unwrap();
    assert_eq!(bought(&mut day), 1);
    assert!(
        day.sent(order("AAA", Side::Buy, 1), 100.0).is_err(),
        "a second order of a name"
    );
    assert!(day.sent(order("CCC", Side::Buy, 1), 0.0).is_err(), "no price");
}

#[test]
fn a_refused_order_keeps_its_money() {
    let mut day = day_with_a_buy(1000.0, 1000.0);
    day.sent(order("AAA", Side::Buy, 9), 100.0).unwrap();
    day.fill("AAA", 2, 100.0).unwrap();
    day.ended("AAA").unwrap();
    assert!(day.ended("BBB").is_err(), "it never went");
    assert_eq!(bought(&mut day), 8);
}

#[test]
fn a_fill_that_does_not_fit_is_believed() {
    let mut day = day_with_a_buy(1000.0, 1000.0);
    day.sent(order("AAA", Side::Buy, 9), 100.0).unwrap();
    day.fill("AAA", 5, 100.0).unwrap();
    assert!(day.fill("AAA", 5, 100.0).is_err(), "only four are open");
    for price in [0.0, f64::NAN, f64::INFINITY] {
        assert!(day.fill("AAA", 1, price).is_err(), "{price}");
    }
    assert!(day.fill("AAA", 4, 100.0).is_ok());
}

#[test]
fn the_stops_at_the_broker_are_others() {
    run(include_str!("orders/stops.json"), 13, |case| {
        let changes = stops(&read::<Holdings>(case)).unwrap();
        let place = changes
            .place
            .iter()
            .map(|stop| json!([stop.name, stop.shares, stop.price]));
        json!({"cancel": changes.cancel, "place": place.collect::<Vec<_>>(), "without": changes.without})
    });
}
