//! An account at Interactive Brokers, read through its gateway. It only reads: `place` and `cancel` are faults.

use std::{
    collections::{BTreeMap, BTreeSet},
    thread::sleep,
    time::{Duration, Instant, SystemTime},
};

use ibapi::{
    Error, WireTime,
    accounts::{AccountSummary, AccountSummaryResult, AccountSummaryTags, Position, PositionUpdate},
    client::blocking::Client,
    contracts::{Contract, SecurityType},
    market_data::{MarketDataType, realtime::Quote},
    notices::{Notice, TwsLink},
    orders::{
        Action, ApiOnly, CompletedOrder, Execution, ExecutionFilter, Executions, OrderStatus, OrderStatusKind,
        OrderType, Orders,
    },
};
use tracing::warn;

use super::{Account, Broker, Key, Known, Ticket};
use crate::{
    Fault,
    orders::{ByName, Order, Side},
};

/// For one answer. The gateway needs up to 12 seconds for a price that nobody trades.
const PATIENCE: Duration = Duration::from_secs(15);
/// An order that ends is in none of the gateway's lists for up to a fifth of a second.
const BETWEEN_ANSWERS: Duration = Duration::from_millis(250);

pub struct Reader {
    client: Client,
    account: String,
    names: Names,
}

impl Reader {
    /// `client` tells the programs at one gateway apart. If the gateway has any other account, it is a fault.
    pub fn connect(address: &str, client: i32, account: &str) -> Result<Self, Fault> {
        let client = Client::builder()
            .address(address)
            .client_id(client)
            // A lost connection ends the run, and the next one asks for everything again.
            .max_reconnect_attempts(0)
            .one_shot_timeout(PATIENCE)
            .connect()
            .map_err(|error| fault("the connection", &error))?;
        if client.handshake_managed_accounts() != [account] {
            return Err(Fault::Rule("the gateway has another account than the settings".into()));
        }
        // Live prices still come where the account may have them.
        let delayed = client.switch_market_data_type(MarketDataType::Delayed);
        delayed.map_err(|error| fault("delayed prices", &error))?;
        Ok(Self {
            client,
            account: account.to_owned(),
            names: Names::default(),
        })
    }
}

impl Reader {
    /// An answer counts only if this holds after it. While the gateway has lost the broker it gives empty lists and
    /// knows no stock. One such time ends the run, like a lost connection.
    fn linked(&self) -> Result<(), Fault> {
        let lost = matches!(self.client.link_state().tws, TwsLink::Lost { .. });
        if lost || self.client.restored_outages().count > 0 {
            return Err(Fault::Input("the gateway lost its connection to the broker".into()));
        }
        Ok(())
    }

    fn fills(&self, last_n_days: i32, end: Instant) -> Result<Vec<Execution>, Fault> {
        let what = "the fills";
        let days = ExecutionFilter {
            last_n_days,
            ..Default::default()
        };
        let rows = self.client.executions(days).map_err(|e| fault(what, &e))?;
        let rows = rows.collect_to_end_within(left(end)).map_err(|e| fault(what, &e))?;
        let rows = rows.into_iter().filter_map(|row| match row {
            Executions::ExecutionData(row) => Some(row.execution),
            Executions::CommissionAndFeesReport(_) => None,
        });
        Ok(rows.collect())
    }

    fn lists(&self, end: Instant) -> Result<Lists, Fault> {
        let what = "the orders";
        let open = self.client.all_open_orders().map_err(|e| fault(what, &e))?;
        let open = open.collect_to_end_within(left(end)).map_err(|e| fault(what, &e))?;
        let ended = self.client.completed_orders(ApiOnly::No).map_err(|e| fault(what, &e))?;
        let ended = ended.collect_to_end_within(left(end)).map_err(|e| fault(what, &e))?;
        let (week, today) = (self.fills(7, end)?, self.fills(0, end)?);
        self.linked()?;
        Ok(Lists {
            open,
            ended,
            week,
            today,
        })
    }
}

