//! An account at Interactive Brokers, read through its gateway: its money, its holdings and their last prices.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use ibapi::{
    Error,
    accounts::{AccountSummary, AccountSummaryResult, AccountSummaryTags, Position, PositionUpdate},
    client::blocking::Client,
    contracts::{Contract, SecurityType},
    market_data::{MarketDataType, realtime::Quote},
    notices::TwsLink,
};

use super::Account;
use crate::{
    Fault,
    orders::{ByName, is_price},
};

/// For one answer. The gateway needs up to 12 seconds for a price that nobody trades.
const PATIENCE: Duration = Duration::from_secs(15);
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Holding {
    pub shares: u64,
    /// The gateway's own for the stock.
    number: i32,
}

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

    /// An answer counts only if this holds after it. While the gateway has lost the broker it gives empty lists and
    /// knows no stock. One such time ends the run, like a lost connection.
    fn linked(&self) -> Result<(), Fault> {
        let lost = matches!(self.client.link_state().tws, TwsLink::Lost { .. });
        if lost || self.client.restored_outages().count > 0 {
            return Err(Fault::Input("the gateway lost its connection to the broker".into()));
        }
        Ok(())
    }

    pub fn account(&self) -> Result<Account, Fault> {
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

    pub fn held(&self) -> Result<ByName<Holding>, Fault> {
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
        held(&self.account, &rows.collect::<Vec<_>>())
    }

    /// The last prices. A stock that never traded is missing; anything else that isn't a price is a fault.
    pub fn prices(&self, held: &ByName<Holding>) -> Result<ByName<f64>, Fault> {
        let what = "the prices";
        let mut asked = Vec::new();
        for (name, holding) in held {
            let mut stock = Contract::stock(name.replace('-', " ")).build();
            // The name alone may fit several stocks.
            stock.contract_id = holding.number;
            let answer = self.client.market_data(&stock).snapshot().subscribe();
            asked.push((name, answer.map_err(|e| fault(what, &e))?));
        }
        // All are on their way at once, so they share one end.
        let end = Instant::now() + PATIENCE;
        let mut prices = ByName::new();
        for (name, answer) in asked {
            let left = end.saturating_duration_since(Instant::now());
            let ticks = answer.collect_to_end_within(left).map_err(|e| fault(what, &e))?;
            if let Some(last) = price(Quote::from_ticks(&ticks).last)? {
                prices.insert(name.clone(), last);
            }
        }
        self.linked()?;
        Ok(prices)
    }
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

fn price(last: Option<f64>) -> Result<Option<f64>, Fault> {
    match last {
        // So the gateway says that there was no trade.
        Some(0.0 | -1.0) => Ok(None),
        Some(last) if is_price(last) => Ok(Some(last)),
        _ => Err(Fault::Input("a price has no usable value".into())),
    }
}

fn whole(shares: f64) -> Result<u64, Fault> {
    if !(shares >= 0.0 && shares.fract() == 0.0 && shares < 1e15) {
        return Err(Fault::Input("a holding isn't a number of whole shares".into()));
    }
    Ok(shares as u64)
}

fn account(id: &str, rows: &[AccountSummary]) -> Result<Account, Fault> {
    let money = |tag: &str| {
        let mut rows = rows.iter().filter(|row| row.account == id && row.currency == "USD");
        let row = rows.rfind(|row| row.tag == tag);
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

/// A share of a class is `BRK B` at the gateway and `BRK-B` everywhere else. No fault repeats what the gateway holds.
fn held(id: &str, rows: &[Position]) -> Result<ByName<Holding>, Fault> {
    if rows.iter().any(|row| row.account != id) {
        return Err(Fault::Input("a holding is in another account".into()));
    }
    // A change that comes while the list is sent makes a second row. The later one is right.
    let last: BTreeMap<i32, &Position> = rows.iter().map(|row| (row.contract.contract_id, row)).collect();
    let mut held = ByName::new();
    for (number, row) in last
        .into_iter()
        .filter(|(number, row)| row.position != 0.0 || *number == 0)
    {
        let (stock, name) = (&row.contract, row.contract.symbol.to_string().replace(' ', "-"));
        if stock.security_type != Some(SecurityType::Stock) || stock.currency != "USD" || name.is_empty() || number == 0
        {
            return Err(Fault::Input("a holding isn't a stock in USD".into()));
        }
        let shares = whole(row.position)?;
        if held.insert(name, Holding { shares, number }).is_some() {
            return Err(Fault::Input("two holdings have the same name".into()));
        }
    }
    Ok(held)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn a_short_or_a_part_of_a_share_or_a_foreign_account_is_a_holding() -> Result<(), Fault> {
        let rows = [position("BRK B", 10.0), position("AAA", 0.0)];
        assert_eq!(
            held(ID, &rows)?,
            [("BRK-B".to_owned(), Holding { shares: 10, number: 5 })].into()
        );
        assert!(held(ID, &[position("AAA", -1.0)]).is_err());
        assert!(held(ID, &[position("AAA", 1.5)]).is_err());
        assert!(held("OTHER", &rows).is_err());
        assert!(held(ID, &[position("BRK B", 10.0), position("BRK B", 0.0)])?.is_empty());
        let mut foreign = position("BRK B", 0.0);
        foreign.account = "OTHER".into();
        assert!(held(ID, &[position("BRK B", 10.0), foreign]).is_err());
        let mut abroad = position("AAA", 1.0);
        abroad.contract.currency = "CAD".into();
        assert!(held(ID, &[abroad]).is_err());
        // Two stocks with one name.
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

    #[test]
    fn a_price_that_is_no_number_or_never_came_counts_as_never_traded() -> Result<(), Fault> {
        assert_eq!((price(Some(9.5))?, price(Some(-1.0))?), (Some(9.5), None));
        for last in [None, Some(f64::NAN), Some(-2.0)] {
            assert!(price(last).is_err());
        }
        Ok(())
    }

    #[test]
    fn a_fault_repeats_what_the_gateway_said() {
        let error = Error::InvalidArgument("account 1234".into());
        assert!(!fault("the account", &error).to_string().contains("1234"));
    }
}
