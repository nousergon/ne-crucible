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
    orders::{ByName, Order, ROUNDING, Side},
};

/// For one answer. The gateway needs up to 12 seconds for a price that nobody trades.
const PATIENCE: Duration = Duration::from_secs(15);
/// An order that ends is in none of the gateway's lists for up to a fifth of a second.
const BETWEEN_LISTS: Duration = Duration::from_millis(250);

pub struct Reader {
    client: Client,
    account: String,
    /// The gateway's numbers of all orders that were open in an earlier answer.
    seen: BTreeSet<i64>,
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
            seen: BTreeSet::new(),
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
                Err(Error::Notice(notice)) => warn!(step = "no price", name, code = notice.code),
                Err(Error::Timeout) => warn!(step = "no price", name, code = "late"),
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
            // In this order, so that an order that ends in between is in the later list.
            let open = self.client.all_open_orders().map_err(|e| fault(what, &e))?;
            let open = open.collect_to_end_within(PATIENCE).map_err(|e| fault(what, &e))?;
            let ended = self.client.completed_orders(ApiOnly::No).map_err(|e| fault(what, &e))?;
            let ended = ended.collect_to_end_within(PATIENCE).map_err(|e| fault(what, &e))?;
            let fills = self.client.executions(ExecutionFilter::default());
            let fills = fills.map_err(|e| fault(what, &e))?;
            let fills = fills.collect_to_end_within(PATIENCE).map_err(|e| fault(what, &e))?;
            let fills = fills.into_iter().filter_map(|row| match row {
                Executions::ExecutionData(row) => Some(row.execution),
                Executions::CommissionAndFeesReport(_) => None,
            });
            let known = known(open, &ended, &fills.collect::<Vec<_>>())?;
            if !gap(&self.seen, &known) {
                let open = known.iter().filter(|(number, of)| *number != 0 && of.open);
                self.seen.extend(open.map(|(number, _)| *number));
                return Ok(known.into_iter().map(|(_, of)| of).collect());
            }
            if Instant::now() >= end {
                return Err(Fault::Input("an order is in none of the gateway's lists".into()));
            }
            sleep(BETWEEN_LISTS);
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

/// A share of a class is `BRK B` at the gateway and `BRK-B` everywhere else.
fn name(of: &Contract) -> Result<String, Fault> {
    let name = of.symbol.to_string().replace(' ', "-");
    if of.security_type != Some(SecurityType::Stock) || name.is_empty() {
        return Err(Fault::Input(format!("{name} isn't a stock")));
    }
    Ok(name)
}

fn whole(name: &str, shares: f64) -> Result<u64, Fault> {
    if !(shares >= 0.0 && shares.fract() == 0.0 && shares < 1e15) {
        return Err(Fault::Input(format!("{name}: {shares} is no number of whole shares")));
    }
    Ok(shares as u64)
}

fn account(id: &str, rows: &[AccountSummary]) -> Result<Account, Fault> {
    let money = |tag: &str| {
        let row = rows.iter().find(|row| row.account == id && row.tag == tag);
        let row = row.filter(|row| row.currency == "USD");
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
    let mut held = ByName::new();
    for row in rows.iter().filter(|row| row.position != 0.0) {
        if row.account != id {
            return Err(Fault::Input("a holding is in another account".into()));
        }
        let name = name(&row.contract)?;
        held.insert(name.clone(), whole(&name, row.position)?);
    }
    Ok(held)
}

/// Each order once, with the gateway's number for it.
fn known(open: Vec<Orders>, ended: &[CompletedOrder], fills: &[Execution]) -> Result<Vec<(i64, Known)>, Fault> {
    let mut rows = BTreeMap::new();
    let mut states = BTreeMap::new();
    // A change that comes while the list is sent makes a second row. The later one is right.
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
    for (id, row) in rows {
        if ended.iter().any(|ended| id.0 != 0 && ended.order.perm_id == id.0) {
            continue;
        }
        let state = states.get(&id);
        let state = state.ok_or_else(|| Fault::Input("an open order has no state".into()))?;
        let shares = row.order.total_quantity;
        let average = state.average_fill_price.unwrap_or(0.0);
        known.push((id.0, one(&row.contract, &row.order, shares, state, average)?));
    }
    for row in ended {
        let state = row.status();
        // Its own row has no price. The last of its fills has the mean of them all.
        let of = fills.iter().filter(|fill| fill.perm_id == state.perm_id);
        let last = of.max_by(|a, b| a.cumulative_quantity.total_cmp(&b.cumulative_quantity));
        let last = last.filter(|last| (last.cumulative_quantity - state.filled).abs() < ROUNDING);
        let average = last.map_or(0.0, |last| last.average_price);
        let shares = state.filled + state.remaining;
        known.push((state.perm_id, one(&row.contract, &row.order, shares, &state, average)?));
    }
    Ok(known)
}

fn one(
    contract: &Contract,
    order: &ibapi::orders::Order,
    shares: f64,
    state: &OrderStatus,
    average: f64,
) -> Result<Known, Fault> {
    let name = name(contract)?;
    if let OrderStatusKind::Unknown(state) = &state.status {
        return Err(Fault::Input(format!("{name}: {state} is no known state of an order")));
    }
    let (shares, filled) = (whole(&name, shares)?, whole(&name, state.filled)?);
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

/// Whether an order that was open before is missing now, or has ended without the price of its fills. Both pass within
/// a moment.
fn gap(seen: &BTreeSet<i64>, known: &[(i64, Known)]) -> bool {
    let whole = |number: &i64| {
        let of = known.iter().find(|(known, _)| known == number);
        of.is_some_and(|(_, of)| of.filled == 0 || of.average > 0.0)
    };
    !seen.iter().all(whole)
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
        let rows = [position("BRK B", 10.0), position("AAA", 0.0)];
        assert_eq!(held(ID, &rows)?, [("BRK-B".to_owned(), 10)].into());
        assert!(held(ID, &[position("AAA", -1.0)]).is_err());
        assert!(held(ID, &[position("AAA", 1.5)]).is_err());
        assert!(held("OTHER", &rows).is_err());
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
        assert!(account(ID, &all("OTHER", "USD")).is_err());
        assert!(account(ID, &all(ID, "USD")[..1]).is_err());
        Ok(())
    }

    #[test]
    fn an_ended_order_shows_what_is_left_of_it_as_its_size() -> Result<(), Fault> {
        let fills = [fill(7, 4.0, 90.0), fill(7, 6.0, 95.0), fill(8, 6.0, 1.0)];
        let known = known(Vec::new(), &[ended(7, OrderStatusKind::Cancelled, 4.0, 6.0)], &fills)?;
        let of = &known[0].1;
        assert_eq!((of.order.shares, of.filled, of.average, of.open), (10, 6, 95.0, false));
        Ok(())
    }

    #[test]
    fn an_order_that_ends_between_two_lists_is_there_twice_or_not_at_all() -> Result<(), Fault> {
        let before = known(open(7, 4.0, 90.0).into(), &[], &[])?;
        let of = &before[0].1;
        assert_eq!((of.order.shares, of.filled, of.average, of.open), (10, 4, 90.0, true));
        let seen = [7].into();
        assert!(!gap(&seen, &before));
        assert!(gap(&seen, &[]), "in no list");

        let done = [ended(7, OrderStatusKind::Filled, 0.0, 10.0)];
        let both = known(open(7, 4.0, 90.0).into(), &done, &[fill(7, 4.0, 90.0)])?;
        assert_eq!((both.len(), both[0].1.filled), (1, 10));
        assert!(gap(&seen, &both), "the price of its last fill isn't there yet");
        assert!(!gap(&seen, &known(Vec::new(), &done, &[fill(7, 10.0, 96.0)])?));
        Ok(())
    }

    #[test]
    fn a_whole_order_that_is_still_called_submitted_is_waited_for() -> Result<(), Fault> {
        assert!(!known(open(7, 10.0, 90.0).into(), &[], &[])?[0].1.open);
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
