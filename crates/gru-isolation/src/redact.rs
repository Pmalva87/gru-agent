//! Secret redaction, terminal sanitization and output previews.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::env::is_secret_key;

/// Marker substituted for redacted secrets.
pub const REDACTED: &str = "[REDACTED]";
/// Suffix appended when previews are truncated.
pub const TRUNCATION_MARKER: &str = "[truncated]";
/// Minimum length for a literal secret value to be substituted; very short
/// strings would cause meaningless over-redaction.
const MIN_SECRET_LEN: usize = 6;

/// Redacts known secret values and common token-like patterns.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    secrets: Vec<String>,
}

impl Redactor {
    /// Build a redactor from secret-like variables in the parent environment.
    pub fn from_env(parent: &std::collections::BTreeMap<String, String>) -> Self {
        let mut secrets = BTreeSet::new();
        for (key, value) in parent {
            if is_secret_key(key) && value.len() >= MIN_SECRET_LEN {
                secrets.insert(value.clone());
            }
        }
        Self::from_secrets(secrets)
    }

    /// Build a redactor from an explicit set of secret strings.
    pub fn from_secrets(secrets: impl IntoIterator<Item = String>) -> Self {
        let unique: BTreeSet<String> = secrets
            .into_iter()
            .filter(|secret| secret.len() >= MIN_SECRET_LEN)
            .collect();
        let mut sorted: Vec<String> = unique.into_iter().collect();
        sorted.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        Self { secrets: sorted }
    }

    /// Add one secret value.
    pub fn add_secret(&mut self, secret: impl Into<String>) {
        let secret = secret.into();
        if secret.len() >= MIN_SECRET_LEN && !self.secrets.contains(&secret) {
            self.secrets.push(secret);
            self.secrets
                .sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        }
    }

    /// Replace known secrets and token-like patterns in `text`.
    pub fn redact(&self, text: &str) -> String {
        let known = self.redact_known(text);
        let tokens = redact_token_patterns(&known);
        redact_secret_assignments(&tokens)
    }

    /// Strip control sequences, redact and truncate to `max_chars` characters.
    pub fn preview(&self, text: &str, max_chars: usize) -> String {
        let sanitized = sanitize_terminal(text);
        let redacted = self.redact(&sanitized);
        if redacted.chars().count() <= max_chars {
            return redacted;
        }
        let mut output: String = redacted.chars().take(max_chars).collect();
        output.push_str(TRUNCATION_MARKER);
        output
    }

    /// Recursively redact all strings inside a JSON value.
    pub fn redact_json(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.redact(text)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.redact_json(item)).collect())
            }
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), self.redact_json(value)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    fn redact_known(&self, text: &str) -> String {
        if self.secrets.is_empty() {
            return text.to_owned();
        }
        let mut output = String::with_capacity(text.len());
        let mut offset = 0usize;
        'outer: while offset < text.len() {
            let rest = &text[offset..];
            for secret in &self.secrets {
                if rest.starts_with(secret) {
                    output.push_str(REDACTED);
                    offset += secret.len();
                    continue 'outer;
                }
            }
            let ch = rest.chars().next().expect("offset is on a char boundary");
            output.push(ch);
            offset += ch.len_utf8();
        }
        output
    }
}

/// Strip ANSI escape sequences and non-whitespace control characters.
pub fn sanitize_terminal(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\u{07}' {
                            break;
                        }
                        if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        match ch {
            '\n' | '\t' => output.push(ch),
            '\r' => {}
            c if c.is_control() => {}
            c => output.push(c),
        }
    }
    output
}

fn is_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn redact_token_patterns(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let boundary = index == 0 || !is_token_char(bytes[index - 1]);
        if boundary && let Some((prefix, min_tail)) = matching_token_prefix(&text[index..]) {
            let mut end = index + prefix.len();
            while end < bytes.len() && is_token_char(bytes[end]) {
                end += 1;
            }
            if end - (index + prefix.len()) >= min_tail {
                output.push_str(REDACTED);
                index = end;
                continue;
            }
        }
        if boundary {
            let rest = &text[index..];
            let lower = rest.to_ascii_lowercase();
            if lower.starts_with("bearer ") {
                let token_start = index + "bearer ".len();
                let mut end = token_start;
                let b = text.as_bytes();
                while end < b.len()
                    && !b[end].is_ascii_whitespace()
                    && !matches!(b[end], b'"' | b'\'' | b',' | b';' | b')' | b']')
                {
                    end += 1;
                }
                if end - token_start >= 4 {
                    output.push_str(&text[index..token_start]);
                    output.push_str(REDACTED);
                    index = end;
                    continue;
                }
            }
        }
        let ch = text[index..]
            .chars()
            .next()
            .expect("index is on a char boundary");
        output.push(ch);
        index += ch.len_utf8();
    }
    output
}

