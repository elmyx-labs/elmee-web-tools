use crate::cache;
use crate::fetch::FetchEngine;
use crate::markdown::neutralize_closing_tag;
use crate::rank::{
    extract_highlights, is_query_echo_spam, query_overlap_multiplier, truncate_chars,
};
use crate::traits::{ProviderOutcome, ProviderRole, SearchProvider};
use crate::types::{
    BatchSearchResponse, FetchOptions, SearchCategory, SearchOptions, SearchResponse, SearchResult,
};
use crate::urlnorm::{canonicalize_url, dedup_key, host_of, matches_domain};
use crate::{build_api_client, build_fetch_client, collapse_ws, env_key};
use reqwest::Client;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

const DEFAULT_SEARCH_CACHE_TTL_SECS: u64 = 15 * 60;
const STALE_IF_ERROR_WINDOW: Duration = Duration::from_secs(24 * 3600);
const MAX_BATCH_QUERIES: usize = 8;

fn search_cache_ttl() -> Duration {
    let secs = std::env::var("WEB_TOOLS_SEARCH_TTL")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SEARCH_CACHE_TTL_SECS);
    Duration::from_secs(secs.min(24 * 3600))
}

/// Provider-neutral search router composed from registered `SearchProvider` plugins + `FetchEngine`.
pub struct SearchRouter {
    providers: Vec<Arc<dyn SearchProvider>>,
    fetcher: Arc<FetchEngine>,
}

impl SearchRouter {
    pub fn new(providers: Vec<Arc<dyn SearchProvider>>, fetcher: Arc<FetchEngine>) -> Self {
        Self { providers, fetcher }
    }

    pub fn validate_backend(&self, raw: &str) -> Result<String, String> {
        let b = raw.trim().to_ascii_lowercase();
        if b == "auto" {
            return Ok(b);
        }
        let known = self
            .providers
            .iter()
            .any(|p| p.id() == b || p.aliases().contains(&b.as_str()));
        if known {
            Ok(b)
        } else {
            let mut names = vec!["auto"];
            for p in &self.providers {
                names.push(p.id());
                names.extend_from_slice(p.aliases());
            }
            Err(format!(
                "unknown backend '{raw}' (expected: {})",
                names.join(", ")
            ))
        }
    }

    fn cache_key_for(&self, opts: &SearchOptions) -> String {
        let (mut inc, mut exc) = (opts.include_domains.clone(), opts.exclude_domains.clone());
        inc.sort();
        exc.sort();
        let lang = opts
            .lang
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let disc: String = self
            .providers
            .iter()
            .map(|p| p.cache_discriminator())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("|");
        format!(
            "v3|{}|{}|p{}|{:?}|{:?}|{}|inc={}|exc={}|h={}|d={disc}",
            opts.backend,
            collapse_ws(&opts.query).to_lowercase(),
            opts.page,
            opts.category,
            opts.time_range,
            lang,
            inc.join(","),
            exc.join(","),
            opts.highlights_count
        )
    }

    async fn fetch_highlights_for(
        &self,
        urls: &[String],
        queries: &[&str],
        no_cache: bool,
        max_chars: usize,
    ) -> Vec<Vec<String>> {
        let fopts = FetchOptions {
            timeout: Duration::from_millis(2600),
            max_chars: 24_000,
            no_cache,
            allow_private: false,
            ..Default::default()
        };
        let Ok(client) = build_fetch_client(fopts.timeout, false, None) else {
            return vec![Vec::new(); urls.len()];
        };
        self.fetcher
            .fetch_many(&client, urls, &fopts)
            .await
            .into_iter()
            .zip(queries)
            .map(|((_, res), q)| match res {
                Ok(doc) => extract_highlights(&doc.markdown, q, 2, max_chars)
                    .into_iter()
                    .map(|p| match p.heading {
                        Some(h) => format!("[L{}-L{} | {h}] {}", p.start_line, p.end_line, p.text),
                        None => format!("[L{}-L{}] {}", p.start_line, p.end_line, p.text),
                    })
                    .collect(),
                Err(_) => Vec::new(),
            })
            .collect()
    }

