//! Forge's storage layout of the namespace harness: what the forward walk of [`crate::locate`] reads, and, public for
//! the audit's backward naming of a slot, the records ([`RawType`], [`RawMember`]) and the lookups it reads too.
//!
//! `scripts/sync-layout.sh` compiles a contract with one state variable per ERC-7201 namespace struct and
//! saves forge's `storageLayout` for it. That JSON describes every struct, mapping and array reachable from a
//! namespace, with each member's slot and byte offset.

use std::{collections::HashMap, path::Path as FsPath};

use eyre::WrapErr;
use serde::Deserialize;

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
    /// A `SOURCE` that is not found is a layout of no known release; one that cannot be read is the disk's error.
    pub fn load(path: &FsPath) -> eyre::Result<Self> {
        let json = std::fs::read_to_string(path)
            .wrap_err_with(|| format!("reading {}", path.display()))?;
        let mut layout =
            Self::parse(&json).wrap_err_with(|| format!("parsing {}", path.display()))?;
        let source = path.with_file_name("SOURCE");
        layout.source = match std::fs::read_to_string(&source) {
            Ok(text) => text.split_whitespace().next().map(str::to_owned),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).wrap_err_with(|| format!("reading {}", source.display()));
            }
        };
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

/// Whether `key` fits a mapping key of type `key_ty`. Keys are hashed left-padded to 32 bytes, so a value wider
/// than the key type cannot have been a lookup in that mapping.
pub fn key_fits(layout: &Layout, key_ty: Option<&str>, key: &alloy::primitives::B256) -> bool {
    match key_ty.and_then(|id| layout.bytes(id)) {
        Some(bytes) if bytes < 32 => key.0[..32 - bytes as usize].iter().all(|b| *b == 0),
        _ => true,
    }
}
