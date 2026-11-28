//! A book's resting orders by id, with the ids of each owner's orders beside them.
//!
//! The index answers "which orders does this user hold here" without probing the 256 slots an id has per
//! user. It is derived, so it is not encoded: the orders encode and decode as the plain map they always were,
//! and decoding builds the index.

use super::Order;
use crate::{HashMap, ids::RestingOrderId, wire::ordered_map};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::ops::Deref;

/// The orders of one book by raw [`RestingOrderId`], and the raw ids of each owner's orders.
#[derive(Clone, Debug, Default)]
pub(crate) struct Orders {
    map: HashMap<u64, Order>,
    /// Never holds an empty list.
    by_owner: HashMap<u32, Vec<u64>>,
}

impl Orders {
    fn from_map(map: HashMap<u64, Order>) -> Self {
        let mut orders = Self {
            map: HashMap::default(),
            by_owner: HashMap::default(),
        };
        orders.extend(map);
        orders
    }

    /// The orders without the index: for a copy the settlement walk runs on, which never asks who holds what.
    /// `ids_of` on it finds nothing.
    pub(crate) fn without_index(map: HashMap<u64, Order>) -> Self {
        Self {
            map,
            by_owner: HashMap::default(),
        }
    }

    pub(crate) fn insert(&mut self, id: u64, order: Order) {
        if self.map.insert(id, order).is_none() {
            self.by_owner
                .entry(RestingOrderId(id).owner())
                .or_default()
                .push(id);
        }
    }

    pub(crate) fn extend(&mut self, orders: impl IntoIterator<Item = (u64, Order)>) {
        for (id, order) in orders {
            self.insert(id, order);
        }
    }

    pub(crate) fn remove(&mut self, id: &u64) {
        if self.map.remove(id).is_none() {
            return;
        }
        let owner = RestingOrderId(*id).owner();
        if let Some(ids) = self.by_owner.get_mut(&owner) {
            ids.retain(|held| held != id);
            if ids.is_empty() {
                self.by_owner.remove(&owner);
            }
        }
    }

    /// The order to change in place. Its id cannot change, so the index stays right.
    pub(crate) fn get_mut(&mut self, id: &u64) -> Option<&mut Order> {
        self.map.get_mut(id)
    }

    /// The raw ids of the owner's orders, in no particular order.
    pub(crate) fn ids_of(&self, owner: u32) -> &[u64] {
        self.by_owner.get(&owner).map_or(&[], Vec::as_slice)
    }
}

impl Deref for Orders {
    type Target = HashMap<u64, Order>;

    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

/// Equal when the orders are: the index is a function of them.
impl PartialEq for Orders {
    fn eq(&self, other: &Self) -> bool {
        self.map == other.map
    }
}

impl Eq for Orders {}

impl Serialize for Orders {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ordered_map(&self.map, serializer)
    }
}

impl<'de> Deserialize<'de> for Orders {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        HashMap::deserialize(deserializer).map(Self::from_map)
    }
}