impl Broker for Reader {
    fn account(&mut self) -> Result<Account, Fault> {
        let tags = [
            AccountSummaryTags::NET_LIQUIDATION,
            AccountSummaryTags::TOTAL_CASH_VALUE,
        ];
        let what = "the account";
        let asked = self.client.account_summary("All", &tags).map_err(|e| fault(what, &e))?;
        // After the end the gateway goes on with changes, so the crate's own collecting doesn't stop here.
        let ends = |rows: &[AccountSummaryResult]| matches!(rows.last(), Some(AccountSummaryResult::End));
        let rows = asked.collect_until(PATIENCE, ends).map_err(|e| fault(what, &e.error))?;
        if !ends(&rows) {
            return Err(late(what));
        }
        let rows = rows.into_iter().filter_map(|row| match row {
            AccountSummaryResult::Summary(row) => Some(row),
            AccountSummaryResult::End => None,
        });
        self.linked()?;
        account(&self.account, &rows.collect::<Vec<_>>())
    }

    fn held(&mut self) -> Result<ByName<u64>, Fault> {
        let what = "the holdings";
        let asked = self.client.positions().map_err(|e| fault(what, &e))?;
        let ends = |rows: &[PositionUpdate]| matches!(rows.last(), Some(PositionUpdate::End));
        let rows = asked.collect_until(PATIENCE, ends).map_err(|e| fault(what, &e.error))?;
        if !ends(&rows) {
            return Err(late(what));
        }
        let rows = rows.into_iter().filter_map(|row| match row {
            PositionUpdate::Position(row) => Some(row),
            PositionUpdate::End => None,
        });
        self.linked()?;
        held(&mut self.names, &self.account, &rows.collect::<Vec<_>>())
    }

    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
        let what = "the prices";
        let mut asked = Vec::new();
        for name in names {
            let mut contract = Contract::stock(name.replace('-', " ")).build();
            // 0 stands for none.
            contract.contract_id = self.names.0.get(name).copied().unwrap_or(0);
            let answer = self.client.market_data(&contract).snapshot().subscribe();
            asked.push((name, answer.map_err(|e| fault(what, &e))?));
        }
        // All are on their way at once, so they share one end.
        let end = Instant::now() + PATIENCE;
        let mut prices = ByName::new();
        for (name, answer) in asked {
            match answer.collect_to_end_within(left(end)) {
                Ok(ticks) => {
                    if let Some(last) = price(Quote::from_ticks(&ticks).last)? {
                        prices.insert(name.clone(), last);
                    }
                }
                Err(Error::Notice(notice)) if no_such_stock(&notice) => {
                    warn!(step = "no price", "the gateway doesn't know a stock");
                }
                Err(error) => return Err(fault(what, &error)),
            }
        }
        self.linked()?;
        Ok(prices)
    }

    fn orders(&mut self) -> Result<Vec<Known>, Fault> {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let now = now.map_err(|_| Fault::Input("the clock is wrong".into()))?.as_secs() as i64;
        let end = Instant::now() + PATIENCE;
        settled(end, || {
            let lists = self.lists(end)?;
            known(&mut self.names, &lists, now)
        })
    }

    fn place(&mut self, _: &Ticket) -> Result<(), Fault> {
        Err(only_reads())
    }

    fn cancel(&mut self, _: &Key) -> Result<(), Fault> {
        Err(only_reads())
    }
}

fn only_reads() -> Fault {
    Fault::Rule("this broker only reads".into())
}

/// Without the gateway's own words, which may name the account.
fn fault(what: &str, error: &Error) -> Fault {
    Fault::Input(match error {
        Error::Notice(notice) => format!("{what}: the gateway answers with code {}", notice.code),
        Error::Timeout => return late(what),
        _ => format!("{what}: the connection to the gateway broke"),
    })
}

fn late(what: &str) -> Fault {
    Fault::Input(format!("{what}: the gateway doesn't answer in time"))
}

fn left(end: Instant) -> Duration {
    end.saturating_duration_since(Instant::now())
}

/// The gateway's number of the stock behind each name, from all holdings and orders of this run.
#[derive(Default)]
struct Names(BTreeMap<String, i32>);

