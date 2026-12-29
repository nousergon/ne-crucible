//! Ends our stops before a sell and protects what is left afterwards.

use std::collections::{BTreeMap, BTreeSet};

use super::{Broker, Key, Kind, Ticket};
use crate::{
    Fault,
    orders::{ByName, Side},
    stops::{Holdings, Stop, stops},
};

/// End our stops for this name, then read the holding again. The caller must still allow for any other open sells.
pub fn free(broker: &mut dyn Broker, name: &str, pause: &mut dyn FnMut(), tries: usize) -> Result<u64, Fault> {
    if name.is_empty() {
        return Err(Fault::Input("the holding has no name".into()));
    }
    let orders = open_orders(broker)?;
    let keys: BTreeSet<_> = orders
        .stops
        .iter()
        .filter(|(_, (key, _))| key.name == name)
        .map(|(id, _)| id.clone())
        .collect();
    let orders = end(broker, orders, &keys, pause, tries)?;
    if orders.stops.values().any(|(key, _)| key.name == name) {
        return Err(Fault::Rule("a stop is still open for the sell".into()));
    }
    Ok(held(broker)?.get(name).copied().unwrap_or(0))
}

/// Protect the shares that other open sells don't cover. Returns the names that still need a stop.
pub fn protect(
    broker: &mut dyn Broker,
    day: &str,
    below: f64,
    prices: &ByName<f64>,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<Vec<String>, Fault> {
    if day.is_empty() || day.contains('/') {
        return Err(Fault::Input("the stop day doesn't fit an order key".into()));
    }
    let mut holdings = Holdings {
        day: day.into(),
        below,
        held: ByName::new(),
        prices: prices.clone(),
        other_sells: ByName::new(),
        stops: Vec::new(),
    };
    let mut orders = open_orders(broker)?;
    orders = snapshot(broker, &mut holdings, orders, pause, tries)?;
    // Another protection run may place the key we chose first. Its refusal sends us back to the book for a new plan.
    for attempt in 0..=tries {
        let mut changes = stops(&holdings)?;
        if changes.cancel.is_empty() && changes.place.is_empty() {
            return Ok(changes.without);
        }
        // Ask before taking any protection away. The history includes keys no longer in the open-order book.
        let numbers = broker.stop_numbers(day).map_err(|_| broker_fault("stop_numbers"))?;
        if !changes.cancel.is_empty() {
            let cancel = changes.cancel.into_iter().collect();
            orders = end(broker, orders, &cancel, pause, tries)?;
            snapshot(broker, &mut holdings, orders, pause, tries)?;
            changes = stops(&holdings)?;
            if !changes.cancel.is_empty() {
                return Err(Fault::Rule(
                    "another stop needs to end before protection can be placed".into(),
                ));
            }
        }
        if changes.place.is_empty() {
            return Ok(changes.without);
        }
        let mut tickets = Vec::new();
        for place in changes.place {
            let last = numbers.get(&place.name).copied().unwrap_or(0);
            let number = last
                .checked_add(1)
                .ok_or_else(|| Fault::Rule("stop numbers ran out".into()))?;
            let key = Key {
                day: day.into(),
                name: place.name,
                kind: Kind::Stop(number),
            };
            if key.name.is_empty() || Key::read(&key.text()).as_ref() != Some(&key) || !place.price.is_finite() {
                return Err(Fault::Input("the new stop isn't usable".into()));
            }
            tickets.push(Ticket {
                key,
                shares: place.shares,
                stop: Some(place.price),
            });
        }
        let mut refused = false;
        for ticket in &tickets {
            if broker.place(ticket).is_err() {
                refused = true;
                break;
            }
        }
        // Having the ticket isn't the same as opening it. A stop may also have been refused or filled already.
        orders = open_orders(broker)?;
        orders = snapshot(broker, &mut holdings, orders, pause, tries)?;
        if refused {
            if attempt < tries {
                pause();
                continue;
            }
            return Err(broker_fault("place"));
        }
        let remaining = stops(&holdings)?;
        let without: BTreeSet<_> = remaining
            .without
            .into_iter()
            .chain(remaining.place.into_iter().map(|of| of.name))
            .collect();
        return Ok(without.into_iter().collect());
    }
    Err(Fault::Rule("protection didn't settle".into()))
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Row {
    key: String,
    name: String,
    side: u8,
    shares: u64,
    stop: Option<u64>,
    filled: u64,
    average: u64,
    open: bool,
}

#[derive(Default, PartialEq, Eq)]
struct Book {
    rows: Vec<Row>,
    stops: BTreeMap<String, (Key, u64)>,
    other_sells: ByName<u64>,
}

fn open_orders(broker: &mut dyn Broker) -> Result<Book, Fault> {
    let bad = || Fault::Input("the protection order book isn't consistent".into());
    let mut book = Book::default();
    let mut ours = BTreeSet::new();
    for known in broker.orders().map_err(|_| broker_fault("orders"))? {
        let key = Key::read(&known.key);
        if let Some(key) = &key
            && (!key.matches(&known) || key.day.is_empty() || !ours.insert(known.key.clone()))
        {
            return Err(bad());
        }
        let left = known.order.shares.checked_sub(known.filled).ok_or_else(bad)?;
        let stop = match known.stop {
            Some(price) if price.is_finite() && price > 0.0 => Some(price.to_bits()),
            Some(_) => return Err(bad()),
            None => None,
        };
        if known.order.name.is_empty()
            || known.order.shares == 0
            || (known.open && left == 0)
            || !known.average.is_finite()
            || known.average < 0.0
        {
            return Err(bad());
        }
        book.rows.push(Row {
            key: known.key.clone(),
            name: known.order.name.clone(),
            side: match known.order.side {
                Side::Buy => 0,
                Side::Sell => 1,
            },
            shares: known.order.shares,
            stop,
            filled: known.filled,
            average: known.average.to_bits(),
            open: known.open,
        });
        if !known.open || known.order.side != Side::Sell {
            continue;
        }
        if let Some(key) = key.filter(|key| matches!(key.kind, Kind::Stop(_))) {
            book.stops.insert(known.key, (key, left));
        } else {
            let shares = book.other_sells.entry(known.order.name).or_default();
            *shares = shares.checked_add(left).ok_or_else(bad)?;
        }
    }
    book.rows.sort();
    Ok(book)
}

fn broker_fault(method: &str) -> Fault {
    Fault::Input(format!("broker fault in protection: {method}"))
}

fn held(broker: &mut dyn Broker) -> Result<ByName<u64>, Fault> {
    let held = broker.held().map_err(|_| broker_fault("held"))?;
    if held.contains_key("") {
        return Err(Fault::Input("the holdings include one without a name".into()));
    }
    Ok(held)
}

fn end(
    broker: &mut dyn Broker,
    orders: Book,
    keys: &BTreeSet<String>,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<Book, Fault> {
    if keys.is_empty() {
        return Ok(orders);
    }
    if tries == 0 {
        return Err(Fault::Input("ending a stop needs at least one poll".into()));
    }
    for id in keys {
        let (key, _) = orders
            .stops
            .get(id)
            .ok_or_else(|| Fault::Rule("a stop to end is missing".into()))?;
        // The order may have ended before our request, or another run may have asked too. The polls below decide.
        let _ = broker.cancel(key);
    }
    for _ in 0..tries {
        pause();
        let orders = open_orders(broker)?;
        if keys.iter().all(|id| !orders.stops.contains_key(id)) {
            return Ok(orders);
        }
    }
    Err(Fault::Rule("a stop didn't end in time".into()))
}

fn snapshot(
    broker: &mut dyn Broker,
    of: &mut Holdings,
    mut before: Book,
    pause: &mut dyn FnMut(),
    tries: usize,
) -> Result<Book, Fault> {
    // Bracket the holdings with the whole order book. A fill changes an order's filled or open state, including
    // buys, so don't use the holding that may have been read before that fill. Compare sorted rows, not the order
    // the broker sent them in.
    for attempt in 0..=tries {
        let held = held(broker)?;
        let after = open_orders(broker)?;
        if before.rows == after.rows {
            let stops = after.stops.iter().map(|(id, (key, shares))| Stop {
                id: id.clone(),
                name: key.name.clone(),
                day: key.day.clone(),
                shares: *shares,
            });
            of.held = held;
            of.other_sells = after.other_sells.clone();
            of.stops = stops.collect();
            return Ok(after);
        }
        before = after;
        if attempt < tries {
            pause();
        }
    }
    Err(Fault::Rule(
        "the orders didn't settle long enough to read the holdings".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::{Account, Known, pretend::Pretend};

    const TODAY: &str = "2026-03-06";
    const YESTERDAY: &str = "2026-03-05";
    const NAME: &str = "AAA";

    fn book() -> Pretend {
        Pretend::new("PAPER", 0.0, [(NAME.into(), 10)].into())
    }

    fn ticket(day: &str, kind: Kind, shares: u64, stop: Option<f64>) -> Ticket {
        Ticket {
            key: Key {
                day: day.into(),
                name: NAME.into(),
                kind,
            },
            shares,
            stop,
        }
    }

    fn stop(day: &str, number: u32, shares: u64) -> Ticket {
        ticket(day, Kind::Stop(number), shares, Some(18.0))
    }

    fn restore(broker: &mut dyn Broker) -> Result<Vec<String>, Fault> {
        protect(broker, TODAY, 0.1, &[(NAME.into(), 20.0)].into(), &mut || {}, 1)
    }

    #[test]
    fn a_sell_goes_beside_an_open_stop() -> Result<(), Fault> {
        let mut broker = book();
        broker.price(NAME, 20.0)?;
        broker.place(&stop(TODAY, 1, 10))?;
        let mut pauses = 0;
        let held = free(&mut broker, NAME, &mut || pauses += 1, 1)?;
        assert_eq!((held, pauses), (10, 1));
        assert!(broker.orders()?.iter().all(|of| !of.open));
        broker.place(&ticket(TODAY, Kind::Sell, 4, None))?;
        assert!(restore(&mut broker)?.is_empty());
        assert!(broker.orders()?.iter().any(|of| of.open && of.order.shares == 6));
        Ok(())
    }

    #[test]
    fn a_stop_that_doesnt_end_blocks_a_sell_and_replacement() -> Result<(), Fault> {
        let mut broker = book();
        broker.place(&stop(YESTERDAY, 1, 10))?;
        broker.slow_cancel.insert(NAME.into());
        let mut pauses = 0;
        assert!(free(&mut broker, NAME, &mut || pauses += 1, 2).is_err());
        assert_eq!(pauses, 2);
        assert!(restore(&mut broker).is_err());
        let orders = broker.orders()?;
        assert_eq!(orders.len(), 1);
        assert!(orders[0].open);
        Ok(())
    }

    #[test]
    fn yesterdays_stop_is_replaced_and_todays_stays() -> Result<(), Fault> {
        let mut broker = book();
        broker.place(&stop(YESTERDAY, 1, 10))?;
        assert!(restore(&mut broker)?.is_empty());
        let orders = broker.orders()?;
        assert!(!orders[0].open);
        assert_eq!(orders[1].key, stop(TODAY, 1, 10).key.text());
        assert!(orders[1].open);
        assert!(restore(&mut broker)?.is_empty());
        assert_eq!(broker.orders()?, orders);
        Ok(())
    }

    #[test]
    fn a_second_stop_after_a_day_rollover_gets_the_next_number() -> Result<(), Fault> {
        let mut broker = book();
        broker.place(&stop(TODAY, 3, 10))?;
        free(&mut broker, NAME, &mut || {}, 1)?;
        broker.next_day();
        assert!(broker.orders()?.is_empty());
        assert!(restore(&mut broker)?.is_empty());
        let orders = broker.orders()?;
        assert_eq!(orders[0].key, stop(TODAY, 4, 10).key.text());
        Ok(())
    }

    #[test]
    fn a_refused_stop_is_reported_as_protection() -> Result<(), Fault> {
        let mut broker = book();
        broker.refused.insert(NAME.into());
        assert_eq!(restore(&mut broker)?, [NAME]);
        broker.refused.clear();
        assert!(restore(&mut broker)?.is_empty());
        assert_eq!(broker.orders()?[1].key, stop(TODAY, 2, 10).key.text());
        Ok(())
    }

    type OnOrders<'a> = &'a mut dyn FnMut(&mut [Known]);

    // Change what the broker sends, or make a fill happen between two calls, without changing Pretend's book rules.
    struct Between<'a> {
        book: Pretend,
        send: Option<OnOrders<'a>>,
        after_held: fn(&mut Pretend) -> Result<(), Fault>,
        after_cancel: fn(&mut Pretend) -> Result<(), Fault>,
        before_place: fn(&mut Pretend) -> Result<(), Fault>,
    }

    impl Between<'_> {
        fn new(book: Pretend) -> Self {
            Self {
                book,
                send: None,
                after_held: |_| Ok(()),
                after_cancel: |_| Ok(()),
                before_place: |_| Ok(()),
            }
        }
    }

    impl Broker for Between<'_> {
        fn account(&mut self) -> Result<Account, Fault> {
            self.book.account()
        }

        fn held(&mut self) -> Result<ByName<u64>, Fault> {
            let held = self.book.held()?;
            (self.after_held)(&mut self.book)?;
            Ok(held)
        }

        fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
            self.book.prices(names)
        }

        fn orders(&mut self) -> Result<Vec<Known>, Fault> {
            let mut orders = self.book.orders()?;
            if let Some(send) = &mut self.send {
                send(&mut orders);
            }
            Ok(orders)
        }

        fn stop_numbers(&mut self, day: &str) -> Result<ByName<u32>, Fault> {
            self.book.stop_numbers(day)
        }

        fn place(&mut self, ticket: &Ticket) -> Result<(), Fault> {
            (self.before_place)(&mut self.book)?;
            self.book.place(ticket)
        }

        fn cancel(&mut self, key: &Key) -> Result<(), Fault> {
            self.book.cancel(key)?;
            (self.after_cancel)(&mut self.book)
        }
    }

    #[test]
    fn somebody_elses_stop_is_not_cancelled_and_its_shares_are_counted() -> Result<(), Fault> {
        let mut book = book();
        book.place(&stop(YESTERDAY, 1, 4))?;
        let mut foreign = |orders: &mut [Known]| orders[0].key = "someone-else".into();
        let mut broker = Between::new(book);
        broker.send = Some(&mut foreign);
        assert_eq!(free(&mut broker, NAME, &mut || {}, 1)?, 10);
        assert!(restore(&mut broker)?.is_empty());
        let orders = broker.orders()?;
        assert!(orders[0].open && orders[1].open);
        assert_eq!(orders[1].order.shares, 6);
        Ok(())
    }

    #[test]
    fn the_order_of_broker_rows_prevents_a_stable_snapshot() -> Result<(), Fault> {
        let mut book = book();
        book.slow.insert(NAME.into());
        book.place(&ticket(TODAY, Kind::Sell, 4, None))?;
        book.place(&stop(TODAY, 1, 6))?;
        let mut reverse = false;
        let mut send = |orders: &mut [Known]| {
            reverse = !reverse;
            if reverse {
                orders.reverse();
            }
        };
        let mut broker = Between::new(book);
        broker.send = Some(&mut send);
        assert!(restore(&mut broker)?.is_empty());
        Ok(())
    }

    #[test]
    fn a_fill_after_reading_holdings_places_a_stop_for_gone_shares() -> Result<(), Fault> {
        let mut book = book();
        book.place(&stop(YESTERDAY, 1, 10))?;
        let mut broker = Between::new(book);
        broker.after_held = |book| book.price(NAME, 17.0);
        assert!(restore(&mut broker)?.is_empty());
        let orders = broker.orders()?;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].filled, 10);
        Ok(())
    }

    #[test]
    fn a_stop_filled_while_ending_is_replaced() -> Result<(), Fault> {
        let mut book = book();
        book.place(&stop(YESTERDAY, 1, 10))?;
        book.slow_cancel.insert(NAME.into());
        let paused = std::cell::Cell::new(false);
        let mut sent = 0;
        let mut check_pause = |_: &mut [Known]| {
            sent += 1;
            if sent == 3 {
                assert!(paused.get(), "the first cancellation poll didn't wait");
            }
        };
        let mut broker = Between::new(book);
        broker.send = Some(&mut check_pause);
        broker.after_cancel = |book| book.price(NAME, 17.0);
        let without = protect(
            &mut broker,
            TODAY,
            0.1,
            &[(NAME.into(), 20.0)].into(),
            &mut || paused.set(true),
            1,
        )?;
        assert!(paused.get());
        assert!(without.is_empty());
        let orders = broker.orders()?;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].filled, 10);
        Ok(())
    }

    #[test]
    fn a_buy_fill_between_holdings_and_orders_sizes_the_stop_from_fresh_holdings() -> Result<(), Fault> {
        let mut book = book();
        book.price(NAME, 20.0)?;
        book.slow.insert(NAME.into());
        book.place(&ticket(TODAY, Kind::Buy, 5, None))?;
        let mut broker = Between::new(book);
        broker.after_held = |book| {
            let held = Broker::held(book)?;
            if held.get(NAME).copied().unwrap_or(0) == 10 {
                book.fill(NAME, 5)?;
            }
            Ok(())
        };
        assert!(restore(&mut broker)?.is_empty());
        let orders = broker.orders()?;
        let stop = orders
            .iter()
            .find(|of| Key::read(&of.key).is_some_and(|key| matches!(key.kind, Kind::Stop(_))))
            .ok_or_else(|| Fault::Input("no stop was placed".into()))?;
        assert_eq!(stop.order.shares, 15);
        assert!(stop.open);
        Ok(())
    }

    #[test]
    fn a_buy_fill_after_placing_reports_the_holding_without_enough_stop() -> Result<(), Fault> {
        let mut book = book();
        book.price(NAME, 20.0)?;
        book.slow.insert(NAME.into());
        book.place(&ticket(TODAY, Kind::Buy, 5, None))?;
        let mut broker = Between::new(book);
        broker.after_held = |book| {
            let held = Broker::held(book)?;
            let has_stop = Broker::orders(book)?
                .iter()
                .any(|of| of.open && Key::read(&of.key).is_some_and(|key| matches!(key.kind, Kind::Stop(_))));
            if held.get(NAME).copied().unwrap_or(0) == 10 && has_stop {
                book.fill(NAME, 5)?;
            }
            Ok(())
        };
        assert_eq!(restore(&mut broker)?, [NAME]);
        Ok(())
    }

    #[test]
    fn an_overlapping_stop_does_not_place_the_same_key_twice() -> Result<(), Fault> {
        let mut book = book();
        book.price(NAME, 20.0)?;
        let mut broker = Between::new(book);
        broker.before_place = |book| {
            let key = stop(TODAY, 1, 10).key.text();
            if !Broker::orders(book)?.iter().any(|of| of.key == key) {
                book.place(&stop(TODAY, 1, 10))?;
            }
            Ok(())
        };
        assert!(restore(&mut broker)?.is_empty());
        let orders = broker.orders()?;
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].key, stop(TODAY, 1, 10).key.text());
        assert!(orders[0].open);
        Ok(())
    }

    #[test]
    fn an_overlapping_partial_stop_is_replaced_with_the_next_number() -> Result<(), Fault> {
        let mut book = book();
        book.price(NAME, 20.0)?;
        let mut broker = Between::new(book);
        broker.before_place = |book| {
            let key = stop(TODAY, 1, 4).key.text();
            if !Broker::orders(book)?.iter().any(|of| of.key == key) {
                book.place(&stop(TODAY, 1, 4))?;
            }
            Ok(())
        };
        assert!(restore(&mut broker)?.is_empty());
        let orders = broker.orders()?;
        assert_eq!(orders.len(), 2);
        assert!(!orders[0].open);
        assert_eq!(orders[1].key, stop(TODAY, 2, 10).key.text());
        assert!(orders[1].open);
        Ok(())
    }

    #[test]
    fn an_order_key_that_does_not_round_trip_blocks_trading() -> Result<(), Fault> {
        let mut book = book();
        book.place(&stop("2026/03/06", 1, 10))?;
        assert!(free(&mut book, NAME, &mut || {}, 1).is_err());
        assert!(restore(&mut book).is_err());
        let mut book = self::book();
        assert!(
            protect(
                &mut book,
                "2026/03/06",
                0.1,
                &[(NAME.into(), 20.0)].into(),
                &mut || {},
                1
            )
            .is_err()
        );
        assert!(book.orders()?.is_empty());
        Ok(())
    }
}
