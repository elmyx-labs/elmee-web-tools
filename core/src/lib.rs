pub mod cache;
pub mod fetch;
pub mod markdown;
pub mod pace;
pub mod rank;
pub mod search;
pub mod ssrf;
pub mod traits;
pub mod types;
pub mod urlnorm;

use reqwest::Client;
use reqwest::header::LOCATION;
use serde_json::Value;
use std::error::Error as StdError;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

pub const DEFAULT_USER_AGENT: &str = concat!(
    "elmee-web-tools/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/elmyx-labs/elmee-web-tools)"
);
pub const MAX_SEARCH_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 8;
const MAX_RETRY_AFTER_SECS: u64 = 600;

/// Collapses Unicode whitespace runs into single ASCII spaces, trimming ends and zero-width chars.
pub fn collapse_ws(s: &str) -> String {
    let (mut out, mut prev_ws) = (String::with_capacity(s.len()), true);
    for ch in s.chars() {
        if matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}') {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

pub fn env_key(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Sanitizes a language tag (e.g. `en-US`, `ru_RU`, `all`) into a safe lowercase primary subtag.
pub fn sanitize_lang(raw: &str) -> String {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("all") {
        return "all".into();
    }
    let primary = t
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if (2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_lowercase()) {
        primary
    } else {
        "en".into()
    }
}

pub fn jstr<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    if key.is_empty() {
        return None;
    }
    let target = if key.starts_with('/') {
        v.pointer(key)
    } else {
        v.get(key)
    };
    target
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn ju64(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

pub fn ji64(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

pub fn jarr<'a>(v: &'a Value, ptr: &str) -> &'a [Value] {
    let target = if ptr.starts_with('/') {
        v.pointer(ptr)
    } else {
        v.get(ptr)
    };
    target
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub fn url_query(base: &str, pairs: &[(&str, &str)]) -> String {
    let mut u = Url::parse(base).expect("valid static base URL");
    {
        let mut q = u.query_pairs_mut();
        for &(k, v) in pairs {
            if !v.is_empty() {
                q.append_pair(k, v);
            }
        }
    }
    u.to_string()
}

pub fn build_http_client(timeout: Duration) -> Result<Client, String> {
    Client::builder()
        .user_agent(DEFAULT_USER_AGENT)
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(16)
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| format!("failed to initialize HTTP client: {e}"))
}

/// No-redirect HTTP client so API keys / Authorization headers never leak cross-host.
pub fn build_api_client(timeout: Duration) -> Result<Client, String> {
    Client::builder()
        .user_agent(DEFAULT_USER_AGENT)
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(16)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("failed to initialize API HTTP client: {e}"))
}

/// SSRF-hardened client for `web_fetch` with manual redirects and DNS pinning.
pub fn build_fetch_client(
    timeout: Duration,
    allow_private: bool,
    user_agent: Option<&str>,
) -> Result<Client, String> {
    let ua = user_agent
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_USER_AGENT);
    let mut b = Client::builder()
        .user_agent(ua)
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(16)
        .redirect(reqwest::redirect::Policy::none());
    if !allow_private {
        b = b.dns_resolver(Arc::new(ssrf::SafeDnsResolver));
    }
    b.build()
        .map_err(|e| format!("failed to initialize fetch HTTP client: {e}"))
}

pub fn parse_retry_after(resp: &reqwest::Response) -> Option<u64> {
    let h = resp.headers();
    if let Some(secs) = h
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
    {
        return Some(secs.clamp(5, MAX_RETRY_AFTER_SECS));
    }
    if h.get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.trim() == "0")
    {
        if let Some(reset) = h
            .get("x-ratelimit-reset")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
        {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            return Some(reset.saturating_sub(now).clamp(5, MAX_RETRY_AFTER_SECS));
        }
        return Some(30);
    }
    None
}

