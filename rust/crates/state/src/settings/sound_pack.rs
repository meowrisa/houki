//! Built-ins and user folders have separate names on disk so a folder can be
//! called "Houki" or "Radio" without shadowing a built-in.

use super::wire::Wire;
use serde::{de::MapAccess, ser::SerializeMap};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SoundPack {
    #[default]
    Houki,
    Radio,
    Blip,
    Messenger,
    Wood,
    Local,
    Folder(String),
}

impl SoundPack {
    pub const BUILTINS: [Self; 5] = [
        Self::Houki,
        Self::Radio,
        Self::Blip,
        Self::Messenger,
        Self::Wood,
    ];

    pub fn label(&self) -> &str {
        match self {
            Self::Houki => "Houki",
            Self::Radio => "Radio (TeamSpeak style)",
            Self::Blip => "Blip (Discord style)",
            Self::Messenger => "Messenger (MSN style)",
            Self::Wood => "Wood and chimes",
            Self::Local => "My sounds",
            Self::Folder(name) => name,
        }
    }

    pub fn folder(name: &str) -> Option<Self> {
        if name.trim().is_empty()
            || name == "."
            || name == ".."
            || name.contains(['/', '\\', ':'])
            || name.chars().any(char::is_control)
            || name.encode_utf16().count() > 255
        {
            return None;
        }
        Some(Self::Folder(name.into()))
    }

    pub(super) fn normalize(&mut self) {
        if let Self::Folder(name) = self
            && Self::folder(name).is_none()
        {
            *self = Self::Houki;
        }
    }
}

impl Wire for SoundPack {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        let Some(value) = map.next_value::<Option<String>>()? else {
            return Ok(None);
        };
        Ok(if let Some(name) = value.strip_prefix("folder=") {
            Self::folder(name)
        } else {
            Some(match value.trim().to_ascii_lowercase().as_str() {
                "radio" => Self::Radio,
                "blip" => Self::Blip,
                "messenger" => Self::Messenger,
                "wood" => Self::Wood,
                "local" => Self::Local,
                _ => Self::Houki,
            })
        })
    }

    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        let value = match self {
            Self::Houki => return Ok(()),
            Self::Radio => "radio",
            Self::Blip => "blip",
            Self::Messenger => "messenger",
            Self::Wood => "wood",
            Self::Local => "local",
            Self::Folder(name) if Self::folder(name).is_some() => &format!("folder={name}"),
            Self::Folder(_) => return Ok(()),
        };
        map.serialize_entry(key, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Settings;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn stored_pack() {
        let read = |value| {
            from_value::<Settings>(json!({"SoundPack":value}))
                .unwrap()
                .sound_pack
        };
        for key in [
            "",
            "unknown",
            "folder=",
            "folder=.",
            "folder=..",
            "folder=/tmp",
            "folder=a/b",
            r"folder=..\x",
            r"folder=\\host",
            "folder=C:x",
            "folder=a\nb",
            "folder=\0",
        ] {
            assert_eq!(read(key), SoundPack::Houki, "{key:?}");
        }
        assert_eq!(read("  RaDio "), SoundPack::Radio);
        for pack in SoundPack::BUILTINS
            .into_iter()
            .chain([SoundPack::Local])
            .chain(["Wood 桜", "Wait.. what", "..."].map(|name| SoundPack::Folder(name.into())))
        {
            let settings = Settings {
                sound_pack: pack.clone(),
                sounds_dir: Some("never-store".into()),
                ..Default::default()
            };
            let value = to_value(&settings).unwrap();
            assert!(!value.to_string().contains("never-store"));
            assert_eq!(value.get("SoundPack").is_none(), pack == SoundPack::Houki);
            assert_eq!(from_value::<Settings>(value).unwrap().sound_pack, pack);
        }
        let mut settings = Settings {
            sound_pack: SoundPack::Folder("../bad".into()),
            ..Default::default()
        };
        settings.normalize();
        assert_eq!(settings.sound_pack, SoundPack::Houki);
    }
}
