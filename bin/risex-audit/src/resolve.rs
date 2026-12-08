//! Walks a written slot back to the storage root it hangs from.
//!
//! Given the hash preimages seen in a trace, a slot is unwound hop by hop until it lands on a root. The
//! [`Path`] that comes out is then named from forge's storage layout: "root + 0, key, key, + 2" becomes
//! "`tradingAccountByMarketId[·][·].orderRisk`, members `notional`, `buyOpenSteps`, …". The roots and the
//! layout are `risex-layout`'s; the forward walk from a field to its slot is there too.

use std::fmt;

use alloy::primitives::{B256, U256};
use risex_layout::{
    layout::{Layout, key_fits},
    roots::Roots,
};

use crate::trace::{Preimage, Preimages};

/// Hop limit when unwinding. Real paths are a handful of hops deep; the cap only bounds the walk.
const MAX_HOPS: usize = 16;

/// Unwinds `slot` to a root using the known preimages. `None` when the chain reaches a hash whose input was
/// never seen.
pub fn resolve(slot: U256, pre: &Preimages, roots: &Roots) -> Option<Path> {
    // Hops are collected innermost first while walking towards the root, then reversed.
    let mut hops = Vec::new();
    let mut position = slot;
    loop {
        if let Some((namespace, offset)) = containing(roots, position) {
            hops.reverse();
            return Some(Path {
                namespace: namespace.to_owned(),
                offset,
                hops,
            });
        }
        if position < U256::from(MAX_OFFSET) {
            hops.reverse();
            return Some(Path {
                namespace: PLAIN.to_owned(),
                offset: position.to::<u64>(),
                hops,
            });
        }
        if hops.len() == MAX_HOPS {
            return None;
        }
        let (hash, preimage) = pre.floor(position)?;
        let offset = (position - hash).to::<u64>();
        match preimage {
            Preimage::Mapping { key, base } => {
                hops.push(Hop {
                    kind: HopKind::Key(*key),
                    offset,
                });
                position = *base;
            }
            Preimage::Array { base } => {
                hops.push(Hop {
                    kind: HopKind::Index,
                    offset,
                });
                position = *base;
            }
        }
    }
}

/// The farthest a slot can lie past a root or a hash and still be taken as inside that struct or array.
pub const MAX_OFFSET: u64 = 1 << 32;

/// Namespace given to slots below [`MAX_OFFSET`]: ordinary, non-namespaced contract storage.
pub const PLAIN: &str = "plain";

/// How one hop was hashed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HopKind {
    /// A mapping lookup with this key.
    Key(B256),
    /// Into a dynamic array's data.
    Index,
}

/// One hash step away from the previous position, then `offset` slots further.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    /// Mapping key or array data.
    pub kind: HopKind,
    /// Slots past the hash: a field inside the mapping's value, or an element of the array.
    pub offset: u64,
}

/// Where a slot sits: a namespace root (or [`PLAIN`]), an offset from it, then hops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    /// The ERC-7201 namespace, or [`PLAIN`].
    pub namespace: String,
    /// Slots past the root at which the first hop (or the slot itself, with no hops) sits.
    pub offset: u64,
    /// Hash steps, outermost first.
    pub hops: Vec<Hop>,
}

impl fmt::Display for Path {
    /// `ns+0[0x2][0x883]+2`: `[key]` for a mapping, `[]` for array data, `+n` after a hop only when `n > 0`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}+{}", self.namespace, self.offset)?;
        for hop in &self.hops {
            match &hop.kind {
                HopKind::Key(key) => write!(f, "[{:#x}]", U256::from_be_bytes(key.0))?,
                HopKind::Index => write!(f, "[]")?,
            }
            if hop.offset > 0 {
                write!(f, "+{}", hop.offset)?;
            }
        }
        Ok(())
    }
}

/// The namespace whose struct contains `slot`, and the slot's offset from its root.
pub fn containing(roots: &Roots, slot: U256) -> Option<(&str, u64)> {
    let (root, namespace) = roots.root_at_or_below(slot)?;
    let offset = slot - root;
    (offset < U256::from(MAX_OFFSET)).then(|| (namespace, offset.to::<u64>()))
}

/// Fixed arrays up to this length keep their element index in the label; longer ones (per-feed or per-tick
/// tables) print `[·]` so that one table is one field, not thousands.
const MAX_INDEXED_ARRAY: u64 = 8;

