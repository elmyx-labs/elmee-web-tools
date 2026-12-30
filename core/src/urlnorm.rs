use url::Url;

/// Pure ad/analytics tracking parameters safe to strip without breaking functional queries.
/// Functional parameters such as `s`, `ref`, `from`, `source` are intentionally preserved.
const TRACKING_PARAMS: &[&str] = &[
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_term",
    "utm_content",
    "utm_id",
    "utm_reader",
    "utm_name",
    "fbclid",
    "gclid",
    "msclkid",
    "dclid",
    "mc_cid",
    "mc_eid",
    "trk",
    "ref_src",
    "ref_url",
    "_hsenc",
    "_hsmi",
    "igshid",
    "si",
];

/// Returns None if the URL is invalid, non-HTTP(S), or has an empty host.
pub fn canonicalize_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut u = Url::parse(trimmed).ok()?;
    match u.scheme() {
        "http" | "https" => {}
        _ => return None,
    }
    let host = u.host_str()?.trim_end_matches('.');
    let is_ipv6 = host.starts_with('[') && host.ends_with(']');
    if host.is_empty() || (!host.contains('.') && !is_ipv6 && host != "localhost") {
        return None;
    }

    // Drop fragment and analytics tracking query parameters.
    u.set_fragment(None);
    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| {
            let lower = k.to_ascii_lowercase();
            !lower.starts_with("utm_") && !TRACKING_PARAMS.contains(&lower.as_str())
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        u.set_query(None);
    } else {
        let mut ser = u.query_pairs_mut();
        ser.clear();
        for (k, v) in kept {
            ser.append_pair(&k, &v);
        }
    }

    let path = u.path().to_string();
    if path.len() > 1 && path.ends_with('/') {
        u.set_path(path.trim_end_matches('/'));
    }

    Some(u.into())
}

/// Deduplication key that normalizes http/https, leading `www.`, trailing DNS dot,
/// and query parameter ordering while preserving case-sensitive paths and query values.
pub fn dedup_key(raw: &str) -> Option<String> {
    let canon = canonicalize_url(raw)?;
    let u = Url::parse(&canon).ok()?;
    let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let mut key = format!("{host}{}", u.path());
    let mut pairs: Vec<(String, String)> = u
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if !pairs.is_empty() {
        pairs.sort();
        key.push('?');
        for (i, (k, v)) in pairs.iter().enumerate() {
            if i > 0 {
                key.push('&');
            }
            key.push_str(k);
            key.push('=');
            key.push_str(v);
        }
    }
    Some(key)
}

pub fn host_of(raw: &str) -> Option<String> {
    let u = Url::parse(raw).ok()?;
    let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    Some(host.strip_prefix("www.").unwrap_or(&host).to_string())
}

pub fn matches_domain(url_str: &str, domain_filter: &str) -> bool {
    let Some(host) = host_of(url_str) else {
        return false;
    };
    let needle = domain_filter
        .trim()
        .to_ascii_lowercase()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.")
        .trim_end_matches('/')
        .to_string();
    if needle.is_empty() {
        return false;
    }
    if let Some((d, path_prefix)) = needle.split_once('/') {
        let d = d.trim_end_matches('.');
        let domain_ok = host == d || host.ends_with(&format!(".{d}"));
        if !domain_ok {
            return false;
        }
        Url::parse(url_str)
            .ok()
            .map(|u| {
                u.path()
                    .trim_start_matches('/')
                    .to_ascii_lowercase()
                    .starts_with(path_prefix)
            })
            .unwrap_or(false)
    } else {
        let d = needle.trim_end_matches('.');
        host == d || host.ends_with(&format!(".{d}"))
    }
}

/// Rewrites GitHub blob URLs to `raw.githubusercontent.com` for clean, fast code/markdown fetching.
pub fn rewrite_for_fetch(raw: &str) -> Option<String> {
    let u = Url::parse(raw).ok()?;
    if u.host_str()?.eq_ignore_ascii_case("github.com") && u.query().is_none() {
        let segs: Vec<&str> = u.path_segments()?.collect();
        // /owner/repo/blob/ref/path...
        if segs.len() >= 5 && segs[2] == "blob" {
            let owner = segs[0];
            let repo = segs[1];
            let git_ref = segs[3];
            let rest = segs[4..].join("/");
            return Some(format!(
                "https://raw.githubusercontent.com/{owner}/{repo}/{git_ref}/{rest}"
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_strips_tracking_preserves_functional_params() {
        assert_eq!(canonicalize_url("http:///go/v1/abc"), None);
        assert_eq!(canonicalize_url("javascript:alert(1)"), None);
        assert_eq!(
            canonicalize_url(
                "https://blog.example.com/post/?utm_source=x&trk=y&s=rust&ref=main#sec"
            ),
            Some("https://blog.example.com/post?s=rust&ref=main".to_string())
        );
    }

    #[test]
    fn dedup_merges_www_http_trailing_dot_and_param_order() {
        assert_eq!(
            dedup_key("http://www.docs.rs./reqwest/latest/?b=2&a=1&utm_medium=hn"),
            dedup_key("https://docs.rs/reqwest/latest?a=1&b=2")
        );
        // Preserves case-sensitive query values (e.g. YouTube video IDs).
        assert_ne!(
            dedup_key("https://youtube.com/watch?v=AbCdEf"),
            dedup_key("https://youtube.com/watch?v=abcdef")
        );
    }

    #[test]
    fn matches_domain_handles_mixed_case_paths_and_trailing_dots() {
        assert!(matches_domain(
            "https://github.com./MyOrg/Repo",
            "github.com/myorg"
        ));
    }

    #[test]
    fn github_blob_rewrites_to_raw() {
        assert_eq!(
            rewrite_for_fetch("https://github.com/elmyx-labs/elmee/blob/main/README.md"),
            Some("https://raw.githubusercontent.com/elmyx-labs/elmee/main/README.md".to_string())
        );
    }
}
