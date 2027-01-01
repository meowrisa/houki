//! Switches only the Rust client has. Each is written once it differs from its default.

use super::wire::Wire;
use serde::{de::MapAccess, ser::SerializeMap};
use serde_json::Value;

/// Written only when off, so a 0.10.0 file keeps its shape. Anything but `false` reads
/// as on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefaultOn(pub bool);

impl Wire for DefaultOn {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        Ok(Some(Self(map.next_value::<Value>()? != Value::Bool(false))))
    }

    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        if self.0 {
            return Ok(());
        }
        map.serialize_entry(key, &false)
    }
}

/// The same for one that is off unless turned on. Only `true` reads as on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DefaultOff(pub bool);

impl Wire for DefaultOff {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        Ok(Some(Self(map.next_value::<Value>()? == Value::Bool(true))))
    }

    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        if self.0 {
            map.serialize_entry(key, &true)?;
        }
        Ok(())
    }
}

/// Which corner of the screen the in-app popup sits in. Written once it is not the first;
/// anything unknown reads as it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Corner {
    #[default]
    BottomRight = 0,
    BottomLeft = 1,
    TopRight = 2,
    TopLeft = 3,
}

impl Wire for Corner {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        Ok(Some(match map.next_value::<Value>()?.as_i64() {
            Some(1) => Self::BottomLeft,
            Some(2) => Self::TopRight,
            Some(3) => Self::TopLeft,
            _ => Self::BottomRight,
        }))
    }

    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        if *self != Self::default() {
            map.serialize_entry(key, &(*self as i32))?;
        }
        Ok(())
    }
}
