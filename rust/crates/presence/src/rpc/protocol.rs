//! RPC handshake, command payloads, and activity conversion.

use crate::rpc::RpcUser;
use crate::rpc::frame::close_code;
use aaacord_types::activity::{ActivityButton, OwnActivity, kind};
use aaacord_types::json::Json;
use aaacord_types::{Id, Text, is_snowflake};
use serde_json::{Map, Value, json};

const TEXT_LIMIT: usize = 128;
const IMAGE_LIMIT: usize = 313;
const LINK_URL_LIMIT: usize = 256;
const BUTTON_LABEL_LIMIT: usize = 32;
const BUTTON_URL_LIMIT: usize = 512;
const MAX_BUTTONS: usize = 2;
const SECONDS_CUTOFF: i64 = 100_000_000_000;

/// Validates a handshake payload and returns the application id.
pub fn parse_handshake(payload: &Value) -> Result<Id, (u16, &'static str)> {
    if !payload.is_object() {
        return Err((close_code::UNSUPPORTED, "Invalid handshake"));
    }

    let version_ok = match payload.get("v") {
        Some(v) if v.as_i64() == Some(1) => true,
        Some(v) => v.as_str().and_then(|s| s.trim().parse::<i64>().ok()) == Some(1),
        None => false,
    };
    if !version_ok {
        return Err((close_code::INVALID_VERSION, "Invalid version"));
    }

    let client_id = payload
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|s| is_snowflake(s))
        .ok_or((close_code::INVALID_CLIENT_ID, "Invalid client id"))?;

    Ok(Id::from(client_id))
}

pub fn rpc_user_json(user: &RpcUser) -> Value {
    json!({
        "id": &*user.id,
        "username": &*user.username,
        "discriminator": "0",
        "global_name": if user.global_name.is_empty() {
            Value::Null
        } else {
            json!(&*user.global_name)
        },
        "avatar": if user.avatar.is_empty() {
            Value::Null
        } else {
            json!(&*user.avatar)
        },
        "avatar_decoration_data": Value::Null,
        "bot": false,
        "flags": 0,
        "premium_type": 0,
    })
}

pub fn ready_dispatch(user: &RpcUser) -> Value {
    json!({
        "cmd": "DISPATCH",
        "evt": "READY",
        "nonce": Value::Null,
        "data": {
            "v": 1,
            "config": {
                "cdn_host": "cdn.discordapp.com",
                "api_endpoint": "//discord.com/api",
                "environment": "production",
            },
            "user": rpc_user_json(user),
        }
    })
}

pub fn error_reply(cmd: &str, nonce: Value, code: u16, message: &str) -> Value {
    json!({
        "cmd": cmd,
        "evt": "ERROR",
        "nonce": nonce,
        "data": {
            "code": code,
            "message": message,
        }
    })
}

pub fn activity_join_dispatch(secret: &str) -> Value {
    json!({
        "cmd": "DISPATCH",
        "evt": "ACTIVITY_JOIN",
        "nonce": Value::Null,
        "data": {
            "secret": secret,
        }
    })
}

pub fn activity_join_request_dispatch(user: &RpcUser) -> Value {
    json!({
        "cmd": "DISPATCH",
        "evt": "ACTIVITY_JOIN_REQUEST",
        "nonce": Value::Null,
        "data": {
            "user": rpc_user_json(user),
        }
    })
}

pub fn is_supported_subscription(evt: &str) -> bool {
    matches!(
        evt,
        "ACTIVITY_JOIN" | "ACTIVITY_SPECTATE" | "ACTIVITY_JOIN_REQUEST" | "ACTIVITY_INVITE"
    )
}

/// Parses a snowflake from either a string or an unsigned integer.
pub fn parse_snowflake_value(value: &Value) -> Option<Id> {
    if let Some(s) = value.as_str() {
        return is_snowflake(s).then(|| Id::from(s));
    }
    if let Some(n) = value.as_u64() {
        let s = n.to_string();
        return is_snowflake(&s).then(|| Id::from(s));
    }
    None
}

