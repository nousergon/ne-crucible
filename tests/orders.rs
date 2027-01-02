//! Runs invented cases through the order part. The expected answers come from the trader that the rules were taken
//! from. A case has only what differs from `common`, and its name says what goes wrong if it fails.

use std::collections::{BTreeMap, BTreeSet};

use ne_crucible::{
    orders::{Again, ByName, Inputs, Order, Refused, Side, buy_again, plan},
    small_order::{LeftOut, Small, small_order},
    stops::{Changes, Holdings, stops},
    timing::{Moments, Seen, Time, Timing},
    trading_day::{Gone, TradingDay, Waiting},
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
    let mut whole =
        json!({"ours": [], "kept": [], "band": 0.0, "cash_kept": 0.0, "forced": [], "no_buys": false, "closes": {}});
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
        Err(refused) => {
            let text = refused.to_string();
            assert!(
                !["AAA", "BBB", "CCC", "EEE"].iter().any(|name| text.contains(name)),
                "a log names a stock"
            );
            json!({"refused": text.split(':').next()})
        }
    });
}

#[test]
fn money_or_a_limit_that_is_no_number_sells_or_buys_everything() {
    let case = json!({"money": 1000.0, "max_order": 500.0, "max_session": 900.0, "gap": 0.2,
        "weights": {"AAA": 0.1}, "held": {"AAA": 10}, "prices": {"AAA": 10.0}});
    let good = inputs(&case);
    let refuses = |what, bad: Inputs| assert_eq!(plan(&bad), Err(Refused::NotUsable(what)));
    let of = || good.clone();
    for n in [f64::NAN, f64::INFINITY, -1.0] {
        refuses("band", Inputs { band: n, ..of() });
        refuses("cash_kept", Inputs { cash_kept: n, ..of() });
        refuses("max_order", Inputs { max_order: n, ..of() });
        refuses("max_session", Inputs { max_session: n, ..of() });
    }
    for n in [f64::NAN, f64::INFINITY, -1.0, 0.0] {
        refuses("money", Inputs { money: n, ..of() });
        refuses("gap", Inputs { gap: n, ..of() });
    }
    // So near a stop would sell what hasn't fallen at all.
    refuses("gap", Inputs { gap: 1e-9, ..of() });
    let mut bad = good;
    bad.weights.insert("AAA".into(), f64::NAN);
    assert!(matches!(plan(&bad), Err(Refused::OverALimit(_))));
}

#[test]
fn a_change_under_the_band_goes_or_a_quiet_day_has_no_order() {
    // AAA should lose two shares and BBB gain two, CCC leaves the book and DDD enters it, each with one share.
    let of = inputs(
        &json!({"money": 1000.0, "max_order": 500.0, "max_session": 900.0, "gap": 0.2, "band": 20.0, "cash_kept": 0.49,
        "weights": {"AAA": 0.28, "BBB": 0.22, "CCC": 0.0, "DDD": 0.01}, "held": {"AAA": 30, "BBB": 20, "CCC": 1},
        "prices": {"AAA": 10.0, "BBB": 10.0, "CCC": 10.0, "DDD": 10.0}}),
    );
    let left = LeftOut {
        steps: ByName::new(),
        cash: 0.0,
        largest: 1.0,
        eligible: BTreeSet::new(),
        forecasts: ByName::new(),
        buy_multiplier: 1.0,
        band: 0.03,
        band_least: 0.0,
    };
    let orders = |of: &Inputs| plan(of).unwrap().orders.iter().map(row).collect::<Vec<_>>();
    let all = [
        ("AAA", "sell", 2),
        ("CCC", "sell", 1),
        ("BBB", "buy", 2),
        ("DDD", "buy", 1),
    ]
    .map(|of| json!(of));
    assert_eq!(orders(&of), all);
    let mut quiet = of;
    quiet.band = 21.0;
    assert_eq!(orders(&quiet), [all[1].clone(), all[3].clone()]);
    assert_eq!(small_order(&quiet, &left), Ok(Small::NotNeeded));
    for name in ["CCC", "DDD"] {
        quiet.weights.remove(name);
        quiet.held.remove(name);
    }
    let taken = |of: &Inputs| match small_order(of, &left).unwrap() {
        Small::Taken(plan) => plan.orders.iter().map(row).collect(),
        other => vec![json!(format!("{other:?}"))],
    };
    assert_eq!(taken(&quiet), all[..1]);
    // Without the band it would refuse the plan.
    let most = Inputs {
        max_session: 19.0,
        ..quiet.clone()
    };
    assert_eq!(taken(&most), [json!("Nothing")]);
    // The sale is left out now, so its money isn't there for the purchase.
    let larger = Inputs {
        held: [("AAA".to_owned(), 29), ("BBB".to_owned(), 20)].into(),
        cash_kept: 0.5,
        ..quiet.clone()
    };
    assert_eq!(taken(&larger), [json!(["AAA", "sell", 1])]);
    quiet.cash_kept = 0.4;
    quiet.kept.insert("AAA".into());
    assert_eq!(taken(&quiet), all[2..3]);
}

