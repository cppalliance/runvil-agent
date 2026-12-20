use std::cmp::Reverse;
use std::fmt;

use serde_json::{Map, Value};

const REDACTED: &str = "[REDACTED]";

const SECRET_PREFIXES: &[&str] = &[
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "AKIA",
    "AIza",
    "BSA",
    "rvk_",
    "sk-",
];

const SENSITIVE_KEYS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "api_key",
    "apikey",
    "x-api-key",
    "x-subscription-token",
    "access_token",
    "refresh_token",
    "client_secret",
    "bearer_token",
    "secret_key",
    "private_key",
];

#[derive(Clone, Default)]
pub struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    pub fn new(secrets: impl IntoIterator<Item = String>) -> Self {
        let mut redactor = Self::default();
        for secret in secrets {
            redactor.add_secret(secret);
        }
        redactor
    }

    pub fn add_secret(&mut self, secret: impl Into<String>) {
        let secret = secret.into();
        if secret.is_empty() {
            return;
        }
        if !self.secrets.contains(&secret) {
            self.secrets.push(secret);
            self.secrets.sort_by_key(|item| Reverse(item.len()));
        }
    }

    pub fn redact_str(&self, input: &str) -> String {
        let mut out = input.to_owned();
        for secret in &self.secrets {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), REDACTED);
            }
        }
        let out = scrub_authorization_headers(&out);
        let out = scrub_bearer_tokens(&out);
        scrub_prefixed_keys(&out)
    }

    pub fn redact_json(&self, value: &Value) -> Value {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
            Value::String(text) => Value::String(self.redact_str(text)),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| self.redact_json(item))
                    .collect::<Vec<_>>(),
            ),
            Value::Object(entries) => {
                let mut redacted = Map::with_capacity(entries.len());
                for (key, val) in entries {
                    let next = if is_sensitive_key(key) {
                        match val {
                            Value::String(text) if !text.is_empty() => {
                                Value::String(String::from(REDACTED))
                            }
                            other => self.redact_json(other),
                        }
                    } else {
                        self.redact_json(val)
                    };
                    redacted.insert(key.clone(), next);
                }
                Value::Object(redacted)
            }
        }
    }
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redactor")
            .field("secret_count", &self.secrets.len())
            .finish()
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_KEYS.contains(&lower.as_str())
}

fn scrub_authorization_headers(input: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let needle = "authorization:";
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel) = lower[cursor..].find(needle) {
        let start = cursor + rel;
        let boundary_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        if !boundary_ok {
            out.push_str(&input[cursor..start + needle.len()]);
            cursor = start + needle.len();
            continue;
        }

        let after_colon = start + needle.len();
        out.push_str(&input[cursor..after_colon]);

        let mut idx = after_colon;
        while idx < bytes.len() && (bytes[idx] == b' ' || bytes[idx] == b'\t') {
            out.push(bytes[idx] as char);
            idx += 1;
        }

        let rest_lower = &lower[idx..];
        let scheme_len = ["bearer ", "basic ", "token ", "apikey "]
            .iter()
            .find_map(|scheme| rest_lower.starts_with(scheme).then_some(scheme.len()));
        if let Some(len) = scheme_len {
            out.push_str(&input[idx..idx + len]);
            idx += len;
            while idx < bytes.len() && (bytes[idx] == b' ' || bytes[idx] == b'\t') {
                out.push(bytes[idx] as char);
                idx += 1;
            }
        }

        let value_start = idx;
        while idx < bytes.len() && is_header_token_byte(bytes[idx]) {
            idx += 1;
        }
        if idx > value_start {
            out.push_str(REDACTED);
        }
        cursor = idx;
    }

    out.push_str(&input[cursor..]);
    out
}

