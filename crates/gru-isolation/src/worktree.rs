//! Git worktree lifecycle for per-task workspaces pinned to a base commit.
//!
//! Every task step receives one worktree on a fresh branch created from the
//! run's pinned base commit. Engine-driven git commands use explicit argv (no
//! shell), disable hooks with a private empty hooks directory and force
//! `core.autocrlf=false` for deterministic checkouts. Resume reuses an
//! existing worktree only when it is on the expected branch and contains the
//! pinned base commit; otherwise the conflict is reported. Uncommitted edits
//! are deliberately preserved across resume/retry so an in-flight task can
//! continue from where it stopped.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::error::IsolationError;
use crate::redact::sanitize_terminal;

/// Options for locating and creating one task worktree.
#[derive(Debug, Clone)]
pub struct WorktreeManager {
    repo_root: PathBuf,
    hooks_dir: PathBuf,
    git_program: PathBuf,
}

impl WorktreeManager {
    /// Discover the repository root for `repo` and prepare an empty hooks
    /// directory. No repository configuration is written.
    pub fn new(repo: &Path, hooks_dir: &Path) -> Result<Self, IsolationError> {
        if !repo.exists() {
            return Err(IsolationError::Io {
                path: repo.to_path_buf(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "repository path does not exist",
                ),
            });
        }
        let manager = Self {
            repo_root: repo.to_path_buf(),
            hooks_dir: hooks_dir.to_path_buf(),
            git_program: PathBuf::from("git"),
        };
        let output = manager.try_git(Some(repo), &["rev-parse", "--show-toplevel"])?;
        if !output.status.success() {
            return Err(IsolationError::NotGitRepository {
                path: repo.to_path_buf(),
            });
        }
        let root = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if root.is_empty() {
            return Err(IsolationError::NotGitRepository {
                path: repo.to_path_buf(),
            });
        }
        let root = std::fs::canonicalize(&root).map_err(|source| IsolationError::Io {
            path: PathBuf::from(&root),
            source,
        })?;
        std::fs::create_dir_all(hooks_dir).map_err(|source| IsolationError::Io {
            path: hooks_dir.to_path_buf(),
            source,
        })?;
        Ok(Self {
            repo_root: root,
            hooks_dir: hooks_dir.to_path_buf(),
            git_program: manager.git_program,
        })
    }

    /// Construct with an explicit git program path while keeping `repo` as
    /// the repository directory (useful for installations where `git` is not
    /// on PATH and in tests).
    pub fn with_git(repo: &Path, hooks_dir: &Path, git_program: impl Into<PathBuf>) -> Self {
        Self {
            repo_root: repo.to_path_buf(),
            hooks_dir: hooks_dir.to_path_buf(),
            git_program: git_program.into(),
        }
    }

    /// Canonical repository root discovered at construction.
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// Empty hooks directory passed as `core.hooksPath` to engine git calls.
    pub fn hooks_dir(&self) -> &Path {
        &self.hooks_dir
    }