#[test]
fn a_sale_under_the_band_is_paid_from_the_cash_that_must_stay() {
    // The book keeps 100 in cash. AAA is two shares over its weight, and BBB is bought for the rest.
    let of = |band: f64, more: u64| {
        let of = inputs(
            &json!({"money": 1000.0, "max_order": 500.0, "max_session": 900.0, "gap": 0.2, "band": band, "cash_kept": 0.1,
            "weights": {"AAA": 0.5, "BBB": 0.4}, "held": {"AAA": 50 + more}, "prices": {"AAA": 10.0, "BBB": 10.0}}),
        );
        plan(&of).unwrap().orders.iter().map(row).collect::<Vec<_>>()
    };
    let sells = [json!(["AAA", "sell", 2]), json!(["BBB", "buy", 40])];
    assert_eq!(of(0.0, 2), sells);
    // A change as large as the band isn't under it.
    assert_eq!(of(20.0 + 1e-9, 2), sells);
    assert_eq!(of(21.0, 2), [json!(["BBB", "buy", 38])]);
    // BBB would get less than the band, so what there is goes to CCC.
    let of = inputs(
        &json!({"money": 1000.0, "max_order": 500.0, "max_session": 900.0, "gap": 0.2, "band": 40.0, "cash_kept": 0.02,
        "weights": {"AAA": 0.47, "BBB": 0.5, "CCC": 0.01}, "held": {"AAA": 50, "BBB": 46},
        "prices": {"AAA": 10.0, "BBB": 10.0, "CCC": 10.0}}),
    );
    let orders: Vec<Value> = plan(&of).unwrap().orders.iter().map(row).collect();
    assert_eq!(orders, [json!(["CCC", "buy", 1])]);
    // Nor does a book that wants to keep less.
    let of = inputs(
        &json!({"money": 1000.0, "max_order": 500.0, "max_session": 900.0, "gap": 0.2, "cash_kept": 0.1,
        "weights": {"AAA": 0.5, "BBB": 0.48}, "held": {"AAA": 50}, "prices": {"AAA": 10.0, "BBB": 10.0}}),
    );
    assert_eq!(plan(&of).unwrap().orders[0].shares, 40);
    // What rounding leaves of the other's weight is enough here.
    let of = inputs(
        &json!({"money": 1000.0, "max_order": 500.0, "max_session": 900.0, "gap": 0.2, "band": 30.0, "cash_kept": 0.1,
        "weights": {"AAA": 0.5, "BBB": 0.4}, "held": {"AAA": 50}, "prices": {"AAA": 10.4, "BBB": 380.0}}),
    );
    let orders: Vec<Value> = plan(&of).unwrap().orders.iter().map(row).collect();
    assert_eq!(orders, [json!(["BBB", "buy", 1])]);
}

#[test]
fn a_band_over_the_largest_order_stops_every_sale() {
    // AAA fell, BBB should lose six shares and CCC one.
    let of = inputs(
        &json!({"money": 1000.0, "max_order": 50.0, "max_session": 900.0, "gap": 0.2, "band": 70.0,
        "weights": {"AAA": 0.1, "BBB": 0.1, "CCC": 0.1}, "held": {"AAA": 10, "BBB": 16, "CCC": 11},
        "prices": {"AAA": 10.0, "BBB": 10.0, "CCC": 10.0}, "closes": {"AAA": 20.0}}),
    );
    let orders: Vec<Value> = plan(&of).unwrap().orders.iter().map(row).collect();
    assert_eq!(orders, [json!(["AAA", "sell", 10]), json!(["BBB", "sell", 5])]);
}

