//! Lightweight cross-process pacing and per-provider 429 cooldown tracker.
//!
//! Stored inside the user's private cache directory (`0700`) with flock coordination so
//! concurrent `web_search` invocations avoid hammering rate-limited providers.

use crate::cache;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_MIN_GAP_MS: u64 = 0;
const MAX_WAIT_MS: u64 = 1_500;
const MAX_COOLDOWN_SECS: u64 = 600;

#[derive(Debug, Default, Serialize, Deserialize)]
struct PaceState {
    #[serde(default)]
    next_ms: u64,
    #[serde(default)]
    cooldowns: HashMap<String, u64>,
}

fn state_file_path() -> PathBuf {
    let dir = std::env::var_os("WEB_TOOLS_PACE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| cache::cache_dir("state"));
    let _ = cache::ensure_private_dir(&dir);
    dir.join("pace.json")
}

fn min_gap_ms() -> u64 {
    if std::env::var("WEB_TOOLS_PACE_DISABLE")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false)
    {
        return 0;
    }
    std::env::var("WEB_TOOLS_MIN_GAP_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|ms| ms.min(5_000))
        .unwrap_or(DEFAULT_MIN_GAP_MS)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn now_secs() -> u64 {
    now_ms() / 1000
}

fn with_state<R>(f: impl FnOnce(&mut PaceState) -> R) -> Option<R> {
    let path = state_file_path();
    // Never follow a pre-planted symlink.
    if fs::symlink_metadata(&path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return None;
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&path).ok()?;
    let locked = file.lock().is_ok();
    let mut raw = String::new();
    let _ = file.read_to_string(&mut raw);
    let mut state: PaceState = serde_json::from_str(&raw).unwrap_or_default();

    let result = f(&mut state);

    // Prune expired cooldowns while writing.
    let now_s = now_secs();
    state.cooldowns.retain(|_, exp| *exp > now_s);

    if let Ok(encoded) = serde_json::to_vec(&state)
        && file.seek(SeekFrom::Start(0)).is_ok()
        && file.set_len(0).is_ok()
    {
        let _ = file.write_all(&encoded);
        let _ = file.flush();
    }
    if locked {
        let _ = file.unlock();
    }
    Some(result)
}

/// Reserves the next request slot across processes (when `WEB_TOOLS_MIN_GAP_MS` > 0).
pub fn reserve_wait_ms() -> u64 {
    let gap = min_gap_ms();
    if gap == 0 {
        return 0;
    }
    let now = now_ms();
    with_state(|state| {
        let wait = state.next_ms.saturating_sub(now).min(MAX_WAIT_MS);
        state.next_ms = now.max(state.next_ms) + gap;
        wait
    })
    .unwrap_or(0)
}

pub async fn wait_turn() {
    let ms = reserve_wait_ms();
    if ms > 0 {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

/// Records a rate-limit cooldown for `provider` across CLI invocations.
pub fn record_cooldown(provider: &str, secs: u64) {
    let until = now_secs().saturating_add(secs.clamp(5, MAX_COOLDOWN_SECS));
    let key = provider.to_ascii_lowercase();
    let _ = with_state(|state| {
        let entry = state.cooldowns.entry(key).or_insert(0);
        if until > *entry {
            *entry = until;
        }
    });
}

/// Returns remaining cooldown seconds if `provider` was recently rate-limited.
pub fn cooldown_remaining(provider: &str) -> Option<u64> {
    let path = state_file_path();
    let raw = fs::read_to_string(&path).ok()?;
    let state: PaceState = serde_json::from_str(&raw).ok()?;
    let until = state
        .cooldowns
        .get(&provider.to_ascii_lowercase())
        .copied()?;
    let rem = until.saturating_sub(now_secs());
    (rem > 0).then_some(rem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_calls_space_requests_and_track_cooldowns() {
        let tmp = std::env::temp_dir().join(format!(
            "web-tools-pace-test-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let _ = fs::remove_dir_all(&tmp);
        // SAFETY: isolated unit test path; restored before returning.
        unsafe {
            std::env::set_var("WEB_TOOLS_PACE_DIR", &tmp);
            std::env::set_var("WEB_TOOLS_MIN_GAP_MS", "250");
        }

        let first = reserve_wait_ms();
        let second = reserve_wait_ms();
        assert_eq!(first, 0);
        assert!(second > 0 && second <= 250);

        record_cooldown("test-provider", 30);
        assert!(cooldown_remaining("test-provider").is_some_and(|s| s >= 25));

        unsafe {
            std::env::remove_var("WEB_TOOLS_MIN_GAP_MS");
            std::env::remove_var("WEB_TOOLS_PACE_DIR");
        }
        let _ = fs::remove_dir_all(&tmp);
    }
}
