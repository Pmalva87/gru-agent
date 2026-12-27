//! Strict environment allowlist and scratch-home configuration for task CLIs.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;

/// Environment variables that carry backend credentials and may be passed
/// through to an isolated agent process.
pub const AUTH_ENV_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "OPENCODE_API_KEY",
];

/// Non-secret platform variables needed to locate executables and run on
/// Windows.
pub const PLATFORM_ENV_VARS: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "LANG",
    "LC_ALL",
];

/// Read the current process environment as a lossy UTF-8 map.
pub fn parent_env() -> BTreeMap<String, String> {
    std::env::vars_os()
        .filter_map(|(key, value)| {
            Some((
                key.into_string().ok()?,
                value.to_string_lossy().into_owned(),
            ))
        })
        .collect()
}

/// Build the cleared environment for one isolated task.
///
/// Only the allowlisted platform variables and backend credentials are kept.
/// Scratch home/XDG/Windows profile variables and temp directories all point
/// inside the per-task scratch area, and git/network prompt helpers are
/// disabled.
pub fn build_isolated_env(
    parent: &BTreeMap<String, String>,
    scratch_home: &Path,
    temp_dir: &Path,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for key in PLATFORM_ENV_VARS.iter().chain(AUTH_ENV_VARS.iter()) {
        if let Some(value) = parent.get(*key) {
            env.insert((*key).to_owned(), value.clone());
        }
    }

    let home = scratch_home.to_string_lossy().into_owned();
    let temp = temp_dir.to_string_lossy().into_owned();
    env.insert("HOME".to_owned(), home.clone());
    env.insert("USERPROFILE".to_owned(), home.clone());
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        scratch_home.join(".config").to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_CACHE_HOME".to_owned(),
        scratch_home.join(".cache").to_string_lossy().into_owned(),
    );
    env.insert(
        "XDG_DATA_HOME".to_owned(),
        scratch_home
            .join(".local")
            .join("share")
            .to_string_lossy()
            .into_owned(),
    );
    env.insert(
        "XDG_STATE_HOME".to_owned(),
        scratch_home
            .join(".local")
            .join("state")
            .to_string_lossy()
            .into_owned(),
    );
    env.insert(
        "APPDATA".to_owned(),
        scratch_home
            .join("AppData")
            .join("Roaming")
            .to_string_lossy()
            .into_owned(),
    );
    env.insert(
        "LOCALAPPDATA".to_owned(),
        scratch_home
            .join("AppData")
            .join("Local")
            .to_string_lossy()
            .into_owned(),
    );
    env.insert("TMPDIR".to_owned(), temp.clone());
    env.insert("TEMP".to_owned(), temp.clone());
    env.insert("TMP".to_owned(), temp);
    env.insert(
        "CLAUDE_CONFIG_DIR".to_owned(),
        scratch_home.join(".claude").to_string_lossy().into_owned(),
    );
    env.insert(
        "OPENCODE_CONFIG_DIR".to_owned(),
        scratch_home
            .join(".config")
            .join("opencode")
            .to_string_lossy()
            .into_owned(),
    );
    env.insert("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned());
    env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
    env
}

/// Return a variable's OsString key/value pairs suitable for `Command::envs`.
pub fn env_pairs(env: &BTreeMap<String, String>) -> Vec<(OsString, OsString)> {
    env.iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect()
}

/// True when a variable name looks secret-bearing.
pub fn is_secret_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    AUTH_ENV_VARS.contains(&upper.as_str())
        || upper.contains("TOKEN")
        || upper.contains("SECRET")
        || upper.contains("PASSWORD")
        || upper.contains("PASSWD")
        || upper.contains("API_KEY")
        || upper.contains("ACCESS_KEY")
        || upper.contains("PRIVATE_KEY")
        || upper.contains("CREDENTIAL")
        || upper.contains("AUTH")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn isolated_env_keeps_allowlist_and_redirects_home() {
        let parent = BTreeMap::from([
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), "sk-test".to_owned()),
            ("AWS_SECRET_ACCESS_KEY".to_owned(), "do-not-leak".to_owned()),
            ("GITHUB_TOKEN".to_owned(), "ghp_do_not_leak".to_owned()),
            ("HOME".to_owned(), "/home/alice".to_owned()),
        ]);
        let home = PathBuf::from("/tmp/run/scratch/step/home");
        let temp = PathBuf::from("/tmp/run/scratch/step/tmp");
        let env = build_isolated_env(&parent, &home, &temp);
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
        assert_eq!(
            env.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("sk-test")
        );
        assert!(!env.contains_key("AWS_SECRET_ACCESS_KEY"));
        assert!(!env.contains_key("GITHUB_TOKEN"));
        assert_eq!(
            env.get("HOME").map(String::as_str),
            Some("/tmp/run/scratch/step/home")
        );
        assert_eq!(
            env.get("TMPDIR").map(String::as_str),
            Some("/tmp/run/scratch/step/tmp")
        );
        assert_eq!(
            env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
            Some("0")
        );
        let pairs = env_pairs(&env);
        assert!(pairs.iter().any(|(key, _)| key == "HOME"));
    }

    #[test]
    fn secret_key_detection_matches_common_names() {
        assert!(is_secret_key("ANTHROPIC_API_KEY"));
        assert!(is_secret_key("MY_SECRET"));
        assert!(is_secret_key("github_token"));
        assert!(!is_secret_key("PATH"));
        assert!(!is_secret_key("HOME"));
    }
}