    /// Resolve `base` to a full commit SHA, rejecting invalid revisions.
    pub fn resolve_base(&self, base: &str) -> Result<String, IsolationError> {
        let trimmed = base.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            return Err(IsolationError::InvalidBaseCommit {
                base: base.to_owned(),
                message: "base revision must not be empty or start with `-`".to_owned(),
            });
        }
        let revision = format!("{trimmed}^{{commit}}");
        let result = self.try_git(
            None,
            &["rev-parse", "--verify", "--end-of-options", &revision],
        );
        match result {
            Ok(output) if output.status.success() => {
                let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    Ok(sha)
                } else {
                    Err(IsolationError::InvalidBaseCommit {
                        base: base.to_owned(),
                        message: format!("git returned an unexpected object id `{sha}`"),
                    })
                }
            }
            Ok(output) => Err(IsolationError::InvalidBaseCommit {
                base: base.to_owned(),
                message: sanitize_terminal(&String::from_utf8_lossy(&output.stderr))
                    .trim()
                    .to_owned(),
            }),
            Err(error) => Err(error),
        }
    }

    /// Fail if the main working tree has staged, unstaged or untracked changes.
    pub fn ensure_clean(&self) -> Result<(), IsolationError> {
        let output = self.run_git(
            None,
            &["status", "--porcelain=v1", "--untracked-files=normal"],
        )?;
        let text = String::from_utf8_lossy(&output.stdout);
        if text.trim().is_empty() {
            return Ok(());
        }
        let details: String = text.chars().take(500).collect();
        Err(IsolationError::DirtyWorktree {
            path: self.repo_root.clone(),
            details: sanitize_terminal(&details),
        })
    }

    /// Branch name used for one run/step pair.
    pub fn branch_name(run_id: &str, step_id: &str) -> Result<String, IsolationError> {
        validate_component("run id", run_id)?;
        validate_component("step id", step_id)?;
        Ok(format!("gru/{run_id}/{step_id}"))
    }

    /// Create a fresh worktree or reuse an existing compatible one on resume.
    pub fn create_or_reuse(
        &self,
        run_id: &str,
        step_id: &str,
        base_commit: &str,
        worktree_path: &Path,
    ) -> Result<Worktree, IsolationError> {
        let branch = Self::branch_name(run_id, step_id)?;
        validate_component("base commit", base_commit)?;
        if worktree_path.exists() {
            return self.verify_existing(worktree_path, branch, base_commit);
        }
        if let Some(parent) = worktree_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| IsolationError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let path_text = path_arg(worktree_path);
        let result = self.try_git(
            None,
            &["worktree", "add", "-b", &branch, &path_text, base_commit],
        )?;
        if !result.status.success() {
            return Err(IsolationError::Git {
                command: format!("worktree add -b {branch} <path> {base_commit}"),
                code: result.status.code(),
                stderr: sanitize_terminal(&String::from_utf8_lossy(&result.stderr))
                    .trim()
                    .to_owned(),
            });
        }
        let canonical =
            std::fs::canonicalize(worktree_path).map_err(|source| IsolationError::Io {
                path: worktree_path.to_path_buf(),
                source,
            })?;
        Ok(Worktree {
            repo_root: self.repo_root.clone(),
            path: canonical,
            branch,
            base_commit: base_commit.to_owned(),
        })
    }

    fn verify_existing(
        &self,
        worktree_path: &Path,
        branch: String,
        base_commit: &str,
    ) -> Result<Worktree, IsolationError> {
        let canonical =
            std::fs::canonicalize(worktree_path).map_err(|source| IsolationError::Io {
                path: worktree_path.to_path_buf(),
                source,
            })?;
        let top = self
            .try_git(Some(&canonical), &["rev-parse", "--show-toplevel"])
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default();
        let top_matches = std::fs::canonicalize(&top)
            .map(|resolved| resolved == canonical)
            .unwrap_or(false);
        if !top_matches {
            return Err(IsolationError::WorktreeConflict {
                path: canonical,
                message: "path is not a git worktree root".to_owned(),
            });
        }
        let current = self
            .try_git(Some(&canonical), &["symbolic-ref", "--short", "HEAD"])
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default();
        if current != branch {
            return Err(IsolationError::WorktreeConflict {
                path: canonical,
                message: format!("existing checkout is on branch `{current}`, expected `{branch}`"),
            });
        }
        let ancestor = self
            .try_git(
                Some(&canonical),
                &["merge-base", "--is-ancestor", base_commit, "HEAD"],
            )
            .ok()
            .is_some_and(|output| output.status.success());
        if !ancestor {
            return Err(IsolationError::WorktreeConflict {
                path: canonical,
                message: format!(
                    "existing checkout does not contain pinned base commit `{base_commit}`"
                ),
            });
        }
        Ok(Worktree {
            repo_root: self.repo_root.clone(),
            path: canonical,
            branch,
            base_commit: base_commit.to_owned(),
        })
    }

    /// Remove a worktree checkout. The branch is retained so commits made by
    /// the task remain available for engine-owned merge decisions.
    pub fn remove_worktree(&self, worktree: &Worktree) -> Result<(), IsolationError> {
        let path_text = path_arg(&worktree.path);
        let output = self.try_git(None, &["worktree", "remove", "--force", &path_text])?;
        if output.status.success() {
            Ok(())
        } else {
            Err(IsolationError::Git {
                command: format!("worktree remove --force <{}>", worktree.path.display()),
                code: output.status.code(),
                stderr: sanitize_terminal(&String::from_utf8_lossy(&output.stderr))
                    .trim()
                    .to_owned(),
            })
        }
    }

    /// Run one engine-owned git command in the repository root and return its
    /// captured output, converting a non-zero exit into an error.
    pub fn run_git_checked(
        &self,
        cwd: Option<&Path>,
        args: &[&str],
    ) -> Result<Output, IsolationError> {
        self.run_git(cwd, args)
    }

    fn run_git(&self, cwd: Option<&Path>, args: &[&str]) -> Result<Output, IsolationError> {
        let output = self.try_git(cwd, args)?;
        if output.status.success() {
            Ok(output)
        } else {
            Err(IsolationError::Git {
                command: args.join(" "),
                code: output.status.code(),
                stderr: sanitize_terminal(&String::from_utf8_lossy(&output.stderr))
                    .trim()
                    .to_owned(),
            })
        }
    }

    fn try_git(&self, cwd: Option<&Path>, args: &[&str]) -> Result<Output, IsolationError> {
        let cwd = cwd.unwrap_or(&self.repo_root);
        let hooks = path_arg(&self.hooks_dir);
        let mut command = Command::new(&self.git_program);
        command
            .arg("-C")
            .arg(cwd)
            .arg("-c")
            .arg(format!("core.hooksPath={hooks}"))
            .arg("-c")
            .arg("core.autocrlf=false")
            .arg("-c")
            .arg("core.safecrlf=false")
            .arg("-c")
            .arg("advice.detachedHead=false")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear();
        for key in [
            "PATH",
            "PATHEXT",
            "SYSTEMROOT",
            "SYSTEMDRIVE",
            "WINDIR",
            "COMSPEC",
            "HOME",
            "USERPROFILE",
            "TEMP",
            "TMP",
            "TMPDIR",
            "LANG",
            "LC_ALL",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        command.output().map_err(|source| IsolationError::Io {
            path: self.git_program.clone(),
            source,
        })
    }
}

