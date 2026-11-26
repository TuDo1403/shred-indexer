//! Shred wire format: only the fields the indexer reads (camelCase JSON as the
//! shred stream delivers it). Quantities arrive as JSON
//! numbers or `0x` hex strings.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
};

use alloy::primitives::{Address, B256, Bytes, U256};
use serde::{
    Deserialize, Deserializer,
    de::{
        MapAccess, SeqAccess, Visitor,
        value::{MapAccessDeserializer, SeqAccessDeserializer},
    },
};
use serde_json::Value;

/// A quantity read straight from the JSON, without building a `Value` (which copies a string to hold it):
/// a non-negative integer or a `0x` hex string is `Ok`; anything else is `Err` with the value as JSON, for the
/// error message.
struct Quantity;

impl<'de> Visitor<'de> for Quantity {
    type Value = Result<u64, String>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a number or a 0x quantity")
    }

    fn visit_u64<E>(self, n: u64) -> Result<Self::Value, E> {
        Ok(Ok(n))
    }

    fn visit_i64<E>(self, n: i64) -> Result<Self::Value, E> {
        Ok(Err(n.to_string()))
    }

    fn visit_f64<E>(self, n: f64) -> Result<Self::Value, E> {
        Ok(Err(n.to_string()))
    }

    fn visit_bool<E>(self, b: bool) -> Result<Self::Value, E> {
        Ok(Err(b.to_string()))
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Err("null".to_owned()))
    }

    fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
        // `from_str_radix` takes a leading `+`, which is not a quantity.
        Ok(s.strip_prefix("0x")
            .filter(|hex| !hex.starts_with('+'))
            .and_then(|hex| u64::from_str_radix(hex, 16).ok())
            .ok_or_else(|| Value::from(s).to_string()))
    }

    // An array or an object is not a quantity, but it is still read to its end.
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        Ok(Err(
            Value::deserialize(SeqAccessDeserializer::new(seq))?.to_string()
        ))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        Ok(Err(
            Value::deserialize(MapAccessDeserializer::new(map))?.to_string()
        ))
    }
}

fn quantity<'de, D: Deserializer<'de>, T: TryFrom<u64>>(d: D) -> Result<T, D::Error> {
    let bad = |shown: &dyn fmt::Display| {
        serde::de::Error::custom(format!("not a number or 0x quantity: {shown}"))
    };
    match d.deserialize_any(Quantity)? {
        Ok(n) => T::try_from(n).map_err(|_| bad(&n)),
        Err(shown) => Err(bad(&shown)),
    }
}

/// A quantity that may be absent: `None` then. Present, it must be a quantity.
fn quantity_present<'de, D: Deserializer<'de>, T: TryFrom<u64>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    quantity(d).map(Some)
}