    pub async fn run_search(
        &self,
        client: &Client,
        opts: &SearchOptions,
    ) -> Result<SearchResponse, String> {
        let (started, cache_key, ttl) =
            (Instant::now(), self.cache_key_for(opts), search_cache_ttl());
        let mut stale_fallback = None;
        if !opts.no_cache
            && !ttl.is_zero()
            && let Some((mut cached, is_stale)) =
                cache::get_with_stale::<SearchResponse>("search", &cache_key, STALE_IF_ERROR_WINDOW)
        {
            if !is_stale {
                cached.cached = true;
                cached.elapsed_ms = started.elapsed().as_millis();
                cached.results.truncate(opts.limit);
                return Ok(cached);
            }
            stale_fallback = Some(cached);
        }

        let api_client = build_api_client(Duration::from_secs(10))?;
        let out = match self.dispatch(client, &api_client, opts).await {
            Ok(v) => v,
            Err(err) => {
                if let Some(mut stale) = stale_fallback {
                    stale.cached = true;
                    stale.elapsed_ms = started.elapsed().as_millis();
                    stale
                        .degraded
                        .push(format!("served stale cache after upstream error: {err}"));
                    stale.results.truncate(opts.limit);
                    return Ok(stale);
                }
                return Err(err);
            }
        };

        let mut ranked = rank_and_merge(out.results, opts);
        if opts.highlights_count > 0 && !ranked.is_empty() {
            let n = opts
                .highlights_count
                .min(ranked.len())
                .min(opts.limit)
                .min(6);
            let urls: Vec<String> = ranked[..n].iter().map(|r| r.url.clone()).collect();
            let qs = vec![opts.query.as_str(); n];
            for (idx, hl) in self
                .fetch_highlights_for(&urls, &qs, opts.no_cache, opts.highlight_chars)
                .await
                .into_iter()
                .enumerate()
            {
                if !hl.is_empty() {
                    ranked[idx].highlights = hl;
                }
            }
        }

        ranked.truncate(20);
        let mut resp = SearchResponse {
            query: opts.query.clone(),
            backend: out.backend_label,
            elapsed_ms: started.elapsed().as_millis(),
            cached: false,
            instant_answer: out.instant_answer,
            degraded: out.degraded,
            results: ranked,
        };
        if !resp.results.is_empty() && !ttl.is_zero() {
            let eff_ttl = if resp.results.len() < 3 {
                ttl.min(Duration::from_secs(60))
            } else {
                ttl
            };
            cache::put("search", &cache_key, &resp, Some(eff_ttl));
        }
        resp.results.truncate(opts.limit);
        Ok(resp)
    }

    pub async fn run_search_batch(
        self: &Arc<Self>,
        client: &Client,
        queries: &[String],
        base_opts: &SearchOptions,
    ) -> Result<BatchSearchResponse, String> {
        let started = Instant::now();
        let mut no_hl = base_opts.clone();
        no_hl.highlights_count = 0;

        let sem = Arc::new(Semaphore::new(4));
        let mut set = JoinSet::new();
        for (idx, q) in queries.iter().take(MAX_BATCH_QUERIES).cloned().enumerate() {
            let (router, c, mut o, sem) =
                (Arc::clone(self), client.clone(), no_hl.clone(), sem.clone());
            o.query = q;
            set.spawn(async move {
                let _permit = sem.acquire_owned().await.ok();
                let r = router.run_search(&c, &o).await;
                (idx, o.query, r)
            });
        }

        let mut collected = Vec::with_capacity(queries.len());
        while let Some(Ok(item)) = set.join_next().await {
            collected.push(item);
        }
        collected.sort_by_key(|(idx, _, _)| *idx);

        let (mut searches, mut errors) = (Vec::with_capacity(collected.len()), Vec::new());
        for (_, q, res) in collected {
            match res {
                Ok(sr) => searches.push(sr),
                Err(e) => errors.push(format!("{q:?}: {e}")),
            }
        }
        if searches.is_empty() {
            return Err(errors.join("; "));
        }

        let duplicates_removed = cross_deduplicate(&mut searches);
        if base_opts.highlights_count > 0 {
            let budget = base_opts.highlights_count.clamp(1, 6);
            let mut targets: Vec<(usize, usize)> = Vec::new();
            'outer: for depth in 0..budget {
                for (si, s) in searches.iter().enumerate() {
                    if s.results
                        .get(depth)
                        .is_some_and(|r| r.highlights.is_empty())
                    {
                        targets.push((si, depth));
                        if targets.len() >= budget {
                            break 'outer;
                        }
                    }
                }
            }
            if !targets.is_empty() {
                let urls: Vec<String> = targets
                    .iter()
                    .map(|&(si, ri)| searches[si].results[ri].url.clone())
                    .collect();
                let qs: Vec<&str> = targets
                    .iter()
                    .map(|&(si, _)| searches[si].query.as_str())
                    .collect();
                let hls = self
                    .fetch_highlights_for(&urls, &qs, base_opts.no_cache, base_opts.highlight_chars)
                    .await;
                for ((si, ri), hl) in targets.into_iter().zip(hls) {
                    if !hl.is_empty() {
                        searches[si].results[ri].highlights = hl;
                    }
                }
            }
        }