/// A value member occupying part of one slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// Member name, `#n` for the n-th packed element of an array slot, or `value` for a bare mapping value.
    pub label: String,
    /// First byte of the member inside the slot, counted from the low-order end.
    pub byte_offset: u8,
    /// Width in bytes.
    pub bytes: u8,
}

/// The named position of a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// The struct holding the slot, with mapping keys and array indexes shown as `[·]`.
    pub label: String,
    /// The value members packed into the slot.
    pub members: Vec<Member>,
}

/// What a slot offset inside an in-place type lands on.
enum Landing {
    /// Value members sharing the slot.
    Values(Vec<Member>),
    /// The slot of a mapping or dynamic array member: its type id and member name.
    Hashed { ty: String, name: String },
}

/// `count` equal-width members packed into one slot from the low-order end.
fn packed(count: u64, bytes: u64, label: impl Fn(u64) -> String) -> Vec<Member> {
    (0..count)
        .map(|n| Member {
            label: label(n),
            byte_offset: (n * bytes) as u8,
            bytes: bytes as u8,
        })
        .collect()
}

/// Descends the in-place type `ty` (a struct, fixed array or plain value) to the slot `remaining` slots in.
///
/// `label` gains each nested struct passed on the way. `prefix` is the name accumulated for the member being
/// descended (`arr` while inside the fixed array `arr`), so a leaf is named `arr[1]`.
fn land(
    layout: &Layout,
    ty: &str,
    remaining: u64,
    label: &mut String,
    prefix: &str,
) -> Option<Landing> {
    let raw = layout.ty(ty)?;

    if let Some(members) = &raw.members {
        // A struct: every member whose slots cover `remaining`. More than one only when they are packed values.
        if !prefix.is_empty() {
            label.push('.');
            label.push_str(prefix);
        }
        let mut values = Vec::new();
        for member in members {
            let start: u64 = member.slot.parse().ok()?;
            if remaining < start || remaining >= start + layout.slots(&member.ty)? {
                continue;
            }
            let inner = layout.ty(&member.ty)?;
            if inner.is_hashed() {
                return Some(Landing::Hashed {
                    ty: member.ty.clone(),
                    name: member.label.clone(),
                });
            }
            if inner.members.is_some() || inner.base.is_some() {
                return land(layout, &member.ty, remaining - start, label, &member.label);
            }
            values.push(Member {
                label: member.label.clone(),
                byte_offset: member.offset,
                bytes: u8::try_from(layout.bytes(&member.ty)?).ok()?,
            });
        }
        return (!values.is_empty()).then_some(Landing::Values(values));
    }

    if let Some(base) = raw.base.as_deref() {
        // A fixed array. Elements of at most half a slot are packed several to a slot.
        let total_slots = layout.slots(ty)?;
        if remaining >= total_slots {
            return None;
        }
        let base_bytes = layout.bytes(base)?;
        let per_slot = if base_bytes <= 16 { 32 / base_bytes } else { 1 };
        let base_slots = layout.slots(base)?;
        let length = if per_slot > 1 {
            total_slots * per_slot
        } else {
            total_slots / base_slots
        };
        let position = |index: u64| {
            if length > MAX_INDEXED_ARRAY {
                format!("{prefix}[·]")
            } else {
                format!("{prefix}[{index}]")
            }
        };
        if per_slot > 1 {
            return Some(Landing::Values(packed(per_slot, base_bytes, |n| {
                position(remaining * per_slot + n)
            })));
        }
        return land(
            layout,
            base,
            remaining % base_slots,
            label,
            &position(remaining / base_slots),
        );
    }

    // A plain value filling its slot (a fixed array's whole-slot element arrives here with its name in `prefix`).
    (remaining == 0).then(|| {
        Landing::Values(vec![Member {
            label: if prefix.is_empty() {
                "value".to_owned()
            } else {
                prefix.to_owned()
            },
            byte_offset: 0,
            bytes: layout.bytes(ty).map_or(32, |b| b.min(32) as u8),
        }])
    })
}

/// Where the walk stands between hops.
enum Position {
    /// `remaining` slots into the in-place type `ty`.
    In { ty: String, remaining: u64 },
    /// Directly at a mapping or dynamic array that was itself a mapping's value: the next hop leaves from here.
    At { ty: String },
    /// Already at final value members (packed array elements); no further hop is possible.
    Done(Vec<Member>),
}

