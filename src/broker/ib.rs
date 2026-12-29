//! Reading an account at Interactive Brokers through IB Gateway. It only reads: placing and cancelling are faults.

use std::{
    collections::BTreeSet,
    fmt::Debug,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ibapi::{client::blocking::Client, contracts::Contract, market_data::MarketDataType};

use super::{Account, Broker, Key, Known, Ticket};
use crate::{
    Fault,
    orders::{ByName, Order, ROUNDING, Side},
};

const TIMEOUT: Duration = Duration::from_secs(15);

/// An account that is only read.
pub struct Reader {
    ask: mpsc::Sender<Request>,
    answers: mpsc::Receiver<Reply>,
    broken: bool,
}

enum Request {
    Account,
    Held,
    Prices(BTreeSet<String>),
    Orders,
}

type Reply = Result<Response, Fault>;

enum Response {
    Account(Account),
    Held(ByName<u64>),
    Prices(ByName<f64>),
    Orders(Vec<Known>),
}

impl Reader {
    /// Connects to the gateway and makes sure it manages exactly this account before anything else is asked.
    pub fn connect(address: &str, client: i32, account: &str) -> Result<Self, Fault> {
        let (ask, requests) = mpsc::channel();
        let (answers, replies) = mpsc::channel();
        let (ready, started) = mpsc::channel();
        let address = address.to_owned();
        let wanted = account.to_owned();
        let worker = wanted.clone();
        let _thread = thread::Builder::new()
            .name("ib-reader".into())
            .spawn(move || {
                let client = match connect_client(&address, client, &wanted) {
                    Ok(client) => {
                        let _ = ready.send(Ok(()));
                        client
                    }
                    Err(fault) => {
                        let _ = ready.send(Err(fault));
                        return;
                    }
                };
                while let Ok(request) = requests.recv() {
                    if answers.send(answer(&client, &worker, request)).is_err() {
                        break;
                    }
                }
            })
            .map_err(Fault::File)?;
        let reader = Self {
            ask,
            answers: replies,
            broken: false,
        };
        match started.recv_timeout(TIMEOUT) {
            Ok(Ok(())) => Ok(reader),
            Ok(Err(fault)) => Err(fault),
            Err(RecvTimeoutError::Timeout) => Err(timed_out("connect")),
            Err(RecvTimeoutError::Disconnected) => Err(broke_off("connect")),
        }
    }

    fn ask(&mut self, request: Request) -> Result<Response, Fault> {
        if self.broken {
            return Err(Fault::Input("the broker answer broke off".into()));
        }
        self.ask.send(request).map_err(|_| {
            self.broken = true;
            broke_off("request")
        })?;
        match self.answers.recv_timeout(TIMEOUT) {
            Ok(answer) => answer,
            Err(RecvTimeoutError::Timeout) => {
                self.broken = true;
                Err(timed_out("answer"))
            }
            Err(RecvTimeoutError::Disconnected) => {
                self.broken = true;
                Err(broke_off("answer"))
            }
        }
    }
}

fn connect_client(address: &str, client: i32, account: &str) -> Result<Client, Fault> {
    let gateway = Client::connect(address, client).map_err(|_| failed("connect"))?;
    let managed = gateway.managed_accounts().map_err(|_| failed("managed accounts"))?;
    let exactly = managed.len() == 1 && managed.first().is_some_and(|id| id == account);
    if !exactly {
        return Err(Fault::Input(format!("the gateway does not manage only {account}")));
    }
    Ok(gateway)
}

fn answer(client: &Client, account: &str, request: Request) -> Reply {
    match request {
        Request::Account => {
            let values = client
                .account_summary(account, "NetLiquidation,TotalCashValue")
                .map_err(|_| failed("account"))?;
            Ok(Response::Account(account_values(&values)?))
        }
        Request::Held => {
            let positions = client.positions().map_err(|_| failed("holdings"))?;
            let mut held = ByName::new();
            for position in &positions {
                let (name, shares) = whole_shares(position)?;
                if shares > 0 {
                    held.insert(name, shares);
                }
            }
            Ok(Response::Held(held))
        }
        Request::Prices(names) => Ok(Response::Prices(prices(client, &names)?)),
        Request::Orders => {
            let open = client.all_open_orders().map_err(|_| failed("open orders"))?;
            let completed = client.completed_orders().map_err(|_| failed("completed orders"))?;
            let today = today();
            let mut open_orders = Vec::new();
            for order in &open {
                open_orders.push(order_known(order)?);
            }
            let mut done_today = Vec::new();
            for order in &completed {
                if completed_today(order, &today) {
                    done_today.push(order_known(order)?);
                }
            }
            Ok(Response::Orders(join(open_orders, done_today)))
        }
    }
}

impl Broker for Reader {
    fn account(&mut self) -> Result<Account, Fault> {
        match self.ask(Request::Account)? {
            Response::Account(account) => Ok(account),
            _ => Err(Fault::Input("the broker answered the wrong question".into())),
        }
    }

    fn held(&mut self) -> Result<ByName<u64>, Fault> {
        match self.ask(Request::Held)? {
            Response::Held(held) => Ok(held),
            _ => Err(Fault::Input("the broker answered the wrong question".into())),
        }
    }

    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
        match self.ask(Request::Prices(names.clone()))? {
            Response::Prices(prices) => Ok(prices),
            _ => Err(Fault::Input("the broker answered the wrong question".into())),
        }
    }

    fn orders(&mut self) -> Result<Vec<Known>, Fault> {
        match self.ask(Request::Orders)? {
            Response::Orders(orders) => Ok(orders),
            _ => Err(Fault::Input("the broker answered the wrong question".into())),
        }
    }

    fn place(&mut self, _ticket: &Ticket) -> Result<(), Fault> {
        Err(read_only())
    }

    fn cancel(&mut self, _key: &Key) -> Result<(), Fault> {
        Err(read_only())
    }
}

