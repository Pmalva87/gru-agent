use jsonschema::Validator;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// Cache entry format version.
const CACHE_VERSION: u32 = 1;

/// Content-addressed attempt cache rooted in one directory.
///
/// Entries are immutable files named `<key>.json`, written via a temporary
/// file and atomic rename. Only successful outputs that validate against the
/// task's output schema can be stored and returned.
#[derive(Debug, Clone)]
pub struct AttemptCache {
    dir: std::path::PathBuf,
}

/// A successful, schema-valid attempt returned from the cache.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedAttempt {
    /// Validated structured output.
    pub output: Value,
    /// Cost originally reported when the attempt was stored.
    pub original_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CacheEntry {
    version: u32,
    key: String,
    output: Value,
    original_cost_usd: f64,
    checksum: String,
}

/// Errors from cache key derivation, storage or lookup.
#[derive(Debug, Error)]
pub enum CacheError {
    /// Filesystem operation failed.
    #[error("cache I/O error at {path}: {source}")]
    Io {
        /// Path involved in the failed operation.
        path: std::path::PathBuf,
        /// Underlying operating-system error.
        #[source]
        source: std::io::Error,
    },
    /// Cache entry JSON could not be encoded or decoded.
    #[error("cache JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Attempt key is not a 64-character lowercase hexadecimal digest.
    #[error("invalid cache key `{0}` (expected 64 lowercase hex characters)")]
    InvalidKey(String),
    /// Output schema could not be compiled.
    #[error("invalid output schema: {0}")]
    InvalidSchema(String),
    /// Output did not validate against the output schema or cost was invalid.
    #[error("refusing to cache invalid attempt: {0}")]
    InvalidAttempt(String),
    /// An existing cache file is corrupt, tampered with or no longer valid.
    #[error("corrupt cache entry at {path}: {message}")]
    CorruptEntry {
        /// Cache file path.
        path: std::path::PathBuf,
        /// Why the entry was rejected.
        message: String,
    },
}

impl AttemptCache {
    /// Create a cache handle for a directory. The directory is created lazily.
    pub fn new(dir: impl Into<std::path::PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Directory containing cache entries.
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// Path of one cache entry after validating the key.
    pub fn entry_path(&self, key: &str) -> Result<std::path::PathBuf, CacheError> {
        validate_key(key)?;
        Ok(self.dir.join(format!("{key}.json")))
    }

    /// Look up a cached attempt and re-validate it against `output_schema`.
    ///
    /// Returns `Ok(None)` only when no entry exists. Corrupt, tampered or
    /// schema-invalid entries are reported as errors and never returned.
    pub fn lookup(
        &self,
        key: &str,
        output_schema: &Value,
    ) -> Result<Option<CachedAttempt>, CacheError> {
        let path = self.entry_path(key)?;
        let validator = compile_schema(output_schema)?;
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(CacheError::Io { path, source }),
        };
        let entry: CacheEntry =
            serde_json::from_slice(&bytes).map_err(|error| CacheError::CorruptEntry {
                path: path.clone(),
                message: format!("invalid JSON: {error}"),
            })?;
        if entry.version != CACHE_VERSION {
            return Err(CacheError::CorruptEntry {
                path,
                message: format!(
                    "unsupported cache version {} (expected {CACHE_VERSION})",
                    entry.version
                ),
            });
        }
        if entry.key != key {
            return Err(CacheError::CorruptEntry {
                path,
                message: format!("entry key `{}` does not match `{key}`", entry.key),
            });
        }
        if !entry.original_cost_usd.is_finite() || entry.original_cost_usd < 0.0 {
            return Err(CacheError::CorruptEntry {
                path,
                message: "originalCostUsd must be finite and non-negative".to_owned(),
            });
        }
        let expected = entry_checksum(key, &entry.output, entry.original_cost_usd)?;
        if entry.checksum != expected {
            return Err(CacheError::CorruptEntry {
                path,
                message: "checksum mismatch".to_owned(),
            });
        }
        let errors = validate_output(&validator, &entry.output);
        if !errors.is_empty() {
            return Err(CacheError::CorruptEntry {
                path,
                message: format!(
                    "cached output no longer matches the output schema: {}",
                    errors.join("; ")
                ),
            });
        }
        Ok(Some(CachedAttempt {
            output: entry.output,
            original_cost_usd: entry.original_cost_usd,
        }))
    }

