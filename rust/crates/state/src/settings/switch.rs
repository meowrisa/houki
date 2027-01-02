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

/// Main window opacity percentage (20..=100). Written once it differs from 100 so a
/// 0.10.0 file keeps its shape; null or non-integer values keep the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowOpacity(pub i32);

impl Default for WindowOpacity {
    fn default() -> Self {
        Self(100)
    }
}

impl Wire for WindowOpacity {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        let value = map.next_value::<Value>()?;
        Ok(value.as_i64().and_then(|n| i32::try_from(n).ok()).map(Self))
    }

    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        let clamped = self.0.clamp(20, 100);
        if clamped != 100 {
            map.serialize_entry(key, &clamped)?;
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

/// How long logged message edits and deletions are kept. Written once it differs from
/// [`Self::OnClose`]; anything unknown reads as [`Self::OnClose`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MessageLogRetention {
    #[default]
    OnClose = 0,
    Days3 = 1,
    Days7 = 2,
    Month1 = 3,
    Never = 4,
}

impl MessageLogRetention {
    pub const ALL: [Self; 5] = [
        Self::OnClose,
        Self::Days3,
        Self::Days7,
        Self::Month1,
        Self::Never,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::OnClose => "Clear on close",
            Self::Days3 => "3 days",
            Self::Days7 => "7 days",
            Self::Month1 => "1 month",
            Self::Never => "Never",
        }
    }

    pub const fn max_age_secs(self) -> Option<i64> {
        match self {
            Self::Days3 => Some(3 * 86_400),
            Self::Days7 => Some(7 * 86_400),
            Self::Month1 => Some(30 * 86_400),
            Self::OnClose | Self::Never => None,
        }
    }

    pub const fn persists(self) -> bool {
        !matches!(self, Self::OnClose)
    }
}

impl Wire for MessageLogRetention {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        let value = map.next_value::<Value>()?;
        let retention = match value.as_i64() {
            Some(1) => Self::Days3,
            Some(2) => Self::Days7,
            Some(3) => Self::Month1,
            Some(4) => Self::Never,
            _ => match value.as_str() {
                Some("Days3") => Self::Days3,
                Some("Days7") => Self::Days7,
                Some("Month1") => Self::Month1,
                Some("Never") => Self::Never,
                _ => Self::OnClose,
            },
        };
        Ok(Some(retention))
    }

    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        if *self != Self::default() {
            map.serialize_entry(key, &(*self as i32))?;
        }
        Ok(())
    }
}