fn matching_token_prefix(rest: &str) -> Option<(&'static str, usize)> {
    const PREFIXES: &[(&str, usize)] = &[
        ("sk-ant-", 8),
        ("sk-", 8),
        ("github_pat_", 16),
        ("ghp_", 8),
        ("gho_", 8),
        ("ghu_", 8),
        ("ghs_", 8),
        ("ghr_", 8),
        ("xoxb-", 8),
        ("xoxp-", 8),
        ("xoxa-", 8),
        ("xoxr-", 8),
        ("xoxs-", 8),
        ("AKIA", 16),
    ];
    PREFIXES
        .iter()
        .find(|(prefix, _)| rest.starts_with(prefix))
        .map(|(prefix, min_tail)| (*prefix, *min_tail))
}

fn redact_secret_assignments(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'=' && index > 0 && is_token_char(bytes[index - 1]) {
            let mut key_start = index;
            while key_start > 0 && is_token_char(bytes[key_start - 1]) {
                key_start -= 1;
            }
            let key = &text[key_start..index];
            if is_secret_key(key) {
                // The key and `=` have already been copied into `output`
                // because we only discover the assignment at `=`.
                let mut value_end = index + 1;
                while value_end < bytes.len()
                    && !bytes[value_end].is_ascii_whitespace()
                    && !matches!(bytes[value_end], b',' | b';' | b')' | b']' | b'"' | b'\'')
                {
                    value_end += 1;
                }
                let value = &text[index + 1..value_end];
                if value.len() >= 4 && value != REDACTED {
                    output.push('=');
                    output.push_str(REDACTED);
                    index = value_end;
                    continue;
                }
            }
            output.push('=');
            index += 1;
            continue;
        }
        let ch = text[index..]
            .chars()
            .next()
            .expect("index is on a char boundary");
        output.push(ch);
        index += ch.len_utf8();
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn known_secrets_and_token_patterns_are_redacted() {
        let env = BTreeMap::from([
            (
                "ANTHROPIC_API_KEY".to_owned(),
                "secret-value-1234".to_owned(),
            ),
            ("PATH".to_owned(), "/usr/bin".to_owned()),
        ]);
        let redactor = Redactor::from_env(&env);
        let redacted = redactor.redact(
            "key secret-value-1234 token sk-ant-abcdef123456 ghp_abcdefghijk Bearer abcdef123",
        );
        assert!(!redacted.contains("secret-value-1234"));
        assert!(!redacted.contains("sk-ant-abcdef123456"));
        assert!(!redacted.contains("ghp_abcdefghijk"));
        assert!(!redacted.contains("abcdef123"));
        assert_eq!(redacted.matches(REDACTED).count(), 4);
    }

    #[test]
    fn assignment_and_preview_handling() {
        let redactor = Redactor::default();
        assert_eq!(
            redactor.redact("API_KEY=abcd1234 ok"),
            "API_KEY=[REDACTED] ok"
        );
        assert_eq!(
            sanitize_terminal("\u{1b}[31mred\u{1b}[0m\r\nnext\u{7}"),
            "red\nnext"
        );
        assert_eq!(redactor.preview("abcdefghij", 4), "abcd[truncated]");
        let value = redactor.redact_json(&serde_json::json!({
            "text": "sk-abcdefghij", "n": 1
        }));
        assert_eq!(value["text"], "[REDACTED]");
        assert_eq!(value["n"], 1);
    }

    #[test]
    fn explicit_secrets_and_short_values() {
        let mut redactor =
            Redactor::from_secrets(vec!["tiny".to_owned(), "long-secret".to_owned()]);
        redactor.add_secret("another-secret");
        lowercase_check(&redactor);
        assert_eq!(
            redactor.redact("long-secret and another-secret"),
            "[REDACTED] and [REDACTED]"
        );
    }

    fn lowercase_check(redactor: &Redactor) {
        // Short values below the minimum length are never treated as secrets.
        assert_eq!(redactor.redact("tiny"), "tiny");
    }
}