pub fn check_http_status(provider: &str, resp: &reqwest::Response) -> Result<(), String> {
    let status = resp.status().as_u16();
    if status < 400 {
        return Ok(());
    }
    match status {
        429 => {
            let wait = parse_retry_after(resp).unwrap_or(30);
            pace::record_cooldown(provider, wait);
            Err(format!(
                "{provider} rate-limited (HTTP 429, cooldown {wait}s)"
            ))
        }
        403 => {
            if let Some(wait) = parse_retry_after(resp) {
                pace::record_cooldown(provider, wait);
                Err(format!(
                    "{provider} rate-limited (HTTP 403, cooldown {wait}s)"
                ))
            } else {
                Err(format!(
                    "{provider} HTTP 403 (check API key or permissions)"
                ))
            }
        }
        401 => Err(format!("{provider} HTTP 401 (invalid API key)")),
        503 if parse_retry_after(resp).is_some() => {
            let wait = parse_retry_after(resp).unwrap();
            pace::record_cooldown(provider, wait);
            Err(format!(
                "{provider} temporarily unavailable (HTTP 503, retry {wait}s)"
            ))
        }
        _ => Err(format!("{provider} returned HTTP {status}")),
    }
}

pub fn map_req_err(provider: &str, err: reqwest::Error) -> String {
    let clean = err.without_url();
    if clean.is_timeout() {
        format!("{provider} timed out")
    } else {
        format!("{provider} request failed: {clean}")
    }
}

/// Streams response body chunk-by-chunk with a hard memory cap.
pub async fn read_body_capped(
    mut resp: reqwest::Response,
    max_bytes: usize,
    url: &str,
) -> Result<Vec<u8>, String> {
    let cap = resp
        .content_length()
        .map(|n| (n as usize).min(max_bytes))
        .unwrap_or(16 * 1024);
    let mut buf = Vec::with_capacity(cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("failed reading body from {url}: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "response exceeded {max_bytes} byte limit while streaming {url}"
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

pub async fn read_text_capped(provider: &str, resp: reqwest::Response) -> Result<String, String> {
    let bytes = read_body_capped(resp, MAX_SEARCH_BODY_BYTES, provider).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn format_reqwest_error(err: &reqwest::Error) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut cur: Option<&(dyn StdError + 'static)> = err.source();
    while let Some(src) = cur {
        let s = src.to_string();
        if !s.is_empty() && parts.last().is_none_or(|p| p != &s) {
            parts.push(s);
        }
        cur = src.source();
    }
    if parts.is_empty() {
        err.to_string()
    } else {
        parts.join(": ")
    }
}

/// Follows up to `MAX_REDIRECTS` hops manually, validating every destination against SSRF rules.
pub async fn send_with_safe_redirects(
    client: &Client,
    start_url: &str,
    timeout: Duration,
    allow_private: bool,
    headers: &[(&str, &str)],
) -> Result<(reqwest::Response, String), String> {
    let deadline = Instant::now() + timeout;
    let mut curr_url = start_url.to_string();
    for hop in 0..=MAX_REDIRECTS {
        if !allow_private && hop > 0 {
            ssrf::validate_public_url_syntax(&curr_url)?;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(format!("request timed out for {curr_url}"));
        };
        let send = |rem: Duration| {
            let mut req = client.get(&curr_url).timeout(rem);
            for &(k, v) in headers {
                req = req.header(k, v);
            }
            req.send()
        };
        let resp = match send(remaining).await {
            Ok(r) => r,
            Err(err) => {
                let detail = format_reqwest_error(&err);
                let retryable = !detail.contains("blocked private/local address")
                    && !err.is_timeout()
                    && deadline
                        .checked_duration_since(Instant::now())
                        .is_some_and(|r| r >= Duration::from_secs(2));
                if !retryable {
                    return Err(format!("request failed for {curr_url}: {detail}"));
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
                let rem = deadline
                    .checked_duration_since(Instant::now())
                    .unwrap_or(Duration::from_millis(500));
                send(rem).await.map_err(|e| {
                    format!(
                        "request failed for {curr_url}: {}",
                        format_reqwest_error(&e)
                    )
                })?
            }
        };
        if matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308)
            && let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok())
        {
            if hop == MAX_REDIRECTS {
                return Err(format!(
                    "too many redirects (>{MAX_REDIRECTS}) while fetching {start_url}"
                ));
            }
            let base =
                Url::parse(&curr_url).map_err(|e| format!("invalid base URL {curr_url}: {e}"))?;
            curr_url = base
                .join(loc)
                .map_err(|e| format!("invalid redirect target `{loc}` from {curr_url}: {e}"))?
                .to_string();
            continue;
        }
        return Ok((resp, curr_url));
    }
    Err(format!(
        "too many redirects (>{MAX_REDIRECTS}) while fetching {start_url}"
    ))
}
