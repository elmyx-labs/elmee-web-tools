use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_TTL_SECS: u64 = 15 * 60;
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Serialize, Deserialize)]
struct CacheEntry<T> {
    stored_at: u64,
    ttl_secs: u64,
    value: T,
}

pub fn cache_dir(namespace: &str) -> PathBuf {
    let base = std::env::var_os("WEB_TOOLS_CACHE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .map(|p| p.join("web-tools"))
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|p| p.join(".cache").join("web-tools"))
        })
        .unwrap_or_else(|| {
            let user = std::env::var("USER")
                .or_else(|_| std::env::var("LOGNAME"))
                .unwrap_or_else(|_| format!("pid-{}", std::process::id()));
            std::env::temp_dir().join(format!("web-tools-cache-{user}"))
        });
    base.join(namespace)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn key_path(namespace: &str, key: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let hex = format!("{:x}", hasher.finalize());
    cache_dir(namespace).join(format!("{hex}.json"))
}

pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub fn get<T: for<'de> Deserialize<'de>>(namespace: &str, key: &str) -> Option<T> {
    let (val, stale) = get_with_stale(namespace, key, Duration::ZERO)?;
    if stale { None } else { Some(val) }
}

/// Returns `(value, is_stale)`. If `age <= ttl`, returns `(val, false)`.
/// If `ttl < age <= ttl + max_stale`, returns `(val, true)` so callers can use stale-if-error.
pub fn get_with_stale<T: for<'de> Deserialize<'de>>(
    namespace: &str,
    key: &str,
    max_stale: Duration,
) -> Option<(T, bool)> {
    let path = key_path(namespace, key);
    if fs::symlink_metadata(&path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return None;
    }
    let raw = fs::read_to_string(&path).ok()?;
    let entry: CacheEntry<T> = serde_json::from_str(&raw).ok()?;
    let age = now_secs().saturating_sub(entry.stored_at);
    if age <= entry.ttl_secs {
        return Some((entry.value, false));
    }
    if !max_stale.is_zero() && age <= entry.ttl_secs.saturating_add(max_stale.as_secs()) {
        return Some((entry.value, true));
    }
    let _ = fs::remove_file(&path);
    None
}

pub fn put<T: Serialize>(namespace: &str, key: &str, value: &T, ttl: Option<Duration>) {
    let dir = cache_dir(namespace);
    if ensure_private_dir(&dir).is_err() {
        return;
    }
    let path = key_path(namespace, key);
    let entry = CacheEntry {
        stored_at: now_secs(),
        ttl_secs: ttl.map(|d| d.as_secs()).unwrap_or(DEFAULT_TTL_SECS),
        value,
    };
    let Ok(json) = serde_json::to_vec(&entry) else {
        return;
    };
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    if write_private_file(&tmp, &json).is_ok() {
        let _ = fs::rename(&tmp, &path);
    } else {
        let _ = fs::remove_file(&tmp);
    }
    prune_if_large(&dir, 200);
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
    }
}

fn prune_if_large(dir: &Path, max_files: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                return None;
            }
            let mtime = e.metadata().ok()?.modified().ok()?;
            Some((mtime, p))
        })
        .collect();
    if files.len() <= max_files {
        return;
    }
    files.sort_by_key(|(t, _)| *t);
    let drop_count = files.len().saturating_sub(max_files / 2);
    for (_, p) in files.into_iter().take(drop_count) {
        let _ = fs::remove_file(p);
    }
}