    /// Store a successful, schema-valid output.
    ///
    /// Returns `Ok(true)` when a new immutable entry was written and
    /// `Ok(false)` when an entry already existed for the key. Invalid outputs
    /// and invalid costs are rejected before anything is written.
    pub fn store(
        &self,
        key: &str,
        output: &Value,
        output_schema: &Value,
        original_cost_usd: f64,
    ) -> Result<bool, CacheError> {
        validate_key(key)?;
        let validator = compile_schema(output_schema)?;
        if !original_cost_usd.is_finite() || original_cost_usd < 0.0 {
            return Err(CacheError::InvalidAttempt(
                "originalCostUsd must be finite and non-negative".to_owned(),
            ));
        }
        let errors = validate_output(&validator, output);
        if !errors.is_empty() {
            return Err(CacheError::InvalidAttempt(format!(
                "output failed schema validation: {}",
                errors.join("; ")
            )));
        }

        let path = self.entry_path(key)?;
        if path.exists() {
            return Ok(false);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.dir)
                .map_err(|source| CacheError::Io {
                    path: self.dir.clone(),
                    source,
                })?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(&self.dir).map_err(|source| CacheError::Io {
                path: self.dir.clone(),
                source,
            })?;
        }

        let entry = CacheEntry {
            version: CACHE_VERSION,
            key: key.to_owned(),
            output: output.clone(),
            original_cost_usd,
            checksum: entry_checksum(key, output, original_cost_usd)?,
        };
        let mut bytes = serde_json::to_vec(&entry)?;
        bytes.push(b'\n');

        let temp_path = self.dir.join(format!(
            ".tmp-{key}-{}-{}",
            std::process::id(),
            next_temp_id()
        ));
        let write_result = (|| -> Result<(), CacheError> {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temp_path).map_err(|source| CacheError::Io {
                path: temp_path.clone(),
                source,
            })?;
            use std::io::Write;
            file.write_all(&bytes).map_err(|source| CacheError::Io {
                path: temp_path.clone(),
                source,
            })?;
            file.flush().map_err(|source| CacheError::Io {
                path: temp_path.clone(),
                source,
            })?;
            file.sync_all().map_err(|source| CacheError::Io {
                path: temp_path.clone(),
                source,
            })?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&temp_path);
            return Err(error);
        }

        if let Err(source) = std::fs::rename(&temp_path, &path) {
            // A concurrent writer may have won the race. On Windows rename
            // cannot overwrite, so treat an existing destination as a no-op.
            let _ = std::fs::remove_file(&temp_path);
            if path.exists() {
                return Ok(false);
            }
            return Err(CacheError::Io { path, source });
        }
        Ok(true)
    }
}

/// Derive the deterministic content-addressed attempt cache key.
///
/// The key is the SHA-256 of the canonical JSON array containing the cache
/// domain tag, canonical spec content, resolved inputs, backend name, backend
/// version, flags digest and pinned base commit. Changing any input changes
/// the key.
pub fn attempt_cache_key(
    spec: &Value,
    resolved_inputs: &Value,
    backend: &str,
    backend_version: &str,
    flags_digest: &str,
    base_commit: &str,
) -> String {
    let material = serde_json::json!([
        "gru/attempt-cache/v1",
        spec,
        resolved_inputs,
        backend,
        backend_version,
        flags_digest,
        base_commit
    ]);
    sha256_hex(canonical_json(&material).as_bytes())
}

/// True when `key` is exactly 64 lowercase hexadecimal characters.
pub fn is_valid_cache_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_key(key: &str) -> Result<(), CacheError> {
    if is_valid_cache_key(key) {
        Ok(())
    } else {
        Err(CacheError::InvalidKey(key.to_owned()))
    }
}

fn compile_schema(schema: &Value) -> Result<Validator, CacheError> {
    jsonschema::validator_for(schema).map_err(|error| CacheError::InvalidSchema(error.to_string()))
}

fn validate_output(validator: &Validator, output: &Value) -> Vec<String> {
    let mut errors = validator
        .iter_errors(output)
        .map(|error| {
            let pointer = error.instance_path().to_string();
            let location = if pointer.is_empty() {
                "$".to_owned()
            } else {
                format!("${pointer}")
            };
            format!("{location}: {error}")
        })
        .collect::<Vec<_>>();
    errors.sort();
    errors
}

fn entry_checksum(key: &str, output: &Value, original_cost_usd: f64) -> Result<String, CacheError> {
    if !original_cost_usd.is_finite() || original_cost_usd < 0.0 {
        return Err(CacheError::InvalidAttempt(
            "originalCostUsd must be finite and non-negative".to_owned(),
        ));
    }
    let material = serde_json::json!(["gru/cache-entry/v1", key, output, original_cost_usd]);
    Ok(sha256_hex(canonical_json(&material).as_bytes()))
}

fn next_temp_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

use crate::journal::{canonical_json, sha256_hex};
