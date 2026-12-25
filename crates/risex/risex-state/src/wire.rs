//! The snapshot encoding of the state's hash containers: in key order, so that the bytes are a function of the
//! state. The rest of the encoding is what serde derives for [`crate::state::State`] and the types it holds, each
//! struct as its fields in order. `tests/snapshot.rs` pins the bytes.

use crate::{HashMap, HashSet};
use serde::{Serialize, Serializer};

/// A map's entries in key order. bincode writes a map as its length and its pairs in the order they come, and a
/// `HashMap` yields them in the order its seed gives, which differs from one process to the next: two equal
/// states would encode to different bytes, and two imports of one block would be "different anchors"
/// (`rise_history::add_anchor` compares bytes). The format is the map's own. Costs a sort of the references per map.
pub(crate) fn ordered_map<K: Ord + Serialize, V: Serialize, S: Serializer>(
    map: &HashMap<K, V>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut pairs: Vec<_> = map.iter().collect();
    pairs.sort_unstable_by(|a, b| a.0.cmp(b.0));
    serializer.collect_map(pairs)
}

/// [`ordered_map`] for a set.
pub(crate) fn ordered_set<T: Ord + Serialize, S: Serializer>(
    set: &HashSet<T>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut items: Vec<_> = set.iter().collect();
    items.sort_unstable();
    serializer.collect_seq(items)
}