impl Names {
    /// A share of a class is `BRK B` at the gateway and `BRK-B` everywhere else. No fault repeats what the gateway
    /// holds.
    fn of(&mut self, stock: &Contract) -> Result<String, Fault> {
        let name = stock.symbol.to_string().replace(' ', "-");
        if stock.security_type != Some(SecurityType::Stock) || stock.currency != "USD" || name.is_empty() {
            return Err(Fault::Input("a holding or an order isn't a stock in USD".into()));
        }
        let number = stock.contract_id;
        if number == 0 || *self.0.entry(name.clone()).or_insert(number) != number {
            return Err(Fault::Input("a name stands for two stocks or for none".into()));
        }
        Ok(name)
    }
}

/// The code alone also stands for a name that fits several stocks.
fn no_such_stock(notice: &Notice) -> bool {
    notice.code == 200 && notice.message.starts_with("No security definition")
}

/// `None` if the stock never traded: the gateway then says 0 or -1. An answer without any word on it isn't whole.
fn price(last: Option<f64>) -> Result<Option<f64>, Fault> {
    let last = last.filter(|last| last.is_finite());
    let last = last.ok_or_else(|| Fault::Input("a price has no usable value".into()))?;
    Ok(Some(last).filter(|last| *last > 0.0))
}

fn whole(shares: f64) -> Result<u64, Fault> {
    if !(shares >= 0.0 && shares.fract() == 0.0 && shares < 1e15) {
        return Err(Fault::Input(
            "a holding or an order isn't a number of whole shares".into(),
        ));
    }
    Ok(shares as u64)
}

fn account(id: &str, rows: &[AccountSummary]) -> Result<Account, Fault> {
    let money = |tag: &str| {
        let mut rows = rows.iter().filter(|row| row.account == id && row.currency == "USD");
        let row = rows.find(|row| row.tag == tag);
        let amount = row.and_then(|row| row.value.parse::<f64>().ok());
        let amount = amount.filter(|amount| amount.is_finite());
        amount.ok_or_else(|| Fault::Input(format!("the account has no usable {tag} in USD")))
    };
    Ok(Account {
        id: id.to_owned(),
        cash: money(AccountSummaryTags::TOTAL_CASH_VALUE)?,
        worth: money(AccountSummaryTags::NET_LIQUIDATION)?,
    })
}

fn held(names: &mut Names, id: &str, rows: &[Position]) -> Result<ByName<u64>, Fault> {
    // A change that comes while the list is sent makes a second row. The later one is right.
    let last: BTreeMap<i32, &Position> = rows.iter().map(|row| (row.contract.contract_id, row)).collect();
    let mut held = ByName::new();
    for row in last.into_values().filter(|row| row.position != 0.0) {
        if row.account != id {
            return Err(Fault::Input("a holding is in another account".into()));
        }
        held.insert(names.of(&row.contract)?, whole(row.position)?);
    }
    Ok(held)
}

/// What the gateway says about orders, one list after the other.
#[derive(Default)]
struct Lists {
    open: Vec<Orders>,
    /// Also of earlier days.
    ended: Vec<CompletedOrder>,
    week: Vec<Execution>,
    today: Vec<Execution>,
}

/// By the gateway's number. An order without one yet has only its sender's numbers.
type ById = BTreeMap<(i64, i32, i32), Known>;

/// Asks until two whole answers in a row have the same orders, so that one between two lists is missed in at most the
/// first. The later answer is right.
fn settled(end: Instant, mut ask: impl FnMut() -> Result<Option<ById>, Fault>) -> Result<Vec<Known>, Fault> {
    let mut before = None;
    loop {
        let now = ask()?;
        if Instant::now() >= end {
            return Err(late("all orders and their prices"));
        }
        if let (Some(before), Some(now)) = (&before, &now)
            && ById::keys(before).eq(now.keys())
        {
            return Ok(now.values().cloned().collect());
        }
        before = now;
        sleep(BETWEEN_ANSWERS);
    }
}

