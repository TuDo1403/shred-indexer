//! Shred wire format: only the fields the replica reads (camelCase JSON as the
//! shred stream and `probe record` deliver it). Quantities arrive as JSON
//! numbers or `0x` hex strings.

use std::collections::{BTreeMap, HashMap};

use alloy::primitives::{Address, B256, Bytes, U256};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// JSON numbers or `0x` hex strings.
fn as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => u64::from_str_radix(s.strip_prefix("0x")?, 16).ok(),
        _ => None,
    }
}

pub(super) fn quantity<'de, D: Deserializer<'de>, T: TryFrom<u64>>(d: D) -> Result<T, D::Error> {
    let v = Value::deserialize(d)?;
    as_u64(&v)
        .and_then(|n| T::try_from(n).ok())
        .ok_or_else(|| serde::de::Error::custom(format!("not a number or 0x quantity: {v}")))
}

/// A receipt status that is not a quantity reads as "not successful".
fn quantity_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(as_u64(&Value::deserialize(d)?))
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
    #[serde(default)]
    pub to: Option<Address>,
    #[serde(default)]
    pub input: Bytes,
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

    /// `target:selector`, for naming where a mismatch happened.
    pub fn tag(&self) -> String {
        let sel = self.transaction.input.get(..4).map(alloy::hex::encode);
        format!(
            "{}:0x{}",
            self.transaction
                .to
                .map(|a| format!("{a:#x}"))
                .unwrap_or_default(),
            sel.unwrap_or_default()
        )
    }
}

use std::sync::Arc;

use serde::de::{IgnoredAny, MapAccess, Visitor};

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

    /// The storage back from the text `into_text` gave.
    pub fn from_text(text: Arc<str>) -> Self {
        Self(text)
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