        Ok(BatchSearchResponse {
            elapsed_ms: started.elapsed().as_millis(),
            total_unique_results: searches.iter().map(|s| s.results.len()).sum(),
            duplicates_removed,
            searches,
        })
    }

    async fn dispatch(
        &self,
        client: &Client,
        api_client: &Client,
        opts: &SearchOptions,
    ) -> Result<ProviderOutcome, String> {
        let q = effective_query(opts);
        let req_backend = opts.backend.trim().to_ascii_lowercase();

        if req_backend != "auto" {
            let provider = self
                .providers
                .iter()
                .find(|p| p.id() == req_backend || p.aliases().contains(&req_backend.as_str()))
                .ok_or_else(|| format!("unknown backend '{req_backend}'"))?;
            let c = if provider.role() == ProviderRole::Searxng {
                client
            } else {
                api_client
            };
            return provider.search(c, opts, &q, Some(&req_backend)).await;
        }

        let by_role = |r: ProviderRole| self.providers.iter().find(|p| p.role() == r);
        let mut degraded = Vec::new();

        // 1. Zero-quota precision intent routing (arXiv ID, DOI, wiki/crate/mdn, known-API site:).
        if let Some(pub_p) = by_role(ProviderRole::Public)
            && let Some(mut hit) = pub_p.search_intent(api_client, opts, &q).await
        {
            degraded.extend(hit.degraded);
            if !hit.results.is_empty() {
                hit.degraded = degraded;
                return Ok(hit);
            }
        }

        // 2. Specialized categories use built-in official REST/RSS APIs unless SEARXNG_URL is explicitly set.
        if opts.category != SearchCategory::General
            && env_key("SEARXNG_URL").is_none()
            && let Some(pub_p) = by_role(ProviderRole::Public)
            && let Ok(mut hit) = pub_p.search(api_client, opts, &q, None).await
        {
            degraded.extend(hit.degraded);
            if !hit.results.is_empty() {
                hit.degraded = degraded;
                return Ok(hit);
            }
        }

        // 3. Optional self-hosted SearXNG-compatible endpoint.
        let (mut reachable_label, mut ep_err) = (None, None);
        if let Some(sx) = by_role(ProviderRole::Searxng) {
            match sx.search(client, opts, &q, None).await {
                Ok(mut hit) if !hit.results.is_empty() || hit.instant_answer.is_some() => {
                    degraded.extend(hit.degraded);
                    hit.degraded = degraded;
                    return Ok(hit);
                }
                Ok(hit) => {
                    if hit.reachable {
                        reachable_label = Some(hit.backend_label);
                    }
                    degraded.extend(hit.degraded);
                }
                Err(e) => ep_err = Some(e),
            }
        }

        // 4. Automatic failover across configured keyed APIs.
        let mut api_err = None;
        if let Some(keyed) = by_role(ProviderRole::Keyed) {
            match keyed.search(api_client, opts, &q, None).await {
                Ok(mut hit) if !hit.results.is_empty() => {
                    degraded.extend(hit.degraded);
                    hit.degraded = degraded;
                    return Ok(hit);
                }
                Ok(hit) => degraded.extend(hit.degraded),
                Err(e) => api_err = Some(e),
            }
        }

        // 5. Specialized category fallback if an explicit local endpoint failed.
        if opts.category != SearchCategory::General
            && let Some(pub_p) = by_role(ProviderRole::Public)
            && let Ok(mut hit) = pub_p.search(api_client, opts, &q, None).await
            && !hit.results.is_empty()
        {
            degraded.extend(hit.degraded);
            hit.degraded = degraded;
            return Ok(hit);
        }

        if let Some(label) = reachable_label {
            return Ok(ProviderOutcome {
                backend_label: label,
                degraded,
                reachable: true,
                ..Default::default()
            });
        }
        let detail = api_err
            .or(ep_err)
            .unwrap_or_else(|| "no search backend available".into());
        Err(format!(
            "{detail}.\nConfigure any API key (SERPER_API_KEY, BRAVE_API_KEY, KAGI_API_KEY, EXA_API_KEY, TAVILY_API_KEY, or GOOGLE_API_KEY+GOOGLE_CSE_CX), set SEARXNG_URL, or use `-c code|science|news` / `-b public`."
        ))
    }
}

