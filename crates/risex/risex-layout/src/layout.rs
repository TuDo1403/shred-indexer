//! Forge's storage layout of the namespace harness, read for the forward walk of [`crate::locate`].
//!
//! `scripts/sync-layout.sh` compiles a contract with one state variable per ERC-7201 namespace struct and
//! saves forge's `storageLayout` for it. That JSON describes every struct, mapping and array reachable from a
//! namespace, with each member's slot and byte offset.

use std::{collections::HashMap, path::Path as FsPath};

use alloy::primitives::U256;
use eyre::WrapErr;
use serde::Deserialize;

use crate::roots::{Hop, HopKind, Path};

/// Fixed arrays up to this length keep their element index in the label; longer ones (per-feed or per-tick
/// tables) print `[·]` so that one table is one field, not thousands.
const MAX_INDEXED_ARRAY: u64 = 8;

#[derive(Debug, Deserialize)]
struct RawLayout {
    storage: Vec<RawMember>,
    types: HashMap<String, RawType>,
}

/// A member of a struct as forge lists it.
#[derive(Debug, Clone, Deserialize)]
pub struct RawMember {
    /// The member's name.
    pub label: String,
    /// Byte offset inside the slot, counted from the low-order end.
    pub offset: u8,
    /// Slot relative to the enclosing struct, as a decimal string.
    pub slot: String,
    /// The type id of the member.
    #[serde(rename = "type")]
    pub ty: String,
}

/// A type as forge lists it.
#[derive(Debug, Deserialize)]
pub struct RawType {
    /// `inplace`, `mapping`, `dynamic_array` or `bytes`.
    pub encoding: String,
    #[serde(rename = "numberOfBytes")]
    bytes: String,
    /// The members of a struct.
    pub members: Option<Vec<RawMember>>,
    /// Element type of an array.
    pub base: Option<String>,
    /// Value type of a mapping.
    pub value: Option<String>,
    /// Key type of a mapping.
    pub key: Option<String>,
}

impl RawType {
    /// A mapping, dynamic array, `bytes` or `string`: its contents live at a hash of its slot.
    pub fn is_hashed(&self) -> bool {
        self.encoding != "inplace"
    }
}

/// forge's storage layout of the namespace harness.
#[derive(Debug)]
pub struct Layout {
    /// Namespace (dots restored) to the type id of its struct.
    namespaces: HashMap<String, String>,
    types: HashMap<String, RawType>,
    /// The contracts tag the layout was generated from: the first word of the `SOURCE` file beside the JSON, which
    /// `scripts/sync-layout.sh` writes. `None` for a layout parsed from text, or with no such file.
    source: Option<String>,
}

impl Layout {
    /// Reads a `forge inspect <contract> storageLayout --json` file, and the `SOURCE` file beside it if there is one.
    pub fn load(path: &FsPath) -> eyre::Result<Self> {
        let json = std::fs::read_to_string(path)
            .wrap_err_with(|| format!("reading {}", path.display()))?;
        let mut layout =
            Self::parse(&json).wrap_err_with(|| format!("parsing {}", path.display()))?;
        layout.source = std::fs::read_to_string(path.with_file_name("SOURCE"))
            .ok()
            .and_then(|text| text.split_whitespace().next().map(str::to_owned));
        Ok(layout)
    }

    /// The contracts tag the layout was generated from, if the `SOURCE` file beside it said.
    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    /// Parses the layout JSON. Each state variable is one namespace, named with underscores for dots.
    pub fn parse(json: &str) -> eyre::Result<Self> {
        let raw: RawLayout = serde_json::from_str(json)?;
        let namespaces = raw
            .storage
            .into_iter()
            .map(|var| (var.label.replace('_', "."), var.ty))
            .collect();
        Ok(Self {
            namespaces,
            types: raw.types,
            source: None,
        })
    }

    /// Type id of a namespace's struct.
    pub fn namespace(&self, namespace: &str) -> Option<&str> {
        self.namespaces.get(namespace).map(String::as_str)
    }

    /// A struct member by name: its slot relative to the struct, its byte offset in that slot, its type id.
    pub(crate) fn member(&self, struct_ty: &str, label: &str) -> Option<(u64, u8, &str)> {
        let member = self
            .ty(struct_ty)?
            .members
            .as_ref()?
            .iter()
            .find(|m| m.label == label)?;
        Some((member.slot.parse().ok()?, member.offset, &member.ty))
    }

    /// The value type of a mapping, when `ty` is one and `key` fits its key type.
    pub(crate) fn mapping_value(&self, ty: &str, key: &alloy::primitives::B256) -> Option<&str> {
        let raw = self.ty(ty)?;
        if raw.encoding != "mapping" || !key_fits(self, raw.key.as_deref(), key) {
            return None;
        }
        raw.value.as_deref()
    }

    /// Width in bytes of a plain value type (an integer, address, bool or enum). `None` for a struct, array,
    /// mapping, `bytes` or `string`.
    pub(crate) fn value_bytes(&self, ty: &str) -> Option<u8> {
        let raw = self.ty(ty)?;
        let plain = !raw.is_hashed() && raw.members.is_none() && raw.base.is_none();
        u8::try_from(self.bytes(ty)?)
            .ok()
            .filter(|bytes| plain && *bytes <= 32)
    }

    /// The element type of a dynamic array and that type's width in bytes. `None` when `ty` is not one.
    pub(crate) fn array_element(&self, ty: &str) -> Option<(&str, u64)> {
        let raw = self.ty(ty)?;
        let base = raw
            .base
            .as_deref()
            .filter(|_| raw.encoding == "dynamic_array")?;
        Some((base, self.bytes(base)?))
    }

    /// The element type of a fixed-size array, how many whole slots one element takes, and the array's
    /// length. `None` when `ty` is not one, or its elements are packed several to a slot.
    pub(crate) fn fixed_array(&self, ty: &str) -> Option<(&str, u64, u64)> {
        let raw = self.ty(ty)?;
        let base = raw.base.as_deref().filter(|_| raw.encoding == "inplace")?;
        let element = self.bytes(base).filter(|bytes| *bytes >= 32)?.div_ceil(32);
        Some((base, element, self.slots(ty)? / element))
    }

    /// The type with this id.
    pub fn ty(&self, id: &str) -> Option<&RawType> {
        self.types.get(id)
    }

    /// Width in bytes of the type with this id.
    pub fn bytes(&self, id: &str) -> Option<u64> {
        self.ty(id)?.bytes.parse().ok()
    }

    /// Whole slots a value of this type occupies.
    pub fn slots(&self, id: &str) -> Option<u64> {
        Some(self.bytes(id)?.div_ceil(32))
    }
}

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

/// Whether `key` fits a mapping key of type `key_ty`. Keys are hashed left-padded to 32 bytes, so a value wider
/// than the key type cannot have been a lookup in that mapping.
pub fn key_fits(layout: &Layout, key_ty: Option<&str>, key: &alloy::primitives::B256) -> bool {
    match key_ty.and_then(|id| layout.bytes(id)) {
        Some(bytes) if bytes < 32 => key.0[..32 - bytes as usize].iter().all(|b| *b == 0),
        _ => true,
    }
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
