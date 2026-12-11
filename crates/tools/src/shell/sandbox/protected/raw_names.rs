//! How the baseline writes names that are not text. A name, path or symlink
//! target that is valid UTF-8 is a JSON string; any other is a JSON array of
//! its bytes, the form a file's contents already use. The two never collide,
//! so a name round-trips exactly and a restore compares and removes the
//! entry the directory really lists (`docs/sandbox.md`, "Protected paths").
//!
//! The readers accept both forms. A directory's children are an array of
//! `[name, kind]` pairs, because a JSON object key must be a string; the
//! reader also accepts the object a version 1 baseline wrote.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::baseline::EntryKind;

/// Writes one name as a string when it is text, else as its bytes.
fn serialize_name<S: Serializer>(name: &OsStr, serializer: S) -> Result<S::Ok, S::Error> {
    match name.to_str() {
        Some(text) => serializer.serialize_str(text),
        None => serializer.collect_seq(name.as_bytes()),
    }
}

/// One name on its way to JSON.
struct NameRef<'a>(&'a OsStr);

impl Serialize for NameRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_name(self.0, serializer)
    }
}

/// One name read back from either form.
struct Name(OsString);

impl<'de> Deserialize<'de> for Name {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NameVisitor;

        impl<'de> Visitor<'de> for NameVisitor {
            type Value = Name;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string or an array of bytes")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Name, E> {
                Ok(Name(OsString::from(text)))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Name, A::Error> {
                // `u8` rejects a value outside `0..=255` rather than wrapping it.
                let mut bytes = Vec::new();
                while let Some(byte) = seq.next_element::<u8>()? {
                    bytes.push(byte);
                }
                Ok(Name(OsString::from_vec(bytes)))
            }
        }

        deserializer.deserialize_any(NameVisitor)
    }
}

/// A path or symlink target, as `#[serde(with = ...)]`.
pub(super) mod path {
    use std::path::{Path, PathBuf};

    use serde::{Deserialize, Deserializer, Serializer};

    use super::{Name, serialize_name};

    pub(in super::super) fn serialize<S: Serializer>(
        value: &Path,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serialize_name(value.as_os_str(), serializer)
    }

    pub(in super::super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PathBuf, D::Error> {
        Name::deserialize(deserializer).map(|name| PathBuf::from(name.0))
    }
}

/// A directory's children by name, as `#[serde(with = ...)]`.
pub(super) mod children {
    use std::collections::BTreeMap;
    use std::ffi::OsString;

    use serde::{Deserializer, Serializer};

    use super::{EntryKind, NameRef, children_from};

    pub(in super::super) fn serialize<S: Serializer>(
        value: &BTreeMap<OsString, EntryKind>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(value.iter().map(|(name, kind)| (NameRef(name), kind)))
    }

    pub(in super::super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<OsString, EntryKind>, D::Error> {
        children_from(deserializer)
    }
}

/// Reads children from a pair array (version 2) or an object (version 1).
fn children_from<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<OsString, EntryKind>, D::Error> {
    struct ChildrenVisitor;

    /// Inserts one child, refusing a name the baseline names twice: keeping
    /// either copy would restore a state nobody recorded.
    fn insert<E: de::Error>(
        children: &mut BTreeMap<OsString, EntryKind>,
        name: OsString,
        kind: EntryKind,
    ) -> Result<(), E> {
        match children.insert(name, kind) {
            None => Ok(()),
            Some(_) => Err(E::custom("a directory names one child twice")),
        }
    }

    impl<'de> Visitor<'de> for ChildrenVisitor {
        type Value = BTreeMap<OsString, EntryKind>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an array of [name, kind] pairs or an object of names")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut children = BTreeMap::new();
            while let Some((Name(name), kind)) = seq.next_element::<(Name, EntryKind)>()? {
                insert(&mut children, name, kind)?;
            }
            Ok(children)
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut children = BTreeMap::new();
            while let Some((name, kind)) = map.next_entry::<String, EntryKind>()? {
                insert(&mut children, OsString::from(name), kind)?;
            }
            Ok(children)
        }
    }

    deserializer.deserialize_any(ChildrenVisitor)
}
