//! What the service answers with: a transaction and its logs, an account's state, as JSON.
//!
//! Every integer that can pass 2^53 (amounts, prices, sizes, signed or not) is a decimal string; block
//! numbers, indexes, user ids and integers of at most 32 bits are JSON numbers. Addresses and hashes are
//! `0x` lower-case hex. A log's fields are named by the ABI the log decodes under today; a log that does not
//! decode keeps its raw topics and data, and has no name.

use std::collections::BTreeMap;

use alloy::{
    dyn_abi::{DynSolValue, EventExt},
    json_abi::Param,
    primitives::{Address, B256},
};
use rise_log::{LoggedLog, LoggedTx};
use risex_abi::{abi_event, decode_raw};
use risex_state::{
    margin::Health,
    position::{MarginMode, Position},
    spot::SpotAmounts,
};
use risex_views::{AccountView, MarketLeg, Unknown};
use serde::Serialize;
use serde_json::{Map, Value, json};

/// One log of a transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LogOut {
    /// The chain's index of the log in its block.
    pub log_index: u32,
    /// The contract that emitted it.
    pub address: String,
    /// The event's name; `None` when today's ABI does not decode the log.
    pub name: Option<&'static str>,
    /// The decoded fields, by name; `None` with the name.
    pub fields: Option<Value>,
    /// The raw topics.
    pub topics: Vec<String>,
    /// The raw data, `0x` hex.
    pub data: String,
}

/// One transaction with its logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TxOut {
    /// The block.
    pub block: u64,
    /// The transaction's index in the block.
    pub tx_index: u32,
    /// The block's timestamp, seconds.
    pub timestamp: u64,
    /// The transaction hash.
    pub hash: String,
    /// The sender.
    pub from: String,
    /// How many of its logs name the account the page is for; only on an account's page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_logs: Option<u8>,
    /// The logs the log keeps of it: those of the tracked contracts.
    pub logs: Vec<LogOut>,
}

impl TxOut {
    /// The transaction `tx` of the block of `timestamp`.
    pub(crate) fn of(block: u64, timestamp: u64, tx: &LoggedTx) -> Self {
        Self {
            block,
            tx_index: tx.tx_index,
            timestamp,
            hash: format!("{:#x}", tx.tx_hash),
            from: format!("{:#x}", tx.from),
            account_logs: None,
            logs: tx.logs.iter().map(log_out).collect(),
        }
    }
}

fn log_out(log: &LoggedLog) -> LogOut {
    // A log is named only if the typed decoder, the one the index names accounts with, takes it too: the name and
    // the accounts listed under it then come from one reading of the log.
    let decoded = decode_raw(&log.topics, &log.data).ok().and_then(|_| {
        let event = abi_event(log.topics.first()?)?;
        Some((event.name.as_str(), fields(event, &log.topics, &log.data)?))
    });
    LogOut {
        log_index: log.log_index,
        address: format!("{:#x}", log.address),
        name: decoded.as_ref().map(|d| d.0),
        fields: decoded.map(|d| d.1),
        topics: log.topics.iter().map(|t| format!("{t:#x}")).collect(),
        data: format!("{:#x}", log.data),
    }
}

/// The fields of an event, in the order its ABI declares them.
fn fields(event: &alloy::json_abi::Event, topics: &[B256], data: &[u8]) -> Option<Value> {
    let decoded = event.decode_log_parts(topics.iter().copied(), data).ok()?;
    let (mut indexed, mut body) = (decoded.indexed.into_iter(), decoded.body.into_iter());
    let mut out = Map::new();
    for (i, input) in event.inputs.iter().enumerate() {
        let value = if input.indexed {
            indexed.next()?
        } else {
            body.next()?
        };
        let name = if input.name.is_empty() {
            format!("arg{i}")
        } else {
            input.name.clone()
        };
        let param = Param {
            ty: input.ty.clone(),
            name: input.name.clone(),
            components: input.components.clone(),
            internal_type: input.internal_type.clone(),
        };
        out.insert(name, value_json(&value, &param));
    }
    Some(Value::Object(out))
}