/// The fault of a broker that can only read.
pub fn read_only() -> Fault {
    Fault::Input("this broker only reads; it does not place or cancel orders".into())
}

fn failed(what: &str) -> Fault {
    Fault::Input(format!("the broker could not answer {what}"))
}

fn timed_out(what: &str) -> Fault {
    Fault::Input(format!("the broker took longer than 15 seconds to {what}"))
}

fn broke_off(what: &str) -> Fault {
    Fault::Input(format!("the broker answer broke off while waiting to {what}"))
}

/// A class ticker is written with a space at the broker.
pub fn request_symbol(name: &str) -> String {
    name.replace('-', " ")
}

/// And comes back with the dash.
pub fn answer_symbol(symbol: &str) -> String {
    symbol.replace(' ', "-")
}

/// A position into whole shares. A short or a part of a share is a fault.
pub fn whole_shares<P: Debug>(position: &P) -> Result<(String, u64), Fault> {
    let text = format!("{position:?}");
    let name = field(&text, &["symbol"]).ok_or_else(|| Fault::Input("a position has no name".into()))?;
    let raw = field(&text, &["position", "quantity"]).ok_or_else(|| Fault::Input(format!("{name} has no position")))?;
    let amount = parse_number(&raw).ok_or_else(|| Fault::Input(format!("{name} has no usable position")))?;
    if !amount.is_finite() || amount < 0.0 {
        return Err(Fault::Input(format!("{name} is sold short")));
    }
    let shares = whole(&raw).ok_or_else(|| Fault::Input(format!("{name} is not whole shares")))?;
    Ok((name, shares))
}

/// An order with its state into what we know of it.
pub fn order_known<O: Debug>(order: &O) -> Result<Known, Fault> {
    let text = format!("{order:?}");
    let key = field(&text, &["order_ref", "orderRef"]).unwrap_or_default();
    let name = field(&text, &["symbol"]).ok_or_else(|| Fault::Input("an order has no name".into()))?;
    let action = field(&text, &["action"]).ok_or_else(|| Fault::Input(format!("{name} has no side")))?;
    let side = match label(&action).as_str() {
        s if s.contains("buy") => Side::Buy,
        s if s.contains("sell") => Side::Sell,
        _ => return Err(Fault::Input(format!("{name} has no side"))),
    };
    let quantity = field(&text, &["total_quantity", "totalQuantity", "quantity"])
        .ok_or_else(|| Fault::Input(format!("{name} has no quantity")))?;
    let shares = whole(&quantity).ok_or_else(|| Fault::Input(format!("{name} is not whole shares")))?;
    let kind = field(&text, &["order_type", "orderType"]).unwrap_or_default();
    let stop = if label(&kind).contains("stop") {
        field(&text, &["aux_price", "auxPrice", "stop_price"]).and_then(|value| parse_number(&value))
    } else {
        None
    };
    let filled = field(&text, &["filled", "filled_quantity", "filledQuantity", "cum_filled"])
        .and_then(|value| whole(&value))
        .unwrap_or(0);
    let average = field(
        &text,
        &[
            "avg_fill_price",
            "avgFillPrice",
            "average_price",
            "average_fill_price",
            "avg_price",
        ],
    )
    .and_then(|value| parse_number(&value))
    .unwrap_or(0.0);
    let status = field(&text, &["status"]).ok_or_else(|| Fault::Input(format!("{name} has no state")))?;
    Ok(Known {
        key,
        order: Order { name, side, shares },
        stop,
        filled,
        average,
        open: is_open(&status)?,
    })
}

