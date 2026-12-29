//! Lenient accessors for Discord payloads. A missing or mistyped field reads as empty and never panics.
use crate::{Id, Text};
use serde_json::Value;

pub trait Json {
    fn field(&self, key: &str) -> &Value;
    fn str_(&self, key: &str) -> &str;
    fn int(&self, key: &str) -> Option<i64>;
    fn list(&self, key: &str) -> &[Value];
    fn flag(&self, key: &str) -> bool {
        self.field(key).as_bool().unwrap_or(false)
    }
    fn text(&self, key: &str) -> Text {
        self.str_(key).into()
    }
    /// `None` when missing or empty.
    fn id(&self, key: &str) -> Option<Id> {
        Some(self.str_(key))
            .filter(|s| !s.is_empty())
            .map(Into::into)
    }
    /// `global_name`, falling back to `username`.
    fn display_name(&self) -> &str {
        match self.str_("global_name") {
            "" => self.str_("username"),
            name => name,
        }
    }
    /// Permission bitfields arrive as decimal strings, occasionally as numbers.
    fn bits(&self, key: &str) -> Option<u64>;
}

impl Json for Value {
    fn field(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&Value::Null)
    }
    fn str_(&self, key: &str) -> &str {
        self.field(key).as_str().unwrap_or("")
    }
    fn int(&self, key: &str) -> Option<i64> {
        self.field(key).as_i64()
    }
    fn list(&self, key: &str) -> &[Value] {
        self.field(key).as_array().map_or(&[], Vec::as_slice)
    }
    fn bits(&self, key: &str) -> Option<u64> {
        let v = self.field(key);
        v.as_u64().or_else(|| v.as_str()?.parse().ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn wrong_shapes_read_as_empty() {
        let v = json!({"a": 1, "b": "x", "p": "8", "l": {}});
        assert_eq!(
            (v.str_("a"), v.int("b"), v.list("l").len(), v.bits("p")),
            ("", None, 0, Some(8))
        );
        assert_eq!(Value::Null.display_name(), "");
    }
}
