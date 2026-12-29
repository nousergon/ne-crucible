//! An account at Interactive Brokers, read through its gateway. It only reads: `place` and `cancel` are faults.

use std::{
    collections::{BTreeMap, BTreeSet},
    thread::sleep,
    time::{Duration, Instant},
};

use ibapi::{
    Error,
    accounts::{AccountSummary, AccountSummaryResult, AccountSummaryTags, Position, PositionUpdate},
    client::blocking::Client,
    contracts::{Contract, SecurityType},
    market_data::{MarketDataType, realtime::Quote},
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
/// An order that ends leaves the list of open ones up to a fifth of a second before it is in the list of ended ones.
const BETWEEN_LISTS: Duration = Duration::from_millis(250);

pub struct Reader {
    client: Client,
    account: String,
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
        held(&self.account, &rows.collect::<Vec<_>>())
    }

    fn prices(&mut self, names: &BTreeSet<String>) -> Result<ByName<f64>, Fault> {
        let what = "the prices";
        let mut asked = Vec::new();
        for name in names {
            let contract = Contract::stock(name.replace('-', " ")).build();
            let answer = self.client.market_data(&contract).snapshot().subscribe();
            asked.push((name, answer.map_err(|e| fault(what, &e))?));
        }
        // All are on their way at once, so they share one end.
        let end = Instant::now() + PATIENCE;
        let mut prices = ByName::new();
        for (name, answer) in asked {
            match answer.collect_to_end_within(end.saturating_duration_since(Instant::now())) {
                Ok(ticks) => {
                    let last = Quote::from_ticks(&ticks).last.unwrap_or(0.0);
                    prices.insert(name.clone(), last);
                }
                Err(Error::Notice(notice)) => warn!(step = "no price", code = notice.code),
                Err(Error::Timeout) => warn!(step = "no price", "the gateway doesn't answer in time"),
                Err(error) => return Err(fault(what, &error)),
            }
        }
        // Without a trade the gateway says 0 or -1.
        prices.retain(|_, last| last.is_finite() && *last > 0.0);
        Ok(prices)
    }

    fn orders(&mut self) -> Result<Vec<Known>, Fault> {
        let what = "the orders";
        let end = Instant::now() + PATIENCE;
        loop {
            let open = self.client.all_open_orders().map_err(|e| fault(what, &e))?;
            let open = open.collect_to_end_within(PATIENCE).map_err(|e| fault(what, &e))?;
            // What had ended before the first list came is in the second one by now.
            sleep(BETWEEN_LISTS);
            let ended = self.client.completed_orders(ApiOnly::No).map_err(|e| fault(what, &e))?;
            let ended = ended.collect_to_end_within(PATIENCE).map_err(|e| fault(what, &e))?;
            let fills = self.client.executions(ExecutionFilter::default());
            let fills = fills.map_err(|e| fault(what, &e))?;
            let fills = fills.collect_to_end_within(PATIENCE).map_err(|e| fault(what, &e))?;
            let fills = fills.into_iter().filter_map(|row| match row {
                Executions::ExecutionData(row) => Some(row.execution),
                Executions::CommissionAndFeesReport(_) => None,
            });
            if let Some(known) = known(open, &ended, &fills.collect::<Vec<_>>())? {
                return Ok(known);
            }
            if Instant::now() >= end {
                return Err(late("the price of the last fill"));
            }
        }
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

/// A share of a class is `BRK B` at the gateway and `BRK-B` everywhere else. No fault repeats what the gateway holds.
fn name(of: &Contract) -> Result<String, Fault> {
    let name = of.symbol.to_string().replace(' ', "-");
    if of.security_type != Some(SecurityType::Stock) || name.is_empty() {
        return Err(Fault::Input("a holding or an order isn't a stock".into()));
    }
    Ok(name)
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

fn held(id: &str, rows: &[Position]) -> Result<ByName<u64>, Fault> {
    // A change that comes while the list is sent makes a second row. The later one is right.
    let last: BTreeMap<i32, &Position> = rows.iter().map(|row| (row.contract.contract_id, row)).collect();
    let mut held = ByName::new();
    for row in last.into_values().filter(|row| row.position != 0.0) {
        if row.account != id {
            return Err(Fault::Input("a holding is in another account".into()));
        }
        if held.insert(name(&row.contract)?, whole(row.position)?).is_some() {
            return Err(Fault::Input("two holdings have the same name".into()));
        }
    }
    Ok(held)
}

/// Each order once. `None` while the last fill of one that ended just now is missing. The gateway has the fills of today
/// only, so an order that ended on an earlier day stays without a price.
fn known(open: Vec<Orders>, ended: &[CompletedOrder], fills: &[Execution]) -> Result<Option<Vec<Known>>, Fault> {
    let mut rows = BTreeMap::new();
    let mut states = BTreeMap::new();
    // As with holdings, the later of two rows is right.
    for row in open {
        match row {
            Orders::OpenOrder(row) => {
                // An order that the gateway hasn't numbered yet has only its sender's number.
                let id = (row.order.perm_id, row.order.client_id, row.order.order_id);
                rows.insert(id, row);
            }
            Orders::OrderStatus(row) => {
                states.insert((row.perm_id, row.client_id, row.order_id), row);
            }
        }
    }
    let mut known = Vec::new();
    let mut just_now = BTreeSet::new();
    for (id, row) in rows {
        if ended.iter().any(|ended| id.0 != 0 && ended.order.perm_id == id.0) {
            just_now.insert(id.0);
            continue;
        }
        let state = states.get(&id);
        let state = state.ok_or_else(|| Fault::Input("an open order has no state".into()))?;
        let shares = row.order.total_quantity;
        let average = state.average_fill_price.unwrap_or(0.0);
        known.push(one(&row.contract, &row.order, shares, state, average)?);
    }
    for row in ended {
        let state = row.status();
        // Its own row has no price. The last of its fills has the mean of them all.
        let of = fills.iter().filter(|fill| fill.perm_id == state.perm_id);
        let last = of.max_by(|a, b| a.cumulative_quantity.total_cmp(&b.cumulative_quantity));
        let so_far = last.map_or(0.0, |last| last.cumulative_quantity);
        if so_far != state.filled && (last.is_some() || just_now.contains(&state.perm_id)) {
            return Ok(None);
        }
        let average = last.map_or(0.0, |last| last.average_price);
        let shares = state.filled + state.remaining;
        known.push(one(&row.contract, &row.order, shares, &state, average)?);
    }
    Ok(Some(known))
}

fn one(
    contract: &Contract,
    order: &ibapi::orders::Order,
    shares: f64,
    state: &OrderStatus,
    average: f64,
) -> Result<Known, Fault> {
    let name = name(contract)?;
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
        average: if filled == 0 { 0.0 } else { average },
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
        Contract::stock(symbol).build()
    }

    fn position(symbol: &str, position: f64) -> Position {
        Position {
            account: ID.into(),
            contract: Contract {
                contract_id: symbol.len() as i32,
                ..stock(symbol)
            },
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
        let rows = [position("BRK B", 10.0), position("AAA", 0.0)];
        assert_eq!(held(ID, &rows)?, [("BRK-B".to_owned(), 10)].into());
        assert!(held(ID, &[position("AAA", -1.0)]).is_err());
        assert!(held(ID, &[position("AAA", 1.5)]).is_err());
        assert!(held("OTHER", &rows).is_err());
        assert!(held(ID, &[position("BRK B", 10.0), position("BRK B", 0.0)])?.is_empty());
        // Two contracts with one name. The number in the test is the length of the symbol.
        let mut other = position("BRK B", 5.0);
        other.contract.contract_id = 9;
        assert!(held(ID, &[position("BRK B", 10.0), other]).is_err());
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

    fn all(open: Vec<Orders>, ended: &[CompletedOrder], fills: &[Execution]) -> Result<Vec<Known>, Fault> {
        known(open, ended, fills)?.ok_or_else(|| late("a fill"))
    }

    #[test]
    fn an_ended_order_shows_what_is_left_of_it_as_its_size() -> Result<(), Fault> {
        let fills = [fill(7, 4.0, 90.0), fill(7, 6.0, 95.0), fill(8, 6.0, 1.0)];
        let of = &all(Vec::new(), &[ended(7, OrderStatusKind::Cancelled, 4.0, 6.0)], &fills)?[0];
        assert_eq!((of.order.shares, of.filled, of.average, of.open), (10, 6, 95.0, false));
        Ok(())
    }

    #[test]
    fn an_order_that_ends_between_two_lists_is_there_twice_or_without_its_price() -> Result<(), Fault> {
        let before = || Vec::from(open(7, 4.0, 90.0));
        let of = &all(before(), &[], &[])?[0];
        assert_eq!((of.order.shares, of.filled, of.average, of.open), (10, 4, 90.0, true));

        let done = [ended(7, OrderStatusKind::Filled, 0.0, 10.0)];
        let both = all(before(), &done, &[fill(7, 10.0, 96.0)])?;
        assert_eq!((both.len(), both[0].filled, both[0].average), (1, 10, 96.0));
        assert_eq!(known(before(), &done, &[])?, None);
        assert_eq!(known(Vec::new(), &done, &[fill(7, 4.0, 90.0)])?, None);
        assert_eq!(all(Vec::new(), &done, &[])?[0].average, 0.0, "of an earlier day");
        Ok(())
    }

    #[test]
    fn a_whole_order_that_is_still_called_submitted_is_waited_for() -> Result<(), Fault> {
        assert!(!all(open(7, 10.0, 90.0).into(), &[], &[])?[0].open);
        Ok(())
    }

    #[test]
    fn a_state_that_nobody_knows_counts_as_open() {
        let odd = ended(7, OrderStatusKind::Unknown("Odd".into()), 10.0, 0.0);
        assert!(known(Vec::new(), &[odd], &[]).is_err());
    }

    #[test]
    fn a_fault_repeats_what_the_gateway_said() {
        let error = Error::InvalidArgument("account 1234".into());
        assert!(!fault("the account", &error).to_string().contains("1234"));
    }
}