/// Submitted orders are open; cancelled, inactive and filled ones are not.
pub fn is_open(status: &str) -> Result<bool, Fault> {
    let state = label(status);
    if state.contains("pendingcancel")
        || state.contains("pendingsubmit")
        || state.contains("presubmitted")
        || state == "submitted"
    {
        return Ok(true);
    }
    if state.contains("cancel") || state.contains("inactive") || state.contains("filled") {
        return Ok(false);
    }
    Err(Fault::Input(format!("unknown order state: {status}")))
}

/// Account values into the account, in USD only.
pub fn account_values<A: Debug>(values: &[A]) -> Result<Account, Fault> {
    let mut id: Option<String> = None;
    let mut cash = None;
    let mut worth = None;
    for value in values {
        let text = format!("{value:?}");
        let currency =
            field(&text, &["currency"]).ok_or_else(|| Fault::Input("an account value has no currency".into()))?;
        if currency != "USD" {
            return Err(Fault::Input(format!("account value is in {currency}, not USD")));
        }
        let tag = field(&text, &["tag"]).ok_or_else(|| Fault::Input("an account value has no tag".into()))?;
        let raw = field(&text, &["value"]).ok_or_else(|| Fault::Input(format!("{tag} has no value")))?;
        let number = parse_number(&raw).ok_or_else(|| Fault::Input(format!("{tag} is not a number")))?;
        if id.is_none() {
            id = field(&text, &["account"]);
        }
        match tag.as_str() {
            "TotalCashValue" => cash = Some(number),
            "NetLiquidation" => worth = Some(number),
            _ => {}
        }
    }
    let id = id.ok_or_else(|| Fault::Input("the account has no id".into()))?;
    let cash = cash.ok_or_else(|| Fault::Input("the account has no cash".into()))?;
    let worth = worth.ok_or_else(|| Fault::Input("the account has no worth".into()))?;
    Ok(Account { id, cash, worth })
}

/// Open orders and those completed today, with the newer state of an order that is in both.
pub fn join(open: Vec<Known>, completed: Vec<Known>) -> Vec<Known> {
    let mut all = open;
    for newer in completed {
        let same = if newer.key.is_empty() {
            None
        } else {
            all.iter().position(|known| known.key == newer.key)
        };
        match same {
            Some(i) => all[i] = newer,
            None => all.push(newer),
        }
    }
    all
}

fn prices(client: &Client, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
    let mut found = ByName::new();
    let mut missing = BTreeSet::new();
    for name in names {
        match price(client, name)? {
            Some(at) => {
                found.insert(name.clone(), at);
            }
            None => {
                missing.insert(name.clone());
            }
        }
    }
    if !missing.is_empty() {
        client
            .market_data_type(MarketDataType::Delayed)
            .map_err(|_| failed("delayed prices"))?;
        for name in &missing {
            if let Some(at) = price(client, name)? {
                found.insert(name.clone(), at);
            }
        }
        let _ = client.market_data_type(MarketDataType::Realtime);
    }
    Ok(found)
}

fn price(client: &Client, name: &str) -> Result<Option<f64>, Fault> {
    let contract = Contract::stock(&request_symbol(name));
    let answer = client.snapshot(&contract).map_err(|_| failed("prices"))?;
    let text = format!("{answer:?}");
    Ok(last_price(&text))
}