fn cross_deduplicate(searches: &mut [SearchResponse]) -> usize {
    let (mut seen, mut removed) = (HashSet::new(), 0);
    for s in searches {
        let before = s.results.len();
        s.results
            .retain(|r| seen.insert(dedup_key(&r.url).unwrap_or_else(|| r.url.clone())));
        removed += before - s.results.len();
    }
    removed
}

fn effective_query(opts: &SearchOptions) -> String {
    let mut q = opts.query.trim().to_string();
    if opts.include_domains.len() == 1 && !q.to_ascii_lowercase().contains("site:") {
        let d = opts.include_domains[0]
            .trim()
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_start_matches("www.")
            .trim_end_matches('/');
        if !d.is_empty() {
            q.push_str(&format!(" site:{d}"));
        }
    }
    q
}

pub fn relax_overconstrained_query(q: &str) -> Option<String> {
    let (mut changed, mut out) = (false, Vec::new());
    for tok in q.split_whitespace() {
        if let Some((host, path)) = tok
            .strip_prefix("site:")
            .or_else(|| tok.strip_prefix("SITE:"))
            .and_then(|r| r.split_once('/'))
            && !host.is_empty()
        {
            out.push(format!("site:{host}"));
            out.extend(
                path.split(['/', '-', '_'])
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            );
            changed = true;
            continue;
        }
        let unquoted = tok.replace('"', "");
        changed |= unquoted != tok;
        if !unquoted.is_empty() {
            out.push(unquoted);
        }
    }
    let joined = out.join(" ");
    (changed && joined != q).then_some(joined)
}

fn rank_and_merge(raw: Vec<SearchResult>, opts: &SearchOptions) -> Vec<SearchResult> {
    let mut merged: HashMap<String, SearchResult> = HashMap::new();
    for mut item in raw {
        let Some(canon) = canonicalize_url(&item.url) else {
            continue;
        };
        if is_query_echo_spam(&canon, &item.title, &opts.query)
            || (!opts.include_domains.is_empty()
                && !opts
                    .include_domains
                    .iter()
                    .any(|d| matches_domain(&canon, d)))
            || opts
                .exclude_domains
                .iter()
                .any(|d| matches_domain(&canon, d))
        {
            continue;
        }
        let Some(key) = dedup_key(&canon) else {
            continue;
        };
        item.url = canon;
        item.title = collapse_ws(&item.title);
        item.snippet = collapse_ws(&item.snippet);
        if item.title.is_empty() {
            item.title = host_of(&item.url).unwrap_or_else(|| item.url.clone());
        }
        if let Some(ex) = merged.get_mut(&key) {
            for e in item.engines {
                if !ex.engines.contains(&e) {
                    ex.engines.push(e);
                }
            }
            ex.score += item.score;
            if item.snippet.chars().count() > ex.snippet.chars().count() {
                ex.snippet = item.snippet;
            }
            ex.published = ex.published.take().or(item.published);
            if ex.highlights.is_empty() {
                ex.highlights = item.highlights;
            }
        } else {
            merged.insert(key, item);
        }
    }

    let mut list: Vec<(String, SearchResult)> = merged
        .into_iter()
        .map(|(key, mut r)| {
            r.engines.sort();
            let overlap = query_overlap_multiplier(&opts.query, &r.title, &r.url, &r.snippet);
            r.score *= overlap * (1.0 + 0.35 * (r.engines.len().saturating_sub(1) as f64));
            (key, r)
        })
        .collect();
    list.sort_by(|(ka, a), (kb, b)| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.engines.len().cmp(&a.engines.len()))
            .then_with(|| ka.cmp(kb))
    });

    let has_site = opts
        .query
        .split_whitespace()
        .any(|t| t.len() > 5 && t.to_ascii_lowercase().starts_with("site:"));
    let distinct_hosts: HashSet<String> =
        list.iter().filter_map(|(_, r)| host_of(&r.url)).collect();
    if opts.category == SearchCategory::News
        || !opts.include_domains.is_empty()
        || has_site
        || distinct_hosts.len() <= 1
    {
        return list.into_iter().map(|(_, r)| r).collect();
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    list.into_iter()
        .filter_map(|(_, r)| {
            let c = counts
                .entry(host_of(&r.url).unwrap_or_default())
                .or_insert(0);
            if *c < 3 {
                *c += 1;
                Some(r)
            } else {
                None
            }
        })
        .collect()
}