/// Each order once. `None` if the lists don't fit together yet: the price of a filled order is missing, or an order
/// doesn't know of a fill.
fn known(names: &mut Names, lists: &Lists, now: i64) -> Result<Option<ById>, Fault> {
    let mut states = BTreeMap::new();
    for row in &lists.open {
        if let Orders::OrderStatus(row) = row {
            states.insert(id(row.perm_id, row.client_id, row.order_id), row);
        }
    }
    let mut known = ById::new();
    // Of two rows of one order the later is right, and one that has ended doesn't open again.
    for row in &lists.open {
        if let Orders::OpenOrder(row) = row {
            let id = id(row.order.perm_id, row.order.client_id, row.order.order_id);
            let state = states.get(&id);
            let state = state.ok_or_else(|| Fault::Input("an open order has no state".into()))?;
            known.insert(
                id,
                one(names.of(&row.contract)?, &row.order, row.order.total_quantity, state)?,
            );
        }
    }
    for row in lists.ended.iter().filter(|row| !long_ago(row, now)) {
        let mut state = row.status();
        if state.perm_id == 0 {
            return Err(Fault::Input("an order that ended has no number".into()));
        }
        // Its own row has no price. The last of its fills has the mean of them all.
        let of = lists.week.iter().filter(|fill| fill.perm_id == state.perm_id);
        let last = of.max_by(|a, b| a.cumulative_quantity.total_cmp(&b.cumulative_quantity));
        let last = last.filter(|last| last.cumulative_quantity == state.filled);
        state.average_fill_price = last.map(|last| last.average_price);
        let shares = state.filled + state.remaining;
        known.insert(
            id(state.perm_id, 0, 0),
            one(names.of(&row.contract)?, &row.order, shares, &state)?,
        );
    }
    let priced = |of: &Known| of.filled == 0 || (of.average.is_finite() && of.average > 0.0);
    let counted = |fill: &Execution| {
        let of = known.get(&id(fill.perm_id, fill.client_id, fill.order_id));
        of.is_some_and(|of| of.filled as f64 >= fill.cumulative_quantity)
    };
    Ok((known.values().all(priced) && lists.today.iter().all(counted)).then_some(known))
}

fn id(number: i64, client: i32, order: i32) -> (i64, i32, i32) {
    if number == 0 {
        (0, client, order)
    } else {
        (number, 0, 0)
    }
}

/// Whether an order ended more than two days ago, so on an earlier day in any time zone. The gateway may write the time
/// in its own zone. An order whose time can't be read counts as one of today.
fn long_ago(of: &CompletedOrder, now: i64) -> bool {
    let at = match of.order_state.completed_time_parsed() {
        Some(WireTime::Utc(at)) => at.unix_timestamp(),
        Some(WireTime::Zoned { local, .. }) => local.assume_utc().unix_timestamp(),
        _ => return false,
    };
    now - at > 2 * 24 * 60 * 60
}