fn last_price(text: &str) -> Option<f64> {
    for name in [
        "last",
        "last_price",
        "lastPrice",
        "price",
        "close",
        "delayed_last",
        "delayedLast",
    ] {
        if let Some(at) = field(text, &[name])
            .and_then(|raw| parse_number(&raw))
            .filter(|at| at.is_finite() && *at > 0.0)
        {
            return Some(at);
        }
    }
    let mut rest = text;
    while let Some(at) = rest.find("tick_type: ") {
        let segment = &rest[at..];
        let end = segment.find('}').unwrap_or(segment.len());
        let chunk = &segment[..end];
        let kind = label(&field(chunk, &["tick_type"]).unwrap_or_default());
        if (kind.contains("last") || kind.contains("price"))
            && let Some(at) = field(chunk, &["value"])
                .and_then(|raw| parse_number(&raw))
                .filter(|at| at.is_finite() && *at > 0.0)
        {
            return Some(at);
        }
        rest = &segment["tick_type: ".len()..];
    }
    for start in ["Last(", "Price(", "LastPrice(", "DelayedLastPrice("] {
        if let Some(at) = text.find(start) {
            let after = &text[at + start.len()..];
            let token: String = after
                .chars()
                .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+'))
                .collect();
            if let Some(at) = parse_number(&token).filter(|at| at.is_finite() && *at > 0.0) {
                return Some(at);
            }
        }
    }
    None
}

fn completed_today<O: Debug>(order: &O, day: &str) -> bool {
    let text = format!("{order:?}");
    let Some(time) = field(&text, &["completed_time", "completedTime", "last_fill_time"]) else {
        return true;
    };
    date_of(&time).is_none_or(|date| date == day)
}

fn date_of(time: &str) -> Option<String> {
    let time = time.trim();
    let bytes = time.as_bytes();
    if bytes.len() >= 10
        && bytes[..10].iter().all(|b| b.is_ascii_digit() || *b == b'-')
        && bytes[4] == b'-'
        && bytes[7] == b'-'
    {
        return Some(time[..10].to_owned());
    }
    if bytes.len() >= 8 && bytes[..8].iter().all(u8::is_ascii_digit) {
        return Some(format!("{}-{}-{}", &time[..4], &time[4..6], &time[6..8]));
    }
    None
}

fn today() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = year + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn field(text: &str, names: &[&str]) -> Option<String> {
    for name in names {
        let needle = format!("{name}: ");
        let mut from = 0;
        while let Some(found) = text[from..].find(&needle) {
            let at = from + found;
            let before = text[..at].chars().next_back();
            let boundary = before.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
            if boundary && let Some(value) = take_value(&text[at + needle.len()..]) {
                return Some(value);
            }
            from = at + needle.len();
        }
    }
    None
}

fn take_value(rest: &str) -> Option<String> {
    let first = rest.chars().next()?;
    if first == '"' {
        let mut out = String::new();
        let mut chars = rest[1..].chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some(out),
                '\\' => {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                }
                _ => out.push(c),
            }
        }
        return None;
    }
    if let Some(inner) = rest.strip_prefix("Some(") {
        let mut depth = 1usize;
        for (i, c) in inner.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(inner[..i].to_owned());
                    }
                }
                _ => {}
            }
        }
        return None;
    }
    let end = rest.find([',', '}', ']', '\n']).unwrap_or(rest.len());
    let token = rest[..end].trim();
    if token.is_empty() { None } else { Some(token.to_owned()) }
}

fn parse_number(text: &str) -> Option<f64> {
    let text = text.trim().trim_matches('"');
    if let Ok(number) = text.parse::<f64>() {
        return Some(number);
    }
    if let Some(inner) = text.split_once('(').and_then(|(_, rest)| rest.strip_suffix(')'))
        && let Ok(number) = inner.parse::<f64>()
    {
        return Some(number);
    }
    let mut start = None;
    for (i, c) in text.char_indices() {
        let numeric = c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E');
        match (numeric, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                if let Ok(number) = text[s..i].parse::<f64>() {
                    return Some(number);
                }
                start = None;
            }
            _ => {}
        }
    }
    start.and_then(|s| text[s..].parse::<f64>().ok())
}

fn whole(text: &str) -> Option<u64> {
    let amount = parse_number(text)?;
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    let rounded = amount.round();
    if (amount - rounded).abs() > ROUNDING || rounded > u64::MAX as f64 {
        return None;
    }
    Some(rounded as u64)
}