fn scrub_bearer_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let needle = "bearer ";
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel) = lower[cursor..].find(needle) {
        let start = cursor + rel;
        let boundary_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        if !boundary_ok {
            out.push_str(&input[cursor..start + needle.len()]);
            cursor = start + needle.len();
            continue;
        }

        let after_scheme = start + needle.len();
        out.push_str(&input[cursor..after_scheme]);

        let mut idx = after_scheme;
        while idx < bytes.len() && (bytes[idx] == b' ' || bytes[idx] == b'\t') {
            out.push(bytes[idx] as char);
            idx += 1;
        }

        if input[idx..].starts_with(REDACTED) {
            out.push_str(REDACTED);
            cursor = idx + REDACTED.len();
            continue;
        }

        let token_start = idx;
        while idx < bytes.len() && is_header_token_byte(bytes[idx]) {
            idx += 1;
        }
        if idx > token_start {
            out.push_str(REDACTED);
        }
        cursor = idx;
    }

    out.push_str(&input[cursor..]);
    out
}

fn scrub_prefixed_keys(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    let mut i = 0;

    while i < bytes.len() {
        let boundary_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
        if boundary_ok
            && let Some(prefix) = SECRET_PREFIXES
                .iter()
                .find(|prefix| bytes[i..].starts_with(prefix.as_bytes()))
        {
            let mut end = i + prefix.len();
            while end < bytes.len() && is_key_token_byte(bytes[end]) {
                end += 1;
            }
            if end - i >= 16 {
                out.push_str(&input[cursor..i]);
                out.push_str(REDACTED);
                cursor = end;
                i = end;
                continue;
            }
        }
        i += 1;
    }

    out.push_str(&input[cursor..]);
    out
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_key_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.'
}

fn is_header_token_byte(b: u8) -> bool {
    !b.is_ascii_whitespace()
        && !b.is_ascii_control()
        && !matches!(b, b'"' | b'\'' | b',' | b';' | b')' | b'}' | b']')
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn redacts_exact_secrets_bearer_headers_and_api_key_prefixes() {
        let redactor = Redactor::new([String::from("my-super-secret-gateway-token")]);
        assert_eq!(
            redactor.redact_str("failed with key my-super-secret-gateway-token"),
            "failed with key [REDACTED]"
        );
        assert_eq!(
            redactor.redact_str("Authorization: Bearer abc123.xyz789"),
            "Authorization: Bearer [REDACTED]"
        );
        assert_eq!(
            redactor.redact_str("token sk-proj-1234567890abcdef1234567890 leaked"),
            "token [REDACTED] leaked"
        );
        assert_eq!(
            redactor.redact_str("normal text sk-short stays"),
            "normal text sk-short stays"
        );
        assert_eq!(
            redactor.redact_str("person’s key — sk-proj-1234567890abcdef1234567890 привет 🦀"),
            "person’s key — [REDACTED] привет 🦀"
        );
        assert_eq!(
            redactor.redact_str("brave key BSA1234567890abcdef1234567890 leaked"),
            "brave key [REDACTED] leaked"
        );
    }

    #[test]
    fn redacts_nested_json_values_and_sensitive_keys() {
        let redactor = Redactor::new([String::from("gw-secret-999")]);
        let input = json!({
            "headers": {
                "Authorization": "Bearer raw-header-secret",
                "x-api-key": "raw-api-key",
                "x-subscription-token": "raw-brave-token",
                "content-type": "application/json"
            },
            "note": "saw gw-secret-999 in body",
            "max_tokens": 512
        });

        assert_eq!(
            redactor.redact_json(&input),
            json!({
                "headers": {
                    "Authorization": "[REDACTED]",
                    "x-api-key": "[REDACTED]",
                    "x-subscription-token": "[REDACTED]",
                    "content-type": "application/json"
                },
                "note": "saw [REDACTED] in body",
                "max_tokens": 512
            })
        );
    }

    #[test]
    fn debug_never_exposes_secrets() {
        let redactor = Redactor::new([String::from("top-secret-value")]);
        assert_eq!(format!("{redactor:?}"), "Redactor { secret_count: 1 }");
    }
}