fn value_json(value: &DynSolValue, param: &Param) -> Value {
    match value {
        DynSolValue::Bool(b) => Value::Bool(*b),
        // A small unsigned integer is a number; anything that can pass 2^53, and every signed one, is text.
        DynSolValue::Uint(n, bits) if *bits <= 32 => json!(n.to::<u64>()),
        DynSolValue::Uint(n, _) => Value::String(n.to_string()),
        DynSolValue::Int(n, _) => Value::String(n.to_string()),
        DynSolValue::Address(a) => Value::String(format!("{a:#x}")),
        DynSolValue::FixedBytes(word, size) => {
            Value::String(alloy::hex::encode_prefixed(&word[..(*size).min(32)]))
        }
        DynSolValue::Bytes(b) => Value::String(alloy::hex::encode_prefixed(b)),
        DynSolValue::String(s) => Value::String(s.clone()),
        DynSolValue::Function(f) => Value::String(format!("{f:#x}")),
        DynSolValue::Array(items) | DynSolValue::FixedArray(items) => {
            // An array's elements have the array's type without its last dimension; their components are the
            // array's.
            let element = Param {
                ty: param
                    .ty
                    .rsplit_once('[')
                    .map_or_else(|| param.ty.clone(), |(t, _)| t.to_owned()),
                ..param.clone()
            };
            Value::Array(items.iter().map(|v| value_json(v, &element)).collect())
        }
        DynSolValue::Tuple(items) => {
            let mut out = Map::new();
            for (i, item) in items.iter().enumerate() {
                let component = param.components.get(i);
                let name = component
                    .filter(|c| !c.name.is_empty())
                    .map_or_else(|| format!("arg{i}"), |c| c.name.clone());
                let inner = component.cloned().unwrap_or_else(|| param.clone());
                out.insert(name, value_json(item, &inner));
            }
            Value::Object(out)
        }
    }
}

/// An account's view as JSON: every amount a decimal string. `spot` is `null` when the state does not follow spot,
/// and `[]` for an account that holds nothing there.
pub(crate) fn account_view_json(
    view: &AccountView,
    spot: Option<&BTreeMap<Address, SpotAmounts>>,
) -> Value {
    let token = |(token, of): (&Address, &SpotAmounts)| {
        json!({
            "token": address_text(token), "stored": of.stored.to_string(), "balance": of.balance.to_string(),
            "locked": of.locked.to_string(), "available": of.available.to_string(),
        })
    };
    let facts = |f: &risex_state::margin::Facts| {
        json!({
            "pnl": f.pnl.to_string(), "funding": f.funding.to_string(), "unsettled": f.unsettled.to_string(),
            "usage": f.usage.to_string(), "im": f.im.to_string(), "mm": f.mm.to_string(),
            "position_mm": f.position_mm.to_string(), "halted_profit": f.halted_profit.to_string(),
        })
    };
    json!({
        "user": view.user,
        "stored": view.stored.map(|v| v.to_string()),
        "total": view.total.as_ref().map(facts),
        "balances": view.balances.map(|b| json!({
            "collateral": b.collateral.to_string(), "cross_balance": b.cross_balance.to_string(),
            "free_cross": b.free_cross.to_string(),
        })),
        "cross_health": view.cross_health.map(health_name),
        "markets": view.markets.iter().map(|m| leg_json(m, &facts)).collect::<Vec<_>>(),
        "spot": spot.map(|tokens| tokens.iter().map(token).collect::<Vec<_>>()),
    })
}

fn leg_json(m: &MarketLeg, facts: &dyn Fn(&risex_state::margin::Facts) -> Value) -> Value {
    json!({
        "market": m.market,
        "position": position_json(&m.position),
        "buy": m.buy.to_string(), "sell": m.sell.to_string(), "order_notional": m.order_notional.to_string(),
        "facts": m.facts.as_ref().map(facts),
        "isolated": m.isolated.map(|i| json!({
            "balance": i.balance.to_string(), "mm": i.mm.to_string(), "im": i.im.to_string(),
        })),
        "isolated_health": m.isolated_health.map(health_name),
        "unknown": m.unknown.map(unknown_name),
    })
}

fn position_json(p: &Position) -> Value {
    json!({
        "size": p.size.to_string(), "quote": p.quote.to_string(), "last_funding": p.last_funding.to_string(),
        "leverage": p.leverage,
        "margin_mode": match p.margin_mode { MarginMode::Cross => "cross", MarginMode::Isolated => "isolated" },
        "isolated_balance": p.isolated_balance.to_string(),
    })
}

/// The name the API gives a health: its own, so that renaming the variant does not rename it.
const fn health_name(h: Health) -> &'static str {
    match h {
        Health::Healthy => "healthy",
        Health::Liquidatable => "liquidatable",
        Health::Closeout => "closeout",
    }
}

const fn unknown_name(u: Unknown) -> &'static str {
    match u {
        Unknown::NoMark => "no_mark",
        Unknown::NoBook => "no_book",
        Unknown::NoGaps => "no_gaps",
        Unknown::Projection => "projection",
        Unknown::Credit => "credit",
    }
}

/// An address as the service writes it.
pub(crate) fn address_text(a: &Address) -> String {
    format!("{a:#x}")
}