fn label(text: &str) -> String {
    let trimmed = text.trim().trim_matches('"');
    let last = trimmed.rsplit("::").next().unwrap_or(trimmed);
    last.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    #[allow(dead_code)]
    struct TestContract {
        symbol: String,
    }

    #[derive(Debug)]
    #[allow(dead_code)]
    struct TestPosition {
        account: String,
        contract: TestContract,
        position: f64,
        #[allow(dead_code)]
        avg_cost: f64,
    }

    #[derive(Debug)]
    #[allow(dead_code)]
    struct TestValue {
        account: String,
        tag: String,
        value: String,
        currency: String,
    }

    #[derive(Debug)]
    #[allow(dead_code)]
    struct TestOrder {
        contract: TestContract,
        order: TestOrderFields,
        order_state: TestOrderState,
    }

    #[derive(Debug)]
    #[allow(dead_code)]
    struct TestOrderFields {
        order_ref: String,
        action: String,
        total_quantity: f64,
        order_type: String,
        aux_price: f64,
    }

    #[derive(Debug)]
    #[allow(dead_code)]
    struct TestOrderState {
        status: String,
        filled: f64,
        avg_fill_price: f64,
        completed_time: String,
    }

    fn position(symbol: &str, shares: f64) -> TestPosition {
        TestPosition {
            account: "DU0000001".into(),
            contract: TestContract { symbol: symbol.into() },
            position: shares,
            avg_cost: 0.0,
        }
    }

    fn order(ref_: &str, status: &str) -> TestOrder {
        TestOrder {
            contract: TestContract { symbol: "AAA".into() },
            order: TestOrderFields {
                order_ref: ref_.into(),
                action: "Buy".into(),
                total_quantity: 10.0,
                order_type: "Limit".into(),
                aux_price: 0.0,
            },
            order_state: TestOrderState {
                status: status.into(),
                filled: 0.0,
                avg_fill_price: 0.0,
                completed_time: "".into(),
            },
        }
    }

    #[test]
    fn a_short_or_a_part_of_a_share_is_a_fault() -> Result<(), Fault> {
        assert_eq!(whole_shares(&position("BRK B", 10.0))?, ("BRK B".into(), 10));
        assert!(whole_shares(&position("AAA", -1.0)).is_err());
        assert!(whole_shares(&position("AAA", 1.5)).is_err());
        Ok(())
    }

    #[test]
    fn an_order_is_open_only_while_it_can_still_be_filled() -> Result<(), Fault> {
        let open = order_known(&order("ne-crucible/2026-03-06/AAA/buy", "Submitted"))?;
        assert!(open.open);
        assert_eq!(open.key, "ne-crucible/2026-03-06/AAA/buy");
        for state in ["Cancelled", "Inactive", "Filled", "ApiCancelled"] {
            assert!(!order_known(&order("k", state))?.open, "{state}");
        }
        Ok(())
    }

    #[test]
    fn account_values_must_be_in_usd() -> Result<(), Fault> {
        let values = [
            TestValue {
                account: "DU0000001".into(),
                tag: "NetLiquidation".into(),
                value: "1000.0".into(),
                currency: "USD".into(),
            },
            TestValue {
                account: "DU0000001".into(),
                tag: "TotalCashValue".into(),
                value: "250.0".into(),
                currency: "USD".into(),
            },
        ];
        let account = account_values(&values)?;
        assert_eq!(account.id, "DU0000001");
        assert_eq!(account.worth, 1000.0);
        assert_eq!(account.cash, 250.0);
        let other = [TestValue {
            account: "DU0000001".into(),
            tag: "NetLiquidation".into(),
            value: "1000.0".into(),
            currency: "EUR".into(),
        }];
        assert!(account_values(&other).is_err());
        Ok(())
    }

    #[test]
    fn an_order_in_both_lists_is_there_once_as_the_newer_state() -> Result<(), Fault> {
        let mut open = order_known(&order("k", "Submitted"))?;
        let mut done = order_known(&order("k", "Filled"))?;
        open.filled = 0;
        done.filled = 10;
        let both = join(vec![open], vec![done]);
        assert_eq!(both.len(), 1);
        assert_eq!(both[0].filled, 10);
        assert!(!both[0].open);
        Ok(())
    }

    #[test]
    fn a_class_ticker_is_asked_for_with_a_space_and_comes_back_with_a_dash() {
        assert_eq!(request_symbol("BRK-B"), "BRK B");
        assert_eq!(answer_symbol("BRK B"), "BRK-B");
    }

    #[test]
    fn this_broker_only_reads() {
        assert!(read_only().to_string().contains("only reads"));
    }
}
