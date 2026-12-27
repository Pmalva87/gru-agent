//! Tool permission policy: task allow/deny patterns plus restrictive defaults.

use std::collections::BTreeSet;

/// Tools always denied unless a future ADR explicitly changes the policy.
pub const DEFAULT_DENIED_TOOLS: &[&str] = &["WebFetch", "WebSearch"];

/// Effective tool permission patterns for one task.
///
/// Deny entries always win. An empty allow list means deny-by-default rather
/// than blanket approval. Network tools are denied by default in the policy
/// tier.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolPolicy {
    allow: Vec<String>,
    deny: Vec<String>,
}

impl ToolPolicy {
    /// Construct a policy from task-declared allow and deny patterns.
    pub fn new(
        allow: impl IntoIterator<Item = String>,
        deny: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            allow: allow.into_iter().collect(),
            deny: deny.into_iter().collect(),
        }
    }

    /// Task-declared allow patterns, including ones shadowed by deny rules.
    pub fn declared_allow(&self) -> &[String] {
        &self.allow
    }

    /// Task-declared deny patterns.
    pub fn declared_deny(&self) -> &[String] {
        &self.deny
    }

    /// All effective deny patterns (task denies plus default network denies),
    /// sorted and deduplicated.
    pub fn effective_denied(&self) -> Vec<String> {
        let mut denied: BTreeSet<String> = self.deny.iter().cloned().collect();
        for default in DEFAULT_DENIED_TOOLS {
            denied.insert((*default).to_owned());
        }
        denied.into_iter().collect()
    }

    /// Effective allow patterns that are not wholly shadowed by a blanket deny.
    pub fn effective_allowed(&self) -> Vec<String> {
        let denied = self.effective_denied();
        let mut allowed = Vec::new();
        for pattern in &self.allow {
            let shadowed = denied
                .iter()
                .any(|deny| deny == pattern || (is_blanket_deny(deny) && same_tool(deny, pattern)));
            if !shadowed && !allowed.contains(pattern) {
                allowed.push(pattern.clone());
            }
        }
        allowed
    }

    /// True when a tool call string (for example `Bash(cargo test)`) is denied.
    pub fn is_denied_call(&self, call: &str) -> bool {
        let call = parse_call(call);
        self.effective_denied()
            .iter()
            .any(|pattern| pattern_matches(pattern, &call))
    }

    /// True when a tool call string is allowed by an allow pattern and not
    /// denied.
    pub fn is_allowed_call(&self, call: &str) -> bool {
        if self.is_denied_call(call) {
            return false;
        }
        let call = parse_call(call);
        self.allow
            .iter()
            .any(|pattern| pattern_matches(pattern, &call))
    }
}

fn is_blanket_deny(pattern: &str) -> bool {
    !pattern.contains('(')
}

fn same_tool(first: &str, second: &str) -> bool {
    tool_name(first).eq_ignore_ascii_case(tool_name(second))
}

fn tool_name(pattern: &str) -> &str {
    pattern.trim().split('(').next().unwrap_or("").trim()
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedCall {
    name: String,
    args: Option<String>,
}

fn parse_call(call: &str) -> ParsedCall {
    let trimmed = call.trim();
    match trimmed
        .strip_suffix(')')
        .and_then(|inner| inner.split_once('('))
    {
        Some((name, args)) => ParsedCall {
            name: name.trim().to_owned(),
            args: Some(args.to_owned()),
        },
        None => ParsedCall {
            name: trimmed.to_owned(),
            args: None,
        },
    }
}

fn pattern_matches(pattern: &str, call: &ParsedCall) -> bool {
    let parsed = parse_call(pattern);
    if parsed.name != call.name {
        return false;
    }
    match parsed.args {
        None => true,
        Some(pattern_args) => call
            .args
            .as_deref()
            .is_some_and(|args| glob_matches(&pattern_args, args)),
    }
}

/// Match a simple glob supporting `*` and `?` against a tool argument string.
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut matched) = (None, 0usize);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            matched = t;
            p += 1;
        } else if let Some(star_index) = star {
            p = star_index + 1;
            matched += 1;
            t = matched;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_wins_and_network_tools_are_denied_by_default() {
        let policy = ToolPolicy::new(
            [
                "Read".to_owned(),
                "Bash(cargo *)".to_owned(),
                "WebFetch".to_owned(),
            ],
            ["Bash(rm *)".to_owned()],
        );
        assert!(policy.is_allowed_call("Read"));
        assert!(policy.is_allowed_call("Bash(cargo test)"));
        assert!(!policy.is_allowed_call("Bash(rm -rf /)"));
        assert!(!policy.is_allowed_call("Bash(ls)"));
        assert!(!policy.is_allowed_call("WebFetch"));
        assert!(!policy.is_allowed_call("WebSearch(url)"));
        assert!(policy.is_denied_call("WebFetch"));
        let allowed = policy.effective_allowed();
        assert!(allowed.contains(&"Read".to_owned()));
        assert!(!allowed.contains(&"WebFetch".to_owned()));
        let denied = policy.effective_denied();
        assert!(denied.contains(&"WebFetch".to_owned()));
        assert!(denied.contains(&"WebSearch".to_owned()));
        assert!(denied.contains(&"Bash(rm *)".to_owned()));
    }

    #[test]
    fn empty_allow_is_restrictive_and_globs_work() {
        let policy = ToolPolicy::default();
        assert!(!policy.is_allowed_call("Read"));
        assert!(glob_matches("cargo *", "cargo test --all"));
        assert!(glob_matches("a?c", "abc"));
        assert!(!glob_matches("a?c", "ac"));
        assert!(glob_matches("*", "anything"));
        assert_eq!(policy.declared_allow(), &[] as &[String]);
        assert_eq!(policy.declared_deny(), &[] as &[String]);
    }
}
