//! The C# `System.Text.Json` shape of `workspace.json`: PascalCase names, enums as
//! numbers, a missing or `null` field keeping its default, a mistyped field rejecting
//! the whole file, and unknown fields carried through a round trip.

use indexmap::{IndexMap, IndexSet};
use serde::de::{DeserializeOwned, Deserializer, MapAccess};
use serde::ser::{Serialize, SerializeMap};
use std::hash::Hash;
use std::sync::Arc;

/// Unknown fields of one object, written back as they were read.
pub type Extra = serde_json::Map<String, serde_json::Value>;

/// One stored field: how it is read and written.
pub(crate) trait Wire: Sized {
    /// `None` means the file said `null`, so the default stays.
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error>;
    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error>;
}

/// A dictionary value, including what a `null` one turns into (`None` drops the entry).
pub(crate) trait MapValue: Sized {
    type Stored: DeserializeOwned;
    fn from_stored(stored: Option<Self::Stored>) -> Option<Self>;
}

/// Implements [`MapValue`] for a value stored as itself, where `null` drops the entry.
macro_rules! plain_value {
    ($($t:ty),*) => {$(
        impl $crate::settings::wire::MapValue for $t {
            type Stored = $t;
            fn from_stored(stored: Option<$t>) -> Option<$t> {
                stored
            }
        }
    )*};
}
pub(crate) use plain_value;

plain_value!(i32, Arc<str>);

/// Implements [`Wire`] for a type that serde already reads and writes in the stored shape.
macro_rules! plain_wire {
    ($($t:ty),*) => {$(
        impl $crate::settings::wire::Wire for $t {
            fn read<'de, A: serde::de::MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
                map.next_value::<Option<$t>>()
            }
            fn write<M: serde::ser::SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
                map.serialize_entry(key, self)
            }
        }
    )*};
}
pub(crate) use plain_wire;

plain_wire!(bool, i32, f64, String, Arc<str>, serde_json::Value);

impl<T: Wire + Serialize> Wire for Option<T> {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        Ok(T::read(map)?.map(Some))
    }
    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        map.serialize_entry(key, self)
    }
}

/// `null` entries in a list are skipped.
impl<T: Serialize + DeserializeOwned> Wire for Vec<T> {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        Ok(map
            .next_value::<Option<Vec<Option<T>>>>()?
            .map(|list| list.into_iter().flatten().collect()))
    }
    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        map.serialize_entry(key, self)
    }
}

impl<T: Hash + Eq + Serialize + DeserializeOwned> Wire for IndexSet<T> {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        Ok(map
            .next_value::<Option<Vec<Option<T>>>>()?
            .map(|list| list.into_iter().flatten().collect()))
    }
    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        map.serialize_entry(key, self)
    }
}

impl<K, V> Wire for IndexMap<K, V>
where
    K: Hash + Eq + Serialize + DeserializeOwned,
    V: MapValue + Serialize,
{
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        Ok(map
            .next_value::<Option<IndexMap<K, Option<V::Stored>>>>()?
            .map(|entries| {
                entries
                    .into_iter()
                    .filter_map(|(key, value)| V::from_stored(value).map(|value| (key, value)))
                    .collect()
            }))
    }
    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        map.serialize_entry(key, self)
    }
}

pub(crate) fn object<'de, D, V>(deserializer: D, visitor: V) -> Result<V::Value, D::Error>
where
    D: Deserializer<'de>,
    V: serde::de::Visitor<'de>,
{
    deserializer.deserialize_map(visitor)
}

/// Declares a stored object: the struct, its C#-compatible defaults and both serde impls.
/// Every such struct gets a public `extra` map for unknown fields.
macro_rules! stored {
    (
        $(#[$meta:meta])*
        pub struct $name:ident {
            $(
                $(#[$fmeta:meta])*
                $wire:literal => pub $field:ident : $ty:ty = $default:expr,
            )*
        }
        $(runtime {
            $($(#[$rmeta:meta])* pub $rfield:ident : $rty:ty,)*
        })?
    ) => {
        $(#[$meta])*
        pub struct $name {
            $($(#[$fmeta])* pub $field: $ty,)*
            $($($(#[$rmeta])* pub $rfield: $rty,)*)?
            /// Fields this build does not know, kept for the next save.
            pub extra: $crate::settings::wire::Extra,
        }

        impl Default for $name {
            fn default() -> Self {
                Self {
                    $($field: $default,)*
                    $($($rfield: Default::default(),)*)?
                    extra: Default::default(),
                }
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeMap;
                let mut map = serializer.serialize_map(None)?;
                $($crate::settings::wire::Wire::write(&self.$field, $wire, &mut map)?;)*
                for (key, value) in &self.extra {
                    if !matches!(key.as_str(), $($wire)|*) {
                        map.serialize_entry(key, value)?;
                    }
                }
                map.end()
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Fields;
                impl<'de> serde::de::Visitor<'de> for Fields {
                    type Value = $name;
                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str(concat!("a ", stringify!($name), " object"))
                    }
                    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<$name, A::Error> {
                        let mut out = $name::default();
                        while let Some(key) = map.next_key::<String>()? {
                            match key.as_str() {
                                $($wire => {
                                    if let Some(value) = <$ty as $crate::settings::wire::Wire>::read(&mut map)? {
                                        out.$field = value;
                                    }
                                })*
                                _ => {
                                    let value = map.next_value()?;
                                    out.extra.insert(key, value);
                                }
                            }
                        }
                        Ok(out)
                    }
                }
                $crate::settings::wire::object(deserializer, Fields)
            }
        }

        $crate::settings::wire::plain_wire!($name);
    };
}
pub(crate) use stored;

/// An enum C# writes as a number. An undefined number reads as `$fallback`.
macro_rules! numbered {
    (
        $(#[$meta:meta])*
        pub enum $name:ident { $($(#[$vmeta:meta])* $variant:ident = $value:literal,)* }
        default = $default:ident, undefined = $fallback:ident
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$vmeta])* $variant = $value,)* }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant,)*];
            pub fn number(self) -> i32 {
                self as i32
            }
            /// The C# fallback applies to numbers outside the enum.
            pub fn from_number(number: i32) -> Self {
                match number {
                    $($value => Self::$variant,)*
                    _ => Self::$fallback,
                }
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::$default
            }
        }

        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_i32(self.number())
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                <i32 as serde::Deserialize>::deserialize(deserializer).map(Self::from_number)
            }
        }

        $crate::settings::wire::plain_wire!($name);
    };
}
pub(crate) use numbered;