/// Names the slot at `path`. `None` when the namespace has no layout or the path does not fit its types.
pub fn name(path: &Path, layout: &Layout) -> Option<Named> {
    let ty = layout.namespace(&path.namespace)?;
    if let Some(named) = walk(layout, ty, path.namespace.clone(), path.offset, &path.hops) {
        return Some(named);
    }
    // Some namespaces (the order book, fees) are instantiated once per protocol: the library places the struct
    // at `keccak(protocol ‖ root)` instead of at the root. Their paths start with a key hop at the root that
    // the struct's own layout does not describe. The plain reading above fails for those, either because the
    // root slot holds no mapping or because an address does not fit that mapping's key type, so the leading
    // key is read as the instance selector and the walk restarts inside the struct.
    //
    // The selector is a contract address. Requiring a key wider than 8 bytes keeps a small integer key (a
    // market or user id on a path that simply does not fit) from being mistaken for one.
    let (first, rest) = path.hops.split_first()?;
    let is_selector =
        matches!(&first.kind, HopKind::Key(key) if key.0[..24].iter().any(|b| *b != 0));
    if path.offset != 0 || !is_selector {
        return None;
    }
    walk(
        layout,
        ty,
        format!("{}{{·}}", path.namespace),
        first.offset,
        rest,
    )
}

/// Walks `hops` from `remaining` slots into the struct `ty`, extending `label`.
fn walk(
    layout: &Layout,
    ty: &str,
    mut label: String,
    remaining: u64,
    hops: &[Hop],
) -> Option<Named> {
    let mut position = Position::In {
        ty: ty.to_owned(),
        remaining,
    };

    for hop in hops {
        // A hop leaves from a mapping or a dynamic array.
        let hashed = match position {
            Position::In { ty, remaining } => match land(layout, &ty, remaining, &mut label, "")? {
                Landing::Hashed { ty, name } => {
                    label.push('.');
                    label.push_str(&name);
                    ty
                }
                Landing::Values(_) => return None,
            },
            Position::At { ty } => ty,
            Position::Done(_) => return None,
        };
        let raw = layout.ty(&hashed)?;
        let inner = match (&hop.kind, raw.encoding.as_str()) {
            (HopKind::Key(key), "mapping") if key_fits(layout, raw.key.as_deref(), key) => {
                raw.value.clone()?
            }
            (HopKind::Index, "dynamic_array") => raw.base.clone()?,
            _ => return None,
        };
        label.push_str("[·]");

        let inner_raw = layout.ty(&inner)?;
        position = if inner_raw.is_hashed() {
            // A mapping of mappings: the inner mapping has no slots of its own to offset into.
            if hop.offset != 0 {
                return None;
            }
            Position::At { ty: inner }
        } else if matches!(hop.kind, HopKind::Index) {
            let bytes = layout.bytes(&inner)?;
            if bytes <= 16 {
                // Small elements are packed; which elements a slot holds does not matter for naming.
                Position::Done(packed(32 / bytes, bytes, |n| format!("#{n}")))
            } else {
                // Elements lie back to back, so the offset within one element is the offset modulo its size.
                let remaining = hop.offset % layout.slots(&inner)?;
                Position::In {
                    ty: inner,
                    remaining,
                }
            }
        } else {
            Position::In {
                ty: inner,
                remaining: hop.offset,
            }
        };
    }

    let members = match position {
        Position::In { ty, remaining } => match land(layout, &ty, remaining, &mut label, "")? {
            Landing::Values(members) => members,
            // The slot of the container itself: a dynamic array keeps its length there. A mapping's own slot
            // is never written, but it is named the same way instead of failing.
            Landing::Hashed { name, .. } => {
                vec![Member {
                    label: format!("{name}.length"),
                    byte_offset: 0,
                    bytes: 32,
                }]
            }
        },
        Position::At { .. } => vec![Member {
            label: "length".to_owned(),
            byte_offset: 0,
            bytes: 32,
        }],
        Position::Done(members) => members,
    };
    Some(Named { label, members })
}

/// Labels of the members whose bytes differ between the two words.
pub fn changed_members(named: &Named, pre: U256, post: U256) -> Vec<String> {
    let diff = pre ^ post;
    named
        .members
        .iter()
        .filter(|m| {
            // A full-slot member would shift the mask out of range, so it is compared whole.
            let mask = if m.bytes >= 32 {
                U256::MAX
            } else {
                (U256::from(1) << (8 * usize::from(m.bytes))) - U256::from(1)
            };
            (diff >> (8 * usize::from(m.byte_offset))) & mask != U256::ZERO
        })
        .map(|m| m.label.clone())
        .collect()
}