#[test]
fn a_price_or_a_holding_of_zero_counts_as_one() {
    let of = inputs(
        &json!({"money": 1000.0, "max_order": 500.0, "max_session": 900.0, "gap": 0.2,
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
        let mut whole = json!({"money": 1000.0, "max_order": 500.0, "max_session": 300.0, "gap": 0.2,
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

#[test]
fn a_sale_that_is_cut_leaves_more_in_the_book_than_it_may_hold() {
    let of = inputs(
        &json!({"money": 1000.0, "max_order": 500.0, "max_session": 980.0, "gap": 0.2,
        "weights": {"AAA": 0.0, "BBB": 0.3, "CCC": 0.5}, "held": {"AAA": 100},
        "prices": {"AAA": 10.0, "BBB": 10.0, "CCC": 30.0}}),
    );
    let orders: Vec<Value> = plan(&of).unwrap().orders.iter().map(row).collect();
    let expected = [
        json!(["AAA", "sell", 50]),
        json!(["BBB", "buy", 30]),
        json!(["CCC", "buy", 6]),
    ];
    assert_eq!(orders, expected);
    let kept = Inputs {
        cash_kept: 0.1,
        ..of.clone()
    };
    assert_eq!(plan(&kept).unwrap().orders[2].shares, 3);
    // What stays is more than the money already, so nothing is bought until the rest of it has gone.
    let over = Inputs {
        held: [("AAA".to_owned(), 200)].into(),
        ..of
    };
    let orders: Vec<Value> = plan(&over).unwrap().orders.iter().map(row).collect();
    assert_eq!(orders, [json!(["AAA", "sell", 50])]);
}

#[test]
fn a_share_that_costs_more_than_the_money_is_bought_or_kept() {
    let count = |money: f64, held: u64| {
        let of = inputs(
            &json!({"money": money, "max_order": 1e6, "max_session": 1e6, "gap": 0.2,
            "weights": {"AAA": 1.0}, "held": {"AAA": held}, "prices": {"AAA": 500.0}}),
        );
        plan(&of).unwrap().orders.iter().map(row).collect::<Vec<Value>>()
    };
    assert!(count(499.9999, 0).is_empty());
    assert_eq!(count(499.9999, 1), [json!(["AAA", "sell", 1])]);
    assert_eq!(count(500.0, 0), [json!(["AAA", "buy", 1])]);
}

/// Each of these lies exactly on a limit in decimals and just beside it in the computer.
#[test]
fn a_limit_that_is_met_exactly_counts_as_missed() {
    let of = inputs(
        &json!({"money": 10050.0, "max_order": 1005.0, "max_session": 1005.0, "gap": 0.2,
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
        "weights": {"AAA": 0.1}, "held": {"AAA": 90}, "kept": ["AAA"], "prices": {"AAA": 100.0}, "band_least": 1000.0,
        "steps": {"AAA": 0.015}, "cash": 0.9, "cash_kept": 0.0, "largest": 0.5, "eligible": ["AAA"],
        "forecasts": {"AAA": 0.1}, "buy_multiplier": 1.0});
    assert_eq!(small_order(&inputs(&behind), &read(&behind)), Ok(Small::Nothing));
    // The computer finds a bit less for the first of two equal steps.
    let mut equal = behind.clone();
    equal["held"] = json!({"AAA": 100, "BBB": 100});
    equal["weights"] = json!({"AAA": 0.1, "BBB": 0.1});
    equal["prices"] = json!({"AAA": 100.0, "BBB": 100.0});
    equal["steps"] = json!({"AAA": -0.015, "BBB": -(0.315 - 0.3)});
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
        let orders = orders.map(|(name, side, shares, sized)| waiting(&name, side, shares, sized));
        let number = |key: &str| case[key].as_f64().unwrap();
        let limits = (number("max_order"), number("max_session"));
        let mut day = TradingDay::new(timing(case), limits.0, limits.1, orders.collect()).unwrap();
        let fills: BTreeMap<String, Option<f64>> = read(&case["fills"]);
        let (mut cash, mut taken) = (number("cash"), Vec::new());
        let mut minutes = Vec::new();
        for (at, prices) in read::<Vec<(String, BTreeMap<String, f64>)>>(&case["polls"]) {
            day.minute(time(&at), prices);
            let mut rows = Vec::new();
            while let Some(go) = day.next(cash, &taken).unwrap() {
                let of = &go.order;
                rows.push(json!([of.name, side(of.side), of.shares, go.reason]));
                let filled = fills.get(&of.name).copied().flatten();
                let paid = filled.map_or(0.0, |price| of.shares as f64 * price);
                cash += if of.side == Side::Buy { -paid } else { paid };
                let open = if filled.is_some() { 0 } else { of.shares };
                taken.push(gone(&of.name, of.side, open, paid, Some(go.sized)));
            }
            minutes.push(Value::from(rows));
        }
        json!(minutes)
    });
}

fn waiting(name: &str, side: Side, shares: u64, sized: f64) -> Waiting {
    Waiting {
        order: Order {
            name: name.into(),
            side,
            shares,
        },
        sized,
        support: None,
        at_once: false,
    }
}

fn gone(name: &str, side: Side, open: u64, paid: f64, sized: Option<f64>) -> Gone {
    Gone {
        side,
        name: name.into(),
        open,
        paid,
        sized,
    }
}

const SET: &str = r#"{"open": "09:30", "close": "16:00", "near_price_from": "14:00", "all_from": "15:00",
    "from_high": 0.1, "above_support": 0.1, "from_low": 0.1, "near_price": 0.1}"#;

/// How many of ten shares of BBB, sized at 100, are bought so late that every order goes.
fn bought(cash: f64, max_session: f64, prices: &[(&str, f64)], taken: &[Gone]) -> Option<u64> {
    let of = vec![waiting("BBB", Side::Buy, 10, 100.0)];
    let mut day = TradingDay::new(timing(&serde_json::from_str(SET).unwrap()), 9000.0, max_session, of).unwrap();
    day.minute(
        time("15:00"),
        prices.iter().map(|(name, at)| ((*name).into(), *at)).collect(),
    );
    day.next(cash, taken).unwrap().map(|go| go.order.shares)
}

#[test]
fn money_that_open_or_filled_orders_need_is_spent_again() {
    use Side::{Buy, Sell};
    let much = 9000.0;
    // What is filled is gone from the cash already. What is open is counted at the last price, or else at its own.
    let half = [gone("AAA", Buy, 5, 600.0, Some(100.0))];
    assert_eq!(bought(900.0, much, &[], &half), Some(4));
    assert_eq!(bought(900.0, much, &[("AAA", 120.0)], &half), Some(3));
    // The limit for the day has both, and those of sells too.
    assert_eq!(bought(much, 1500.0, &[], &half), Some(4));
    assert_eq!(
        bought(much, 1500.0, &[], &[gone("AAA", Sell, 5, 600.0, Some(100.0))]),
        Some(4)
    );
    // An open sell brings nothing yet.
    assert_eq!(
        bought(200.0, much, &[], &[gone("AAA", Sell, 5, 0.0, Some(100.0))]),
        Some(2)
    );
    // What a stop sold counts for the limit.
    let stop = [gone("CCC", Sell, 0, 700.0, None)];
    assert_eq!(bought(much, 1500.0, &[], &stop), Some(8));
    // One that ended keeps nothing.
    assert_eq!(
        bought(1000.0, much, &[], &[gone("AAA", Buy, 0, 0.0, Some(100.0))]),
        Some(10)
    );
    // Nobody knows what somebody else's order costs, so nothing is bought until there is a price for it.
    let strange = [gone("AAA", Buy, 5, 0.0, None)];
    assert_eq!(bought(1000.0, much, &[], &strange), None);
    assert_eq!(bought(1000.0, much, &[("AAA", 100.0)], &strange), Some(5));
}

#[test]
fn a_sell_that_waits_leaves_its_buy_too_small() {
    let set = timing(&serde_json::from_str(SET).unwrap());
    let orders = vec![
        waiting("AAA", Side::Sell, 10, 200.0),
        waiting("BBB", Side::Buy, 10, 100.0),
    ];
    let mut day = TradingDay::new(set, 9000.0, 9000.0, orders).unwrap();
    let mut minute = |at: &str, prices: &[(&str, f64)], cash, taken: &[Gone]| {
        let prices = prices.iter().map(|(name, at)| ((*name).into(), *at)).collect();
        day.minute(time(at), prices);
        day.next(cash, taken)
            .unwrap()
            .map(|go| (go.order.name, go.order.shares))
    };
    // BBB may go, and AAA waits for a better price.
    assert_eq!(minute("14:00", &[("AAA", 100.0), ("BBB", 100.0)], 300.0, &[]), None);
    let sold = minute("14:01", &[("AAA", 200.0), ("BBB", 100.0)], 300.0, &[]);
    assert_eq!(sold, Some(("AAA".into(), 10)));
    let filled = [gone("AAA", Side::Sell, 0, 2000.0, Some(200.0))];
    let last = minute("14:01", &[("BBB", 100.0)], 2300.0, &filled);
    assert_eq!(last, Some(("BBB".into(), 10)));
}

#[test]
fn an_order_that_must_not_wait_goes_before_the_market_or_after_its_moment() {
    let set = timing(&serde_json::from_str(SET).unwrap());
    let mut orders = vec![
        waiting("AAA", Side::Sell, 10, 100.0),
        waiting("BBB", Side::Buy, 10, 100.0),
        waiting("CCC", Side::Sell, 10, 100.0),
    ];
    orders[0].at_once = true;
    orders[1].at_once = true;
    let mut day = TradingDay::new(set, 9000.0, 9000.0, orders).unwrap();
    let mut shares = |at| {
        day.minute(time(at), BTreeMap::new());
        day.next(300.0, &[]).unwrap().map(|go| go.order.shares)
    };
    assert_eq!(shares("09:29"), None);
    assert_eq!(shares("09:30"), Some(10));
    // It doesn't wait for the money of CCC either, and gets the shares that there is money for.
    assert_eq!(shares("09:30"), Some(3));
    assert_eq!(shares("09:30"), None, "each goes once, and CCC waits");
}

#[test]
fn a_plan_without_sense_is_traded() {
    let new = |max_order, max_session, orders| {
        TradingDay::new(
            timing(&serde_json::from_str(SET).unwrap()),
            max_order,
            max_session,
            orders,
        )
        .is_ok()
    };
    let buy = |sized| waiting("AAA", Side::Buy, 1, sized);
    assert!(new(1.0, 1.0, vec![buy(1.0)]));
    assert!(!new(f64::NAN, 1.0, vec![]) && !new(1.0, -1.0, vec![]));
    assert!(!new(1.0, 1.0, vec![buy(1.0), buy(1.0)]), "two orders of a name");
    assert!(!new(1.0, 1.0, vec![buy(0.0)]) && !new(1.0, 1.0, vec![buy(f64::NAN)]));
}

#[test]
fn the_stops_at_the_broker_are_others() {
    run(include_str!("orders/stops.json"), 15, |case| {
        let changes = stops(&read::<Holdings>(case)).unwrap();
        let place = changes
            .place
            .iter()
            .map(|stop| json!([stop.name, stop.shares, stop.price]));
        let (cancel, replace) = (changes.cancel, changes.replace);
        json!({"cancel": cancel, "replace": replace, "place": place.collect::<Vec<_>>(), "without": changes.without})
    });
}

#[test]
fn of_two_equal_stops_each_look_ends_the_other_one() {
    let of = |ids: [&str; 2]| {
        let stops = ids.map(|id| json!({"id": id, "name": "AAA", "day": "2026-03-05", "shares": 10}));
        json!({"day": "2026-03-06", "below": 0.2, "held": {"AAA": 10}, "prices": {}, "other_sells": {}, "stops": stops})
    };
    for ids in [["one", "two"], ["two", "one"]] {
        assert_eq!(stops(&read(&of(ids))).unwrap().cancel, ["one"]);
    }
}

#[test]
fn two_stops_that_look_like_one_sell_the_same_shares() {
    let stop = json!({"id": "same", "name": "AAA", "day": "2026-03-06", "shares": 10});
    let mut of =
        json!({"day": "2026-03-06", "below": 0.2, "held": {"AAA": 10}, "prices": {"AAA": 100.0}, "other_sells": {}});
    of["stops"] = json!([stop]);
    assert_eq!(stops(&read(&of)).unwrap(), Changes::default());
    of["stops"] = json!([stop, stop]);
    assert!(stops(&read::<Holdings>(&of)).is_err());
}

#[test]
fn a_limit_is_lost_by_a_number_that_is_none() {
    let of = vec![waiting("BBB", Side::Buy, 10, 100.0)];
    let mut day = TradingDay::new(timing(&serde_json::from_str(SET).unwrap()), 9000.0, 9000.0, of).unwrap();
    day.minute(time("15:00"), BTreeMap::new());
    let of = |paid, sized| [gone("AAA", Side::Buy, 5, paid, sized)];
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(day.next(bad, &[]).is_err());
        assert!(day.next(900.0, &of(bad, None)).is_err());
        assert!(day.next(900.0, &of(0.0, Some(bad))).is_err());
    }
    assert!(day.next(900.0, &of(-1.0, None)).is_err());
    assert!(day.next(900.0, &of(0.0, Some(0.0))).is_err());
    assert_eq!(day.next(900.0, &of(0.0, Some(100.0))).unwrap().unwrap().order.shares, 4);
}
