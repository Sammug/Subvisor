//! Secret redaction applied to event payloads before persistence.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

const REPLACEMENT: &str = "[REDACTED]";

#[allow(clippy::expect_used)]
static ANTHROPIC_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"sk-ant-[A-Za-z0-9_\-]{8,}").expect("valid regex"));
#[allow(clippy::expect_used)]
static BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)bearer\s+[A-Za-z0-9._\-]{16,}").expect("valid regex"));

/// Recursively replace secrets inside every JSON string with `[REDACTED]`.
pub fn redact(value: &mut Value) {
    match value {
        Value::String(s) => {
            let first = ANTHROPIC_KEY.replace_all(s, REPLACEMENT);
            let second = BEARER.replace_all(&first, REPLACEMENT);
            if second != *s {
                *s = second.into_owned();
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        Value::Object(map) => map.values_mut().for_each(redact),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_anthropic_keys_nested() {
        let mut v = json!({"a":["x sk-ant-api03-abcdefghijk y"], "n": 1, "b": {"c": "plain"}});
        redact(&mut v);
        assert_eq!(
            v,
            json!({"a":["x [REDACTED] y"], "n": 1, "b": {"c": "plain"}})
        );
    }

    #[test]
    fn redacts_bearer_tokens_case_insensitive() {
        let mut v = json!("Authorization: BEARER abcdefghijklmnop1234");
        redact(&mut v);
        assert_eq!(v, json!("Authorization: [REDACTED]"));
        let mut short = json!("bearer short");
        redact(&mut short);
        assert_eq!(short, json!("bearer short"));
    }
}
