//! SearXNG-compatible JSON search provider plugin (`SEARXNG_URL` / `http://127.0.0.1:8888`).

use elmee_web_tools_core::search::{clean_date, relax_overconstrained_query};
use elmee_web_tools_core::traits::{BoxFuture, ProviderOutcome, ProviderRole, SearchProvider};
use elmee_web_tools_core::types::{SearchOptions, SearchResult};
use elmee_web_tools_core::{
    check_http_status, collapse_ws, env_key, map_req_err, pace, read_text_capped,
};
use reqwest::Client;
use serde::Deserialize;
use std::time::Duration;

pub const DEFAULT_SEARXNG_URL: &str = "http://127.0.0.1:8888";

pub struct SearxngProvider;

impl SearxngProvider {
    pub fn endpoint() -> String {
        env_key("SEARXNG_URL")
            .map(|u| u.trim_end_matches('/').to_string())
            .unwrap_or_else(|| DEFAULT_SEARXNG_URL.into())
    }
}

impl SearchProvider for SearxngProvider {
    fn id(&self) -> &'static str {
        "searxng"
    }

    fn role(&self) -> ProviderRole {
        ProviderRole::Searxng
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["local"]
    }

    fn cache_discriminator(&self) -> String {
        Self::endpoint()
    }

    fn search<'a>(
        &'a self,
        client: &'a Client,
        opts: &'a SearchOptions,
        effective_query: &'a str,
        _explicit: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ProviderOutcome, String>> {
        Box::pin(async move {
            let base = Self::endpoint();
            let (clean_q, stripped_dates) = strip_unsupported_date_ops(effective_query);
            let (mut results, mut instant_answer, mut degraded) =
                query_once(client, &base, opts, &clean_q).await?;

            if results.is_empty()
                && let Some(relaxed) = relax_overconstrained_query(&clean_q)
                && let Ok((r, ans, _)) = query_once(client, &base, opts, &relaxed).await
            {
                results = r;
                if instant_answer.is_none() {
                    instant_answer = ans;
                }
            }
            if stripped_dates {
                degraded.push(
                    "stripped unsupported before:/after: operators (use years as keywords or -t)"
                        .into(),
                );
            }
            Ok(ProviderOutcome {
                backend_label: format!("searxng ({base})"),
                results,
                instant_answer,
                degraded,
                reachable: true,
            })
        })
    }
}

#[derive(Deserialize)]
struct SearxJson {
    #[serde(default)]
    results: Vec<SearxItem>,
    #[serde(default)]
    answers: Vec<serde_json::Value>,
    #[serde(default)]
    infoboxes: Vec<SearxInfobox>,
    #[serde(default)]
    unresponsive_engines: Vec<Vec<String>>,
}

#[derive(Deserialize)]
struct SearxInfobox {
    #[serde(default)]
    infobox: String,
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct SearxItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    content: String,
    #[serde(default, rename = "publishedDate")]
    published_date: Option<String>,
    #[serde(default)]
    engines: Vec<String>,
    #[serde(default)]
    score: f64,
}

fn looks_like_date_value(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 4
        && b[..4].iter().all(|c| c.is_ascii_digit())
        && b[4..]
            .iter()
            .all(|c| c.is_ascii_digit() || matches!(c, b'-' | b'/'))
}

fn strip_unsupported_date_ops(query: &str) -> (String, bool) {
    let (mut kept, mut stripped) = (Vec::new(), false);
    for tok in query.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if let Some(val) = lower
            .strip_prefix("before:")
            .or_else(|| lower.strip_prefix("after:"))
            && looks_like_date_value(val)
        {
            stripped = true;
            continue;
        }
        kept.push(tok);
    }
    if !stripped || kept.is_empty() {
        (query.into(), false)
    } else {
        (kept.join(" "), true)
    }
}

async fn query_once(
    client: &Client,
    base: &str,
    opts: &SearchOptions,
    q: &str,
) -> Result<(Vec<SearchResult>, Option<String>, Vec<String>), String> {
    pace::wait_turn().await;
    let mut params = vec![
        ("q", q.to_string()),
        ("format", "json".into()),
        ("categories", opts.category.as_searx_category().into()),
    ];
    let page = opts.page.clamp(1, 5);
    if page > 1 {
        params.push(("pageno", page.to_string()));
    }
    if let Some(tr) = opts.time_range {
        params.push(("time_range", tr.as_searx_str().into()));
    }
    if let Some(lang) = &opts.lang {
        params.push(("language", lang.clone()));
    }

    let resp = client
        .get(format!("{base}/search"))
        .query(&params)
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .map_err(|e| map_req_err("searxng", e))?;
    check_http_status("searxng", &resp)?;
    let text = read_text_capped("searxng", resp).await?;
    let payload: SearxJson =
        serde_json::from_str(&text).map_err(|e| format!("invalid SearXNG JSON response: {e}"))?;

    let instant_answer = payload
        .answers
        .iter()
        .find_map(|a| {
            a.as_str()
                .or_else(|| a.get("answer").and_then(|v| v.as_str()))
                .map(collapse_ws)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            payload.infoboxes.iter().find_map(|b| {
                let c = collapse_ws(&b.content);
                if c.is_empty() {
                    return None;
                }
                let h = collapse_ws(&b.infobox);
                Some(if h.is_empty() { c } else { format!("{h}: {c}") })
            })
        });
    let degraded = payload
        .unresponsive_engines
        .into_iter()
        .filter_map(|p| match p.as_slice() {
            [e, r, ..] => Some(format!("{e} ({r})")),
            [e] => Some(e.clone()),
            [] => None,
        })
        .collect();
    let results = payload
        .results
        .into_iter()
        .map(|it| SearchResult {
            title: collapse_ws(&it.title),
            url: it.url,
            snippet: collapse_ws(&it.content),
            published: it.published_date.and_then(|d| clean_date(&d)),
            engines: it.engines,
            score: if it.score > 0.0 { it.score } else { 0.5 },
            highlights: Vec::new(),
        })
        .collect();
    Ok((results, instant_answer, degraded))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_date_ops_without_touching_css_before_after() {
        let (clean, c1) = strip_unsupported_date_ops(
            "\"release notes\" before:2024-01-01 after:2020-01-01 changelog",
        );
        assert!(c1 && clean == "\"release notes\" changelog");
        let (css, c2) = strip_unsupported_date_ops("tailwind before:content after:absolute");
        assert!(!c2 && css == "tailwind before:content after:absolute");
    }
}