pub fn parse_pid(args: &Value) -> Option<u32> {
    args.get("pid")
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

fn truncate_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

fn truncate_text(s: &str, max_chars: usize) -> Text {
    truncate_chars(s, max_chars).into()
}

fn has_ascii_prefix(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// The text, or nothing if it is too long to be used whole.
fn whole_text(s: &str, max_chars: usize) -> Text {
    if truncate_chars(s, max_chars).len() == s.len() {
        s.into()
    } else {
        "".into()
    }
}

fn sanitize_http_url(s: &str, max_chars: usize) -> Text {
    if has_ascii_prefix(s, "http://") || has_ascii_prefix(s, "https://") {
        whole_text(s, max_chars)
    } else {
        "".into()
    }
}

fn sanitize_image(s: &str, max_chars: usize) -> Text {
    if has_ascii_prefix(s, "http://") {
        "".into()
    } else {
        whole_text(s, max_chars)
    }
}

fn parse_timestamp(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return normalize_timestamp_int(n);
    }
    if let Some(f) = value.as_f64() {
        return normalize_timestamp_float(f);
    }
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        if let Ok(n) = trimmed.parse::<i64>() {
            return normalize_timestamp_int(n);
        }
        if let Ok(f) = trimmed.parse::<f64>() {
            return normalize_timestamp_float(f);
        }
    }
    None
}

fn normalize_timestamp_int(n: i64) -> Option<i64> {
    if n < 0 {
        return None;
    }
    if n < SECONDS_CUTOFF {
        n.checked_mul(1000)
    } else {
        Some(n)
    }
}

fn normalize_timestamp_float(f: f64) -> Option<i64> {
    if !f.is_finite() || f < 0.0 {
        return None;
    }
    let ms = if f < SECONDS_CUTOFF as f64 {
        (f * 1000.0).floor()
    } else {
        f.floor()
    };
    if ms <= i64::MAX as f64 {
        Some(ms as i64)
    } else {
        None
    }
}

fn parse_party_size(value: &Value) -> Option<(u32, u32)> {
    let arr = value.as_array()?;
    let current = arr
        .first()
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    let max = arr
        .get(1)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    (current > 0 && max > 0).then_some((current, max))
}

/// Converts `args.activity` into `OwnActivity`, or `None` when cleared.
pub fn convert_activity(client_id: &Id, raw: &Value) -> Result<Option<OwnActivity>, &'static str> {
    if raw.is_null() {
        return Ok(None);
    }
    if !raw.is_object() {
        return Err("Activity must be an object or null");
    }

    let activity_kind = raw
        .get("type")
        .and_then(Value::as_i64)
        .filter(|t| matches!(t, 0 | 2 | 3 | 5))
        .map_or(kind::PLAYING, |t| t as i32);

    let timestamps = raw.field("timestamps");
    let assets = raw.field("assets");
    let party = raw.field("party");
    let secrets = raw.field("secrets");

    let mut buttons = Vec::new();
    for item in raw.list("buttons") {
        if buttons.len() >= MAX_BUTTONS {
            break;
        }
        let label = truncate_text(item.str_("label"), BUTTON_LABEL_LIMIT);
        let url = sanitize_http_url(item.str_("url"), BUTTON_URL_LIMIT);
        if !label.is_empty() && !url.is_empty() {
            buttons.push(ActivityButton { label, url });
        }
    }

    let status_display = raw
        .get("status_display_type")
        .and_then(Value::as_i64)
        .filter(|n| (0..=2).contains(n))
        .map(|n| n as i32);

    Ok(Some(OwnActivity {
        app_id: Some(client_id.clone()),
        name: truncate_text(raw.str_("name"), TEXT_LIMIT),
        kind: activity_kind,
        details: truncate_text(raw.str_("details"), TEXT_LIMIT),
        details_url: sanitize_http_url(raw.str_("details_url"), LINK_URL_LIMIT),
        state: truncate_text(raw.str_("state"), TEXT_LIMIT),
        state_url: sanitize_http_url(raw.str_("state_url"), LINK_URL_LIMIT),
        start: parse_timestamp(timestamps.field("start")),
        end: parse_timestamp(timestamps.field("end")),
        large_image: sanitize_image(assets.str_("large_image"), IMAGE_LIMIT),
        large_text: truncate_text(assets.str_("large_text"), TEXT_LIMIT),
        small_image: sanitize_image(assets.str_("small_image"), IMAGE_LIMIT),
        small_text: truncate_text(assets.str_("small_text"), TEXT_LIMIT),
        party_id: whole_text(party.str_("id"), TEXT_LIMIT),
        party_size: parse_party_size(party.field("size")),
        join_secret: whole_text(secrets.str_("join"), TEXT_LIMIT),
        buttons,
        instance: raw.flag("instance"),
        status_display,
        sync_id: "".into(),
        album_id: "".into(),
    }))
}