/// Verified path to one task worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    repo_root: PathBuf,
    path: PathBuf,
    branch: String,
    base_commit: String,
}

impl Worktree {
    /// Main repository root.
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// Canonical worktree path agents run inside.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Branch checked out in the worktree.
    pub fn branch(&self) -> &str {
        &self.branch
    }

    /// Commit the worktree was created from.
    pub fn base_commit(&self) -> &str {
        &self.base_commit
    }
}

fn validate_component(kind: &'static str, value: &str) -> Result<(), IsolationError> {
    let valid = !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('.')
        && !value.contains("..")
        && !value.contains("@{")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if valid {
        Ok(())
    } else {
        Err(IsolationError::InvalidName {
            kind,
            value: value.to_owned(),
        })
    }
}

fn path_arg(path: &Path) -> String {
    path.as_os_str().to_string_lossy().into_owned()
}

/// Convenience helper to resolve a base commit and ensure cleanliness.
pub fn prepare_repository(
    repo: &Path,
    hooks_dir: &Path,
    base: &str,
    allow_dirty: bool,
) -> Result<(WorktreeManager, String), IsolationError> {
    let manager = WorktreeManager::new(repo, hooks_dir)?;
    if !allow_dirty {
        manager.ensure_clean()?;
    }
    let commit = manager.resolve_base(base)?;
    Ok((manager, commit))
}

/// Test whether an existing path is a git worktree root for assertions.
pub fn is_git_worktree_root(path: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(path)
        .arg("rev-parse")
        .arg("--is-inside-work-tree")
        .stdin(Stdio::null())
        .output()
        .map(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "true"
        })
        .unwrap_or(false)
}

