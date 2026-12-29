//! The optional wallpaper is a Rust-only addition. A bad setting here must never
//! quarantine an otherwise usable workspace.

use super::wire::{Extra, Wire};
use serde::{Serialize, de::MapAccess, ser::SerializeMap};
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct Background {
    pub enabled: bool,
    pub path: String,
    pub opacity: i32,
    pub match_colors: bool,
    pub tint: i32,
    pub contrast: i32,
    pub accent: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            enabled: false,
            path: String::new(),
            opacity: 60,
            match_colors: true,
            tint: 65,
            contrast: 50,
            accent: None,
            extra: Extra::new(),
        }
    }
}

impl Wire for Background {
    fn read<'de, A: MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        Ok(map.next_value::<Option<Value>>()?.map(Self::from))
    }

    fn write<M: SerializeMap>(&self, key: &'static str, map: &mut M) -> Result<(), M::Error> {
        // Preserve the exact shape of a 0.10.0 file until this add-on is configured.
        if self == &Self::default() {
            return Ok(());
        }
        map.serialize_entry(key, self)
    }
}

impl From<Value> for Background {
    fn from(value: Value) -> Self {
        let mut out = Self::default();
        let Value::Object(mut fields) = value else {
            return out;
        };
        if let Some(Value::Bool(enabled)) = fields.remove("Enabled") {
            out.enabled = enabled;
        }
        if let Some(Value::String(path)) = fields.remove("Path") {
            out.path = path;
        }
        if let Some(Value::Bool(auto)) = fields.remove("MatchColors") {
            out.match_colors = auto;
        }
        for (key, target) in [
            ("Opacity", &mut out.opacity),
            ("Tint", &mut out.tint),
            ("Contrast", &mut out.contrast),
        ] {
            if let Some(Value::Number(n)) = fields.remove(key)
                && let Some(v) = n.as_f64()
            {
                *target = v.round() as i32;
            }
        }
        if let Some(Value::String(accent)) = fields.remove("Accent") {
            out.accent = Some(accent);
        }
        out.extra = fields;
        out
    }
}

impl Background {
    pub fn normalize(&mut self) {
        self.opacity = self.opacity.clamp(0, 100);
        self.tint = self.tint.clamp(0, 100);
        self.contrast = self.contrast.clamp(0, 100);
        if !Self::local_image(&self.path) {
            self.path.clear();
            self.enabled = false;
        }
        self.accent = self.accent.as_deref().and_then(Self::hex);
    }

    pub fn hex(value: &str) -> Option<String> {
        let digits = value.trim().strip_prefix('#')?;
        (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| format!("#{}", digits.to_ascii_uppercase()))
    }

    /// Purely lexical. Never ask the filesystem about an untrusted share, device,
    /// drive-relative name or alternate data stream, even to check for existence.
    pub fn local_image(path: &str) -> bool {
        let bytes = path.as_bytes();
        if bytes.len() < 4 || bytes.len() > 32_767 || path.chars().any(char::is_control) {
            return false;
        }
        let tail = if bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\')
        {
            &path[3..]
        } else if cfg!(not(windows)) && path.starts_with('/') && !path.starts_with("//") {
            &path[1..]
        } else {
            return false;
        };
        if tail.contains([':', '*', '?', '"', '<', '>', '|']) {
            return false;
        }
        for part in tail.split(['/', '\\']) {
            if part.is_empty() || part.ends_with(['.', ' ']) {
                return false;
            }
            let stem = part.split('.').next().unwrap_or("").trim_end();
            if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"]
                .iter()
                .any(|name| stem.eq_ignore_ascii_case(name))
                || stem.get(..3).is_some_and(|prefix| {
                    (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
                        && matches!(
                            &stem[3..],
                            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                        )
                })
            {
                return false;
            }
        }
        tail.rsplit_once('.').is_some_and(|(_, extension)| {
            ["png", "jpeg", "jpg", "webp", "bmp"]
                .iter()
                .any(|name| extension.eq_ignore_ascii_case(name))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Settings;

    #[test]
    fn round_trip_and_clamp_without_touching_legacy_options() {
        let mut s = Settings::from_json(
            br##"{"Palette":3,"Light":true,"Background":{
            "Enabled":true,"Path":"C:\\art\\scene.WEBP","MatchColors":false,
            "Opacity":-10,"Tint":400,"Contrast":83,"Accent":" #ab21cD ","Future":[42]}}"##,
        )
        .unwrap();
        let b = &s.background;
        assert!(b.enabled && !b.match_colors && s.light);
        assert_eq!(b.path, r"C:\art\scene.WEBP");
        assert_eq!((b.opacity, b.tint, b.contrast), (0, 100, 83));
        assert_eq!(b.accent.as_deref(), Some("#AB21CD"));
        assert_eq!(b.extra["Future"][0], 42);
        let saved = serde_json::to_vec(&s).unwrap();
        s.normalize();
        assert_eq!(Settings::from_json(&saved).unwrap(), s);
    }

    #[test]
    fn missing_or_mistyped_addon_values_never_invalidate_the_workspace() {
        for json in [
            r#"{"Size":17}"#,
            r#"{"Size":17,"Background":null}"#,
            r#"{"Size":17,"Background":[true]}"#,
            r#"{"Size":17,"Background":false}"#,
            r#"{"Size":17,"Background":{"Enabled":1,"Path":{},"Tint":"large","MatchColors":null,"Opacity":[],"Accent":"oops"}}"#,
        ] {
            let s = Settings::from_json(json.as_bytes()).unwrap();
            assert_eq!(s.size, 17);
            assert_eq!(s.background, Background::default());
        }
        let s = Settings::from_json(br##"{"Background":{"Enabled":true,"Contrast":-500,"Opacity":99999999999999,"Tint":null,"Path":"//example/x.png","Accent":"#123"}}"##).unwrap();
        assert!(!s.background.enabled);
        assert!(s.background.path.is_empty() && s.background.accent.is_none());
        assert_eq!((s.background.contrast, s.background.opacity), (0, 100));
    }

    #[test]
    fn refuses_shares_devices_streams_and_relative_names() {
        for path in [
            r"\\share\art\x.png",
            "//host/x.jpg",
            r"\\?\C:\x.png",
            r"\\.\pipe\x.bmp",
            r"\??\C:\x.png",
            r"\x.jpg",
            "C:x.png",
            "../x.jpg",
            "https://example.org/x.png",
            "C:/art/../x.png",
            "C:/art/NUL.jpg",
            r"C:\com1.png",
            "C:/file:name.png",
            "C:/image.gif",
            "C:/x.png\0.jpg",
            "C:/x.png.",
        ] {
            assert!(!Background::local_image(path), "{path:?}");
        }
        for path in [
            r"D:\壁紙\Sunset 2.PNG",
            "C:/photo.JPG",
            r"C:\dot.name.jpeg",
            "e:/a.webp",
            "z:/Art (1).bmp",
        ] {
            assert!(Background::local_image(path), "{path:?}");
        }
    }
}
