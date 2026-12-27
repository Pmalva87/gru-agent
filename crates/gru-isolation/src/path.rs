//! Canonical path containment checks used by the policy tier.

use std::path::{Component, Path, PathBuf};

use crate::error::IsolationError;

/// Normalize a path string for comparison.
///
/// On Windows this strips verbatim prefixes, converts separators to `\` and
/// folds ASCII/Unicode case. On Unix it preserves case while collapsing
/// redundant separators and `.` components.
pub fn normalize_for_compare(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let (prefix, rest) = split_prefix(&raw);
    let mut segments: Vec<&str> = Vec::new();
    for segment in rest.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.last().is_some_and(|last| *last != "..") {
                    segments.pop();
                } else {
                    segments.push("..");
                }
            }
            other => segments.push(other),
        }
    }
    let mut normalized = format!("{prefix}{}", segments.join("/"));
    if normalized.is_empty() && raw.starts_with('/') {
        normalized.push('/');
    }
    if is_windows() {
        normalized = normalized.to_lowercase();
    }
    normalized
}

/// Split a slash-separated path into a root prefix (`/` or `C:/`) and the
/// remaining relative text.
fn split_prefix(raw: &str) -> (&str, &str) {
    if raw.starts_with('/') {
        return ("/", raw.trim_start_matches('/'));
    }
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let end = if bytes.get(2) == Some(&b'/') { 3 } else { 2 };
        return (&raw[..end], &raw[end..]);
    }
    ("", raw)
}

fn is_windows() -> bool {
    cfg!(windows)
}

fn strip_verbatim(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if let Some(rest) = text.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else if let Some(rest) = text.strip_prefix("//?/") {
        rest.to_owned()
    } else {
        text
    }
}

/// Compare two paths for containment using platform-aware normalization.
pub fn path_is_within(root: &Path, candidate: &Path) -> bool {
    let root = normalize_for_compare(&PathBuf::from(strip_verbatim(root)));
    let candidate = normalize_for_compare(&PathBuf::from(strip_verbatim(candidate)));
    if root.is_empty() {
        return candidate.is_empty();
    }
    if candidate == root {
        return true;
    }
    let root_with_sep = if root.ends_with('/') {
        root
    } else {
        format!("{root}/")
    };
    candidate.starts_with(&root_with_sep)
}

/// Resolve a candidate path even when it does not exist yet, then require it
/// to be inside `root`.
///
/// Existing symlinks and junctions are resolved with `canonicalize`; missing
/// trailing components are appended only when they are plain names. A `..`
/// remaining in a non-existent tail is rejected rather than guessed.
pub fn ensure_within(root: &Path, candidate: &Path) -> Result<PathBuf, IsolationError> {
    let canonical_root = std::fs::canonicalize(root).map_err(|source| IsolationError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        canonical_root.join(candidate)
    };
    let resolved = resolve_lenient(&joined, &canonical_root, candidate)?;
    if path_is_within(&canonical_root, &resolved) {
        Ok(resolved)
    } else {
        Err(IsolationError::PathOutsideRoot {
            root: canonical_root,
            candidate: candidate.to_path_buf(),
        })
    }
}

fn resolve_lenient(path: &Path, root: &Path, original: &Path) -> Result<PathBuf, IsolationError> {
    if path.exists() {
        return std::fs::canonicalize(path).map_err(|source| IsolationError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path.to_path_buf();
    while let Some(name) = cursor.file_name() {
        tail.push(name.to_os_string());
        if !cursor.pop() {
            break;
        }
        if cursor.exists() {
            let mut resolved =
                std::fs::canonicalize(&cursor).map_err(|source| IsolationError::Io {
                    path: cursor.clone(),
                    source,
                })?;
            for part in tail.iter().rev() {
                if part == ".." || part == "." {
                    return Err(IsolationError::PathOutsideRoot {
                        root: root.to_path_buf(),
                        candidate: original.to_path_buf(),
                    });
                }
                resolved.push(part);
            }
            // Reject unusual raw tail components such as embedded separators
            // that could not occur in one OsString, but check each component
            // for safety.
            for part in tail.iter().rev() {
                let path = Path::new(part);
                for component in path.components() {
                    if !matches!(component, Component::Normal(_)) {
                        return Err(IsolationError::PathOutsideRoot {
                            root: root.to_path_buf(),
                            candidate: original.to_path_buf(),
                        });
                    }
                }
            }
            return Ok(resolved);
        }
    }
    Err(IsolationError::PathOutsideRoot {
        root: root.to_path_buf(),
        candidate: original.to_path_buf(),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "gru-isolation-path-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn containment_accepts_inside_and_rejects_outside_paths() {
        let root = temp_dir("root");
        let workspace = root.join("worktree");
        std::fs::create_dir_all(&workspace).unwrap();
        assert!(path_is_within(&workspace, &workspace.join("src/lib.rs")));
        assert!(!path_is_within(&workspace, &root.join("other")));
        assert!(ensure_within(&workspace, Path::new(".git/HEAD")).is_ok());
        assert!(ensure_within(&workspace, Path::new("../escape.txt")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_rejected() {
        use std::os::unix::fs::symlink;
        let root = temp_dir("symlink");
        let workspace = root.join("worktree");
        let outside = root.join("outside");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(&outside, workspace.join("link")).unwrap();
        let error = ensure_within(&workspace, &workspace.join("link/secret.txt")).unwrap_err();
        assert!(matches!(error, IsolationError::PathOutsideRoot { .. }));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn normalize_collapses_dots_and_redundant_separators() {
        assert_eq!(normalize_for_compare(Path::new("/a/b/../c/./d")), "/a/c/d");
        assert_eq!(normalize_for_compare(Path::new("C:\\Repo\\Src")), {
            if cfg!(windows) {
                "c:/repo/src".to_owned()
            } else {
                "C:/Repo/Src".to_owned()
            }
        });
    }
}