impl AsRef<OsStr> for Worktree {
    fn as_ref(&self) -> &OsStr {
        self.path.as_os_str()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "gru-worktree-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn git(cwd: &Path, args: &[&str]) -> Output {
        let output = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn init_repo(root: &Path) -> PathBuf {
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "gru@example.invalid"]);
        git(&repo, &["config", "user.name", "Gru Tests"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "README.md"]);
        git(&repo, &["commit", "-q", "-m", "initial"]);
        repo
    }

    #[test]
    fn worktree_lifecycle_reuse_conflict_and_hooks_disabled() {
        let root = TempRoot::new("lifecycle");
        let repo = init_repo(&root.0);
        let hooks = root.0.join("state").join("hooks");
        let manager = WorktreeManager::new(&repo, &hooks).unwrap();
        assert_eq!(manager.repo_root(), std::fs::canonicalize(&repo).unwrap());
        assert!(hooks.is_dir());

        let base = manager.resolve_base("HEAD").unwrap();
        assert_eq!(base.len(), 40);
        manager.ensure_clean().unwrap();

        // Dirty main checkout is rejected until the policy allows it.
        std::fs::write(repo.join("dirty.txt"), "untracked").unwrap();
        let dirty = manager.ensure_clean().unwrap_err();
        assert!(matches!(dirty, IsolationError::DirtyWorktree { .. }));
        let (_, base_with_dirty) = prepare_repository(&repo, &hooks, "HEAD", true).unwrap();
        assert_eq!(base_with_dirty, base);
        assert!(matches!(
            prepare_repository(&repo, &hooks, "HEAD", false),
            Err(IsolationError::DirtyWorktree { .. })
        ));
        std::fs::remove_file(repo.join("dirty.txt")).unwrap();
        manager.ensure_clean().unwrap();

        let worktree_path = root.0.join("state").join("worktrees").join("step-1");
        let worktree = manager
            .create_or_reuse("run-1", "step-1", &base, &worktree_path)
            .unwrap();
        assert_eq!(worktree.branch(), "gru/run-1/step-1");
        assert_eq!(worktree.base_commit(), base);
        assert_eq!(
            worktree.path(),
            std::fs::canonicalize(&worktree_path).unwrap()
        );
        assert!(is_git_worktree_root(worktree.path()));
        assert!(worktree.path().join("README.md").is_file());

        // Reusing the same branch/path on resume verifies and returns it.
        let reused = manager
            .create_or_reuse("run-1", "step-1", &base, &worktree_path)
            .unwrap();
        assert_eq!(reused, worktree);

        // A plain occupied path conflicts rather than being deleted.
        let occupied = root.0.join("state").join("worktrees").join("plain");
        std::fs::create_dir_all(&occupied).unwrap();
        assert!(matches!(
            manager.create_or_reuse("run-1", "plain", &base, &occupied),
            Err(IsolationError::WorktreeConflict { .. })
        ));

        // The agent checkout is separate from the main working tree.
        std::fs::write(worktree.path().join("new.txt"), "from task\n").unwrap();
        assert!(!repo.join("new.txt").exists());

        // Reuse preserves uncommitted work from an interrupted attempt.
        let dirty_reuse = manager
            .create_or_reuse("run-1", "step-1", &base, &worktree_path)
            .unwrap();
        assert_eq!(dirty_reuse, worktree);
        assert_eq!(
            std::fs::read_to_string(worktree.path().join("new.txt")).unwrap(),
            "from task\n"
        );

        // Failing repo hooks are bypassed by the manager's engine git calls.
        let hook = repo.join(".git").join("hooks").join("pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = std::fs::metadata(&hook).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&hook, permissions).unwrap();
        }
        manager
            .run_git_checked(Some(worktree.path()), &["add", "new.txt"])
            .unwrap();
        manager
            .run_git_checked(
                Some(worktree.path()),
                &["commit", "-q", "-m", "task commit"],
            )
            .unwrap();
        // The branch advanced, but the pinned base remains its ancestor.
        let after = manager
            .create_or_reuse("run-1", "step-1", &base, &worktree_path)
            .unwrap();
        assert_eq!(after.path(), worktree.path());

        // A newer main-branch commit is not an ancestor of the task branch.
        std::fs::write(repo.join("main-only.txt"), "main\n").unwrap();
        manager
            .run_git_checked(None, &["add", "main-only.txt"])
            .unwrap();
        manager
            .run_git_checked(None, &["commit", "-q", "-m", "main advance"])
            .unwrap();
        let other_base_output = manager
            .run_git_checked(None, &["rev-parse", "HEAD"])
            .unwrap();
        let main_head = String::from_utf8_lossy(&other_base_output.stdout)
            .trim()
            .to_owned();
        assert_ne!(main_head, base);
        let bad_base = manager
            .create_or_reuse("run-1", "step-1", &main_head, &worktree_path)
            .unwrap_err();
        assert!(matches!(bad_base, IsolationError::WorktreeConflict { .. }));

        manager.remove_worktree(&worktree).unwrap();
        assert!(!worktree_path.exists());
        let branch = manager
            .run_git_checked(
                None,
                &["rev-parse", "--verify", "refs/heads/gru/run-1/step-1"],
            )
            .unwrap();
        assert!(branch.status.success());
    }

    #[test]
    fn invalid_inputs_and_non_repositories_are_rejected() {
        let root = TempRoot::new("errors");
        let repo = init_repo(&root.0);
        let hooks = root.0.join("state").join("hooks");
        let manager = WorktreeManager::new(&repo, &hooks).unwrap();

        assert!(matches!(
            WorktreeManager::branch_name("../run", "step"),
            Err(IsolationError::InvalidName { .. })
        ));
        assert!(matches!(
            WorktreeManager::branch_name("run", "step/sub"),
            Err(IsolationError::InvalidName { .. })
        ));
        assert_eq!(
            WorktreeManager::branch_name("run-1", "step_2").unwrap(),
            "gru/run-1/step_2"
        );
        assert!(matches!(
            manager.resolve_base(""),
            Err(IsolationError::InvalidBaseCommit { .. })
        ));
        assert!(matches!(
            manager.resolve_base("--all"),
            Err(IsolationError::InvalidBaseCommit { .. })
        ));
        assert!(matches!(
            manager.resolve_base("no-such-revision"),
            Err(IsolationError::InvalidBaseCommit { .. })
        ));

        let plain = root.0.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(matches!(
            WorktreeManager::new(&plain, &hooks),
            Err(IsolationError::NotGitRepository { .. })
        ));
        assert!(matches!(
            WorktreeManager::new(&root.0.join("missing"), &hooks),
            Err(IsolationError::Io { .. })
        ));

        // Explicit git path constructor round-trips a branch check.
        let explicit = WorktreeManager::with_git(&repo, &hooks, "git");
        let base = explicit.resolve_base("HEAD").unwrap();
        assert_eq!(base, manager.resolve_base("HEAD").unwrap());
    }
}