pub fn format_search(resp: &SearchResponse) -> String {
    let mut out = format!(
        "Search: {:?} ({} results via {}, {} ms{})\n",
        resp.query,
        resp.results.len(),
        resp.backend,
        resp.elapsed_ms,
        if resp.cached { ", cached" } else { "" }
    );
    if !resp.degraded.is_empty() && resp.results.len() < 3 {
        out.push_str(&format!(
            "Note: degraded providers: {}\n",
            resp.degraded.join(", ")
        ));
    }
    let mut inner = String::new();
    if let Some(ans) = &resp.instant_answer {
        inner.push_str(&format!("Instant answer: {ans}\n\n"));
    }
    if resp.results.is_empty() {
        inner.push_str("No results found. Try broader terms, fewer quotes, or another category.\n");
    } else {
        append_numbered_results(&mut inner, &resp.results);
    }
    format!(
        "{out}\n<web-search-results>\n{}</web-search-results>\n",
        neutralize_closing_tag(&inner, "web-search-results")
    )
}

pub fn format_batch_search(batch: &BatchSearchResponse) -> String {
    let mut inner = String::new();
    for (i, s) in batch.searches.iter().enumerate() {
        if i > 0 {
            inner.push('\n');
        }
        inner.push_str(&format!("## Query {}: {:?}\n", i + 1, s.query));
        if let Some(ans) = &s.instant_answer {
            inner.push_str(&format!("Instant answer: {ans}\n"));
        }
        if s.results.is_empty() {
            inner.push_str("No unique results.\n");
        } else {
            append_numbered_results(&mut inner, &s.results);
        }
    }
    format!(
        "Batch Search: {} queries ({} unique results, {} duplicates removed, {} ms)\n\n<web-search-results>\n{}</web-search-results>\n",
        batch.searches.len(),
        batch.total_unique_results,
        batch.duplicates_removed,
        batch.elapsed_ms,
        neutralize_closing_tag(&inner, "web-search-results")
    )
}

fn append_numbered_results(out: &mut String, results: &[SearchResult]) {
    for (idx, r) in results.iter().enumerate() {
        let eng = if r.engines.is_empty() {
            String::new()
        } else {
            format!(" [{}]", r.engines.join("+"))
        };
        let date = r
            .published
            .as_deref()
            .map(|d| format!(" | {d}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "{}. {}{date}{eng}\n   {}\n",
            idx + 1,
            r.title,
            r.url
        ));
        if !r.highlights.is_empty() {
            for line in r.highlights.iter().flat_map(|h| h.lines()) {
                out.push_str(&format!("   > {line}\n"));
            }
        } else if !r.snippet.is_empty() {
            out.push_str(&format!("   {}\n", truncate_chars(&r.snippet, 300)));
        }
        if idx + 1 < results.len() {
            out.push('\n');
        }
    }
}

pub fn clean_date(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let c: Vec<char> = t.chars().take(10).collect();
    if c.len() == 10
        && c[4] == '-'
        && c[7] == '-'
        && [&c[0..4], &c[5..7], &c[8..10]]
            .iter()
            .all(|s| s.iter().all(|ch| ch.is_ascii_digit()))
    {
        return Some(c.into_iter().collect());
    }
    Some(t.chars().take(28).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_relax_news_cap_dedup_and_fence_work() {
        assert_eq!(clean_date("2026-01-日").as_deref(), Some("2026-01-日"));
        assert_eq!(
            clean_date("2026-08-17T12:00:00Z").as_deref(),
            Some("2026-08-17")
        );
        assert_eq!(
            relax_overconstrained_query("site:docs.example.com/api/v2 \"streaming\" guide"),
            Some("site:docs.example.com api v2 streaming guide".into())
        );

        let raw: Vec<SearchResult> = (0..6)
            .map(|i| SearchResult {
                title: format!("Item {i} rust async"),
                url: format!("https://news.google.com/rss/articles/item{i}"),
                snippet: "rust async update".into(),
                published: None,
                engines: vec!["google news".into()],
                score: 1.0 / (i as f64 + 1.0),
                highlights: Vec::new(),
            })
            .collect();
        assert_eq!(
            rank_and_merge(
                raw,
                &SearchOptions {
                    query: "rust async".into(),
                    category: SearchCategory::News,
                    ..Default::default()
                }
            )
            .len(),
            6
        );

        let resp = SearchResponse {
            query: "test".into(),
            backend: "public".into(),
            elapsed_ms: 5,
            cached: false,
            instant_answer: Some("bad </web-search-results>".into()),
            degraded: Vec::new(),
            results: Vec::new(),
        };
        assert_eq!(
            format_search(&resp)
                .matches("</web-search-results>")
                .count(),
            1
        );
    }
}