/// A receipt status that is not a quantity reads as "not successful".
fn quantity_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(d.deserialize_any(Quantity)?.ok())
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Shred {
    #[serde(deserialize_with = "quantity")]
    pub block_number: u64,
    #[serde(deserialize_with = "quantity")]
    pub block_timestamp: u64,
    #[serde(deserialize_with = "quantity")]
    pub shred_idx: u32,
    /// The block-wide position of this shred's first transaction (`startingTransactionIndex`), `None` when the
    /// frame does not carry it.
    #[serde(
        default,
        rename = "startingTransactionIndex",
        deserialize_with = "quantity_present"
    )]
    pub starting_tx_index: Option<u32>,
    /// The chain's `logIndex` of the first log this shred holds (`startingLogIndex`), `None` when the frame
    /// does not carry it.
    #[serde(default, deserialize_with = "quantity_present")]
    pub starting_log_index: Option<u32>,
    #[serde(default)]
    pub transactions: Vec<ShredTx>,
    #[serde(default)]
    pub state_changes: BTreeMap<Address, AccountChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ShredTx {
    pub transaction: Tx,
    pub receipt: Receipt,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Tx {
    /// The sender, when the stream carries it.
    #[serde(default)]
    pub from: Option<Address>,
    pub hash: B256,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Receipt {
    #[serde(deserialize_with = "quantity_opt")]
    pub status: Option<u64>,
    #[serde(default)]
    pub logs: Vec<Log>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Log {
    pub address: Address,
    pub topics: Vec<B256>,
    pub data: Bytes,
}

/// Post-shred storage words of one account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct AccountChange {
    #[serde(default)]
    pub storage: HashMap<U256, U256>,
}

impl ShredTx {
    pub fn ok(&self) -> bool {
        self.receipt.status == Some(1)
    }
}

use std::sync::Arc;

use serde::de::IgnoredAny;

/// The text of a shred's `stateChanges`, kept as it came and decoded only for one contract and only when asked.
/// Cloning shares the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawStorage(Arc<str>);

impl RawStorage {
    pub fn new(text: &str) -> Self {
        Self(text.into())
    }

    /// The text, for a holder that keeps it without knowing what it is.
    pub fn into_text(self) -> Arc<str> {
        self.0
    }

    /// The words one contract's account lists, empty when the shred lists none for it. The other contracts'
    /// words are passed over, not built.
    pub fn words(&self, contract: Address) -> Result<HashMap<U256, U256>, serde_json::Error> {
        struct Pick(Address);
        impl<'de> Visitor<'de> for Pick {
            type Value = HashMap<U256, U256>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map of account changes")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut words = HashMap::new();
                while let Some(account) = map.next_key::<Address>()? {
                    if account == self.0 {
                        words = map.next_value::<AccountChange>()?.storage;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(words)
            }
        }
        serde_json::Deserializer::from_str(&self.0).deserialize_map(Pick(contract))
    }
}

// The frame types the stream reads, here so that the speed gate and the parse bench use these and not copies;
// they are not part of the crate's interface.

/// A frame that holds a shred (read as `S`), in one pass. Any other frame fails to parse as this or has
/// `error` set, and `two_pass` classifies it. One shape is taken here that the two passes ignored:
/// `params` as a one-element array holding the shred (serde reads a struct from a sequence too). The
/// node does not send it, and it is a shred.
#[derive(Debug, Deserialize)]
pub struct Frame<S> {
    #[serde(default, deserialize_with = "present")]
    pub error: bool,
    pub params: Params<S>,
}

#[derive(Debug, Deserialize)]
pub struct Params<S> {
    pub result: S,
}

/// A [`Shred`] whose `state_changes` are passed over, not built.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShredNoState {
    #[serde(deserialize_with = "quantity")]
    pub block_number: u64,
    #[serde(deserialize_with = "quantity")]
    pub block_timestamp: u64,
    #[serde(deserialize_with = "quantity")]
    pub shred_idx: u32,
    /// The block-wide position of this shred's first transaction (`startingTransactionIndex`), `None` when the
    /// frame does not carry it.
    #[serde(
        default,
        rename = "startingTransactionIndex",
        deserialize_with = "quantity_present"
    )]
    pub starting_tx_index: Option<u32>,
    /// The chain's `logIndex` of the first log this shred holds (`startingLogIndex`), `None` when the frame
    /// does not carry it.
    #[serde(default, deserialize_with = "quantity_present")]
    pub starting_log_index: Option<u32>,
    #[serde(default)]
    pub transactions: Vec<ShredTx>,
}

impl From<ShredNoState> for Shred {
    fn from(s: ShredNoState) -> Self {
        Self {
            block_number: s.block_number,
            block_timestamp: s.block_timestamp,
            shred_idx: s.shred_idx,
            starting_tx_index: s.starting_tx_index,
            starting_log_index: s.starting_log_index,
            transactions: s.transactions,
            state_changes: BTreeMap::new(),
        }
    }
}

/// A [`Shred`] whose `state_changes` are kept as the text they came in.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShredRaw<'a> {
    #[serde(deserialize_with = "quantity")]
    pub block_number: u64,
    #[serde(deserialize_with = "quantity")]
    pub block_timestamp: u64,
    #[serde(deserialize_with = "quantity")]
    pub shred_idx: u32,
    /// The block-wide position of this shred's first transaction (`startingTransactionIndex`), `None` when the
    /// frame does not carry it.
    #[serde(
        default,
        rename = "startingTransactionIndex",
        deserialize_with = "quantity_present"
    )]
    pub starting_tx_index: Option<u32>,
    /// The chain's `logIndex` of the first log this shred holds (`startingLogIndex`), `None` when the frame
    /// does not carry it.
    #[serde(default, deserialize_with = "quantity_present")]
    pub starting_log_index: Option<u32>,
    #[serde(default)]
    pub transactions: Vec<ShredTx>,
    #[serde(default, borrow)]
    pub state_changes: Option<&'a serde_json::value::RawValue>,
}

/// `true` for a member that is there, whatever its value (`null` included).
fn present<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    IgnoredAny::deserialize(d).map(|_| true)
}