/// Builds the echoed `data` object for a `SET_ACTIVITY` response.
pub fn activity_reply_data(activity: &OwnActivity, client_id: &Id) -> Value {
    let mut map = Map::new();
    map.insert("application_id".into(), json!(&**client_id));
    map.insert("name".into(), json!(&*activity.name));
    map.insert("type".into(), json!(activity.kind));

    if !activity.details.is_empty() {
        map.insert("details".into(), json!(&*activity.details));
    }
    if !activity.details_url.is_empty() {
        map.insert("details_url".into(), json!(&*activity.details_url));
    }
    if !activity.state.is_empty() {
        map.insert("state".into(), json!(&*activity.state));
    }
    if !activity.state_url.is_empty() {
        map.insert("state_url".into(), json!(&*activity.state_url));
    }

    if activity.start.is_some() || activity.end.is_some() {
        let mut ts = Map::new();
        if let Some(start) = activity.start {
            ts.insert("start".into(), json!(start));
        }
        if let Some(end) = activity.end {
            ts.insert("end".into(), json!(end));
        }
        map.insert("timestamps".into(), Value::Object(ts));
    }

    if !activity.large_image.is_empty()
        || !activity.large_text.is_empty()
        || !activity.small_image.is_empty()
        || !activity.small_text.is_empty()
    {
        let mut assets = Map::new();
        if !activity.large_image.is_empty() {
            assets.insert("large_image".into(), json!(&*activity.large_image));
        }
        if !activity.large_text.is_empty() {
            assets.insert("large_text".into(), json!(&*activity.large_text));
        }
        if !activity.small_image.is_empty() {
            assets.insert("small_image".into(), json!(&*activity.small_image));
        }
        if !activity.small_text.is_empty() {
            assets.insert("small_text".into(), json!(&*activity.small_text));
        }
        map.insert("assets".into(), Value::Object(assets));
    }

    if !activity.party_id.is_empty() || activity.party_size.is_some() {
        let mut party = Map::new();
        if !activity.party_id.is_empty() {
            party.insert("id".into(), json!(&*activity.party_id));
        }
        if let Some((current, max)) = activity.party_size {
            party.insert("size".into(), json!([current, max]));
        }
        map.insert("party".into(), Value::Object(party));
    }

    if !activity.buttons.is_empty() {
        let btns: Vec<Value> = activity
            .buttons
            .iter()
            .map(|b| json!({"label": &*b.label, "url": &*b.url}))
            .collect();
        map.insert("buttons".into(), Value::Array(btns));
    }

    if activity.instance {
        map.insert("instance".into(), Value::Bool(true));
    }
    if let Some(display) = activity.status_display {
        map.insert("status_display_type".into(), json!(display));
    }

    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_validation() {
        assert_eq!(
            parse_handshake(&json!({"v": 1, "client_id": "123456789"})),
            Ok(Id::from("123456789"))
        );
        assert_eq!(
            parse_handshake(&json!({"v": "1", "client_id": "123456789"})),
            Ok(Id::from("123456789"))
        );
        assert_eq!(
            parse_handshake(&json!({"v": 2, "client_id": "123456789"}))
                .unwrap_err()
                .0,
            close_code::INVALID_VERSION
        );
        assert_eq!(
            parse_handshake(&json!({"v": 1, "client_id": "not-a-snowflake"}))
                .unwrap_err()
                .0,
            close_code::INVALID_CLIENT_ID
        );
        assert_eq!(
            parse_handshake(&json!({"v": 1})).unwrap_err().0,
            close_code::INVALID_CLIENT_ID
        );
    }

    #[test]
    fn activity_conversion_limits_multibyte_and_timestamps() {
        let app_id: Id = "111222333444".into();
        let long_jp = "あ".repeat(150);
        let long_label = "界".repeat(40);
        let long_img = "x".repeat(350);

        let raw = json!({
            "application_id": "999999999999",
            "name": long_jp,
            "type": 3,
            "details": "d".repeat(200),
            "details_url": "ftp://bad.example/path",
            "state": "s".repeat(200),
            "state_url": "https://example.com/ok",
            "timestamps": {
                "start": 1_700_000_000.5,
                "end": "1700000001000"
            },
            "assets": {
                "large_image": long_img,
                "large_text": "lt".repeat(100),
                "small_image": "http://insecure.example/a.png",
                "small_text": "st"
            },
            "party": {
                "id": "p".repeat(140),
                "size": [2, 5]
            },
            "secrets": {
                "join": "sec".repeat(60)
            },
            "buttons": [
                {"label": long_label, "url": "https://a.example"},
                {"label": "skip-bad-url", "url": "javascript:alert(1)"},
                {"label": "second", "url": "http://b.example"},
                {"label": "third-dropped", "url": "https://c.example"}
            ],
            "instance": true,
            "status_display_type": 2
        });

        let act = convert_activity(&app_id, &raw).unwrap().unwrap();
        assert_eq!(act.app_id, Some(app_id.clone()));
        assert_eq!(act.name.chars().count(), 128);
        assert_eq!(act.kind, kind::WATCHING);
        assert_eq!(act.details.chars().count(), 128);
        assert_eq!(&*act.details_url, "");
        assert_eq!(act.state.chars().count(), 128);
        assert_eq!(&*act.state_url, "https://example.com/ok");
        assert_eq!(act.start, Some(1_700_000_000_500));
        assert_eq!(act.end, Some(1_700_000_001_000));
        // A part of an address, id or secret is worth nothing.
        assert_eq!(&*act.large_image, "");
        assert_eq!(act.large_text.chars().count(), 128);
        assert_eq!(&*act.small_image, "");
        assert_eq!(&*act.small_text, "st");
        assert_eq!(&*act.party_id, "");
        assert_eq!(act.party_size, Some((2, 5)));
        assert_eq!(&*act.join_secret, "");
        assert_eq!(act.buttons.len(), 2);
        assert_eq!(act.buttons[0].label.chars().count(), 32);
        assert_eq!(&*act.buttons[0].url, "https://a.example");
        assert_eq!(&*act.buttons[1].label, "second");
        assert_eq!(&*act.buttons[1].url, "http://b.example");
        assert!(act.instance);
        assert_eq!(act.status_display, Some(2));
    }

    #[test]
    fn activity_edge_cases() {
        let app_id: Id = "12345".into();

        // Null clears.
        assert_eq!(convert_activity(&app_id, &Value::Null).unwrap(), None);

        // Unusable content still yields an activity; invalid type falls back to 0.
        let act = convert_activity(
            &app_id,
            &json!({
                "type": 4,
                "status_display_type": 9,
                "party": { "size": [0, 4] },
                "timestamps": { "start": "1700000000" },
                "buttons": [{ "label": "no-url" }]
            }),
        )
        .unwrap()
        .unwrap();
        assert_eq!(act.app_id, Some(app_id));
        assert_eq!(act.kind, kind::PLAYING);
        assert_eq!(&*act.name, "");
        assert_eq!(act.status_display, None);
        assert_eq!(act.party_size, None);
        assert_eq!(act.start, Some(1_700_000_000_000));
        assert!(act.buttons.is_empty());
    }
}