fn one(name: String, order: &ibapi::orders::Order, shares: f64, state: &OrderStatus) -> Result<Known, Fault> {
    if matches!(state.status, OrderStatusKind::Unknown(_)) {
        return Err(Fault::Input("an order is in a state that nobody knows".into()));
    }
    let (shares, filled) = (whole(shares)?, whole(state.filled)?);
    let stop = order.order_type == Some(OrderType::Stop);
    Ok(Known {
        key: order.order_ref.clone(),
        order: Order {
            side: match order.action {
                Action::Buy => Side::Buy,
                Action::Sell | Action::SellShort | Action::SellLong => Side::Sell,
            },
            name,
            shares,
        },
        stop: order.aux_price.filter(|_| stop),
        filled,
        average: state.average_fill_price.filter(|_| filled > 0).unwrap_or(0.0),
        // A whole one may still be called submitted.
        open: state.outcome().is_none(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ibapi::orders::{OrderData, OrderState};

    const ID: &str = "PAPER";

    fn stock(symbol: &str) -> Contract {
        let mut stock = Contract::stock(symbol).build();
        // Enough to tell them apart here.
        stock.contract_id = symbol.len() as i32;
        stock
    }

    fn position(symbol: &str, position: f64) -> Position {
        Position {
            account: ID.into(),
            contract: stock(symbol),
            position,
            ..Default::default()
        }
    }

    fn sent(number: i64, unfilled: f64, filled: f64) -> ibapi::orders::Order {
        ibapi::orders::Order {
            perm_id: number,
            order_ref: "ne-crucible/2026-03-06/AAA/buy".into(),
            total_quantity: unfilled,
            filled_quantity: filled,
            ..Default::default()
        }
    }

    fn open(number: i64, filled: f64, average: f64) -> [Orders; 2] {
        let row = OrderData {
            contract: stock("AAA"),
            order: sent(number, 10.0, 0.0),
            ..Default::default()
        };
        let state = OrderStatus {
            perm_id: number,
            filled,
            remaining: 10.0 - filled,
            average_fill_price: Some(average),
            ..Default::default()
        };
        [Orders::OpenOrder(row), Orders::OrderStatus(state)]
    }

    fn ended(number: i64, status: OrderStatusKind, unfilled: f64, filled: f64) -> CompletedOrder {
        CompletedOrder {
            contract: stock("AAA"),
            order: sent(number, unfilled, filled),
            order_state: OrderState {
                status,
                ..Default::default()
            },
        }
    }

    fn fill(number: i64, so_far: f64, average: f64) -> Execution {
        Execution {
            perm_id: number,
            cumulative_quantity: so_far,
            average_price: average,
            ..Default::default()
        }
    }

    #[test]
    fn a_short_or_a_part_of_a_share_or_a_foreign_account_is_a_holding() -> Result<(), Fault> {
        let of = |id: &str, rows: &[Position]| held(&mut Names::default(), id, rows);
        let rows = [position("BRK B", 10.0), position("AAA", 0.0)];
        assert_eq!(of(ID, &rows)?, [("BRK-B".to_owned(), 10)].into());
        assert!(of(ID, &[position("AAA", -1.0)]).is_err());
        assert!(of(ID, &[position("AAA", 1.5)]).is_err());
        assert!(of("OTHER", &rows).is_err());
        assert!(of(ID, &[position("BRK B", 10.0), position("BRK B", 0.0)])?.is_empty());
        let mut abroad = position("AAA", 1.0);
        abroad.contract.currency = "CAD".into();
        assert!(of(ID, &[abroad]).is_err());
        // Two stocks with one name.
        let mut other = position("BRK B", 5.0);
        other.contract.contract_id = 9;
        assert!(of(ID, &[position("BRK B", 10.0), other]).is_err());
        Ok(())
    }

    #[test]
    fn money_of_another_currency_or_account_is_counted() -> Result<(), Fault> {
        let row = |account: &str, tag: &str, currency: &str| AccountSummary {
            account: account.into(),
            tag: tag.into(),
            value: "12.5".into(),
            currency: currency.into(),
        };
        let all = |id: &str, currency: &str| [row(id, "NetLiquidation", "USD"), row(id, "TotalCashValue", currency)];
        assert_eq!(account(ID, &all(ID, "USD"))?.cash, 12.5);
        assert!(account(ID, &all(ID, "EUR")).is_err());
        assert!(account(ID, &[all(ID, "EUR"), all(ID, "USD")].concat()).is_ok());
        assert!(account(ID, &all("OTHER", "USD")).is_err());
        assert!(account(ID, &all(ID, "USD")[..1]).is_err());
        Ok(())
    }

    const NOW: i64 = 1_800_000_000;

    fn lists(open: &[Orders], ended: &[CompletedOrder], fills: &[Execution]) -> Lists {
        Lists {
            open: open.into(),
            ended: ended.into(),
            week: fills.into(),
            today: fills.into(),
        }
    }

    fn fit(lists: &Lists) -> Result<Option<ById>, Fault> {
        known(&mut Names::default(), lists, NOW)
    }

    fn all(lists: &Lists) -> Result<Vec<Known>, Fault> {
        let known = fit(lists)?.ok_or_else(|| late("a fill"))?;
        Ok(known.into_values().collect())
    }

    #[test]
    fn an_ended_order_shows_what_is_left_of_it_as_its_size() -> Result<(), Fault> {
        let done = [ended(7, OrderStatusKind::Cancelled, 4.0, 6.0)];
        let of = &all(&lists(&[], &done, &[fill(7, 4.0, 90.0), fill(7, 6.0, 95.0)]))?[0];
        assert_eq!((of.order.shares, of.filled, of.average, of.open), (10, 6, 95.0, false));
        Ok(())
    }

    #[test]
    fn an_order_that_ends_between_two_lists_is_there_twice() -> Result<(), Fault> {
        let before = open(7, 4.0, 90.0);
        let of = &all(&lists(&before, &[], &[]))?[0];
        assert_eq!((of.order.shares, of.filled, of.average, of.open), (10, 4, 90.0, true));

        let done = [ended(7, OrderStatusKind::Filled, 0.0, 10.0)];
        let both = all(&lists(&before, &done, &[fill(7, 10.0, 96.0)]))?;
        assert_eq!((both.len(), both[0].filled, both[0].average), (1, 10, 96.0));
        Ok(())
    }

    #[test]
    fn a_filled_order_without_its_price_or_a_fill_without_its_order_counts_as_whole() -> Result<(), Fault> {
        let mut done = ended(7, OrderStatusKind::Filled, 0.0, 10.0);
        let part = lists(&[], &[done.clone()], &[fill(7, 4.0, 90.0)]);
        assert_eq!(fit(&part)?, None);
        assert_eq!(fit(&lists(&[], &[done.clone()], &[]))?, None);
        assert_eq!(fit(&lists(&open(7, 4.0, 0.0), &[], &[]))?, None);
        assert_eq!(fit(&lists(&[], &[], &[fill(7, 10.0, 96.0)]))?, None);
        assert_eq!(fit(&lists(&open(7, 4.0, 90.0), &[], &[fill(7, 10.0, 96.0)]))?, None);

        // 1,800,000,000 is 2027-01-15 08:00 in UTC.
        for (at, left_out) in [
            ("20270112 23:00:00 US/Eastern", true),
            ("20270114 23:00:00 US/Eastern", false),
            ("20270112-23:00:00", true),
            ("20270115-07:59:59", false),
        ] {
            done.order_state.completed_time = at.into();
            let known = fit(&lists(&[], &[done.clone()], &[]))?;
            assert_eq!(known.is_some_and(|known| known.is_empty()), left_out, "{at}");
        }
        Ok(())
    }

    #[test]
    fn an_order_that_is_in_no_list_for_a_moment_is_missed() -> Result<(), Fault> {
        let (start, gap) = (Instant::now(), Duration::from_millis(200));
        let done = [ended(7, OrderStatusKind::Filled, 0.0, 10.0)];
        let whole = lists(&[], &done, &[fill(7, 10.0, 96.0)]);
        let none = Lists::default();
        let ask = || fit(if start.elapsed() < gap { &none } else { &whole });
        assert_eq!(settled(start + PATIENCE, ask)?.len(), 1);
        assert!(settled(start, ask).is_err(), "after the end");
        Ok(())
    }

    #[test]
    fn a_whole_order_that_is_still_called_submitted_is_waited_for() -> Result<(), Fault> {
        assert!(!all(&lists(&open(7, 10.0, 90.0), &[], &[]))?[0].open);
        Ok(())
    }

    #[test]
    fn a_state_that_nobody_knows_counts_as_open() {
        let odd = ended(7, OrderStatusKind::Unknown("Odd".into()), 10.0, 0.0);
        assert!(fit(&lists(&[], &[odd], &[])).is_err());
    }

    #[test]
    fn two_orders_without_a_number_or_two_stocks_with_one_name_become_one() {
        let done = |number| ended(number, OrderStatusKind::Cancelled, 10.0, 0.0);
        assert!(fit(&lists(&[], &[done(0)], &[])).is_err());
        let mut other = done(8);
        other.contract.contract_id = 9;
        assert!(fit(&lists(&open(7, 0.0, 0.0), &[other], &[])).is_err());
    }

    #[test]
    fn a_price_that_is_no_number_or_never_came_counts_as_never_traded() -> Result<(), Fault> {
        assert_eq!((price(Some(9.5))?, price(Some(-1.0))?), (Some(9.5), None));
        assert!(price(None).is_err() && price(Some(f64::NAN)).is_err());
        Ok(())
    }

    #[test]
    fn a_fault_repeats_what_the_gateway_said() {
        let error = Error::InvalidArgument("account 1234".into());
        assert!(!fault("the account", &error).to_string().contains("1234"));
    }
}
