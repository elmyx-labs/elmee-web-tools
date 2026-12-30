//! Built-in zero-key official REST & RSS search APIs (9 engines, zero HTML scraping)
//! plus stateless zero-quota intent routing (`site:*`, arXiv IDs, DOIs, `wiki `, `crate `, `mdn `).

use elmee_web_tools_core::traits::{BoxFuture, ProviderOutcome, ProviderRole, SearchProvider};
use elmee_web_tools_core::types::{SearchCategory, SearchOptions, SearchResult, TimeRange};
use elmee_web_tools_core::{
    check_http_status, collapse_ws, env_key, jarr, ji64, jstr, ju64, map_req_err, read_text_capped,
    sanitize_lang, url_query,
};
use reqwest::Client;
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::task::JoinSet;
use url::Url;

pub struct PublicApisProvider;

impl SearchProvider for PublicApisProvider {
    fn id(&self) -> &'static str {
        "public"
    }

    fn role(&self) -> ProviderRole {
        ProviderRole::Public
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["free"]
    }

    fn search_intent<'a>(
        &'a self,
        client: &'a Client,
        opts: &'a SearchOptions,
        effective_query: &'a str,
    ) -> BoxFuture<'a, Option<ProviderOutcome>> {
        Box::pin(async move {
            let mut intent_opts = opts.clone();
            intent_opts.query = effective_query.to_string();
            let targets = match_public_intent(&intent_opts);
            if targets.is_empty() {
                return None;
            }
            let names: Vec<&str> = targets.iter().map(|(e, _)| e.name()).collect();
            let (results, degraded) = run_fanout(client, targets, opts).await;
            Some(ProviderOutcome {
                backend_label: format!("public ({})", names.join("+")),
                results,
                instant_answer: None,
                degraded,
                reachable: true,
            })
        })
    }

    fn search<'a>(
        &'a self,
        client: &'a Client,
        opts: &'a SearchOptions,
        _effective_query: &'a str,
        explicit: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ProviderOutcome, String>> {
        Box::pin(async move {
            let targets: Vec<(PublicEngine, String)> = engines_for_category(opts.category)
                .iter()
                .map(|&e| (e, opts.query.clone()))
                .collect();
            let (results, degraded) = run_fanout(client, targets, opts).await;
            let label = if explicit.is_some() {
                "public APIs".into()
            } else {
                format!("public ({})", opts.category.as_searx_category())
            };
            Ok(ProviderOutcome {
                backend_label: label,
                results,
                instant_answer: None,
                degraded,
                reachable: true,
            })
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicEngine {
    GitHub,
    StackOverflow,
    HackerNews,
    Mdn,
    CratesIo,
    Arxiv,
    OpenAlex,
    Wikipedia,
    GoogleNews,
}

impl PublicEngine {
    fn meta(self) -> (&'static str, f64) {
        match self {
            Self::GitHub => ("github", 1.8),
            Self::StackOverflow => ("stackoverflow", 1.6),
            Self::HackerNews => ("hackernews", 1.3),
            Self::Mdn => ("mdn", 1.4),
            Self::CratesIo => ("crates.io", 1.2),
            Self::Arxiv => ("arxiv", 1.8),
            Self::OpenAlex => ("openalex", 1.5),
            Self::Wikipedia => ("wikipedia", 1.2),
            Self::GoogleNews => ("google news", 1.7),
        }
    }

    pub fn name(self) -> &'static str {
        self.meta().0
    }

    pub fn weight(self) -> f64 {
        self.meta().1
    }
}

pub fn engines_for_category(cat: SearchCategory) -> &'static [PublicEngine] {
    match cat {
        SearchCategory::Code => &[
            PublicEngine::GitHub,
            PublicEngine::StackOverflow,
            PublicEngine::HackerNews,
            PublicEngine::Mdn,
            PublicEngine::CratesIo,
        ],
        SearchCategory::Science => &[PublicEngine::Arxiv, PublicEngine::OpenAlex],
        SearchCategory::News => &[PublicEngine::GoogleNews],
        SearchCategory::General => &[PublicEngine::Wikipedia],
    }
}

pub fn match_public_intent(opts: &SearchOptions) -> Vec<(PublicEngine, String)> {
    let q = opts.query.trim();
    if q.is_empty() {
        return Vec::new();
    }
    if let Some((domain, stripped)) = extract_positive_site(q) {
        let host_is = |d: &str| domain == d || domain.ends_with(&format!(".{d}"));
        let eng = if host_is("github.com") {
            Some(PublicEngine::GitHub)
        } else if host_is("stackoverflow.com") {
            Some(PublicEngine::StackOverflow)
        } else if domain == "news.ycombinator.com" {
            Some(PublicEngine::HackerNews)
        } else if domain == "developer.mozilla.org" {
            Some(PublicEngine::Mdn)
        } else if domain == "crates.io" {
            Some(PublicEngine::CratesIo)
        } else if host_is("arxiv.org") {
            Some(PublicEngine::Arxiv)
        } else if host_is("openalex.org") {
            Some(PublicEngine::OpenAlex)
        } else if host_is("wikipedia.org") {
            Some(PublicEngine::Wikipedia)
        } else if domain == "news.google.com" {
            Some(PublicEngine::GoogleNews)
        } else {
            None
        };
        if let Some(e) = eng
            && !stripped.is_empty()
        {
            return vec![(e, stripped)];
        }
    }
    if opts.category != SearchCategory::General {
        return Vec::new();
    }
    let mut hits = Vec::new();
    if let Some(id) = extract_arxiv_id(q) {
        hits.push((PublicEngine::Arxiv, id));
    }
    if let Some(doi) = extract_doi(q) {
        hits.push((PublicEngine::OpenAlex, doi));
    }
    if !hits.is_empty() {
        return hits;
    }

    let lower = q.to_ascii_lowercase();
    for (pre, eng) in [
        ("wiki ", PublicEngine::Wikipedia),
        ("wikipedia ", PublicEngine::Wikipedia),
        ("crate ", PublicEngine::CratesIo),
        ("crates.io ", PublicEngine::CratesIo),
        ("mdn ", PublicEngine::Mdn),
    ] {
        if lower.starts_with(pre) && !q[pre.len()..].trim().is_empty() {
            return vec![(eng, q[pre.len()..].trim().into())];
        }
    }
    Vec::new()
}

fn extract_positive_site(query: &str) -> Option<(String, String)> {
    let (mut found, mut rem) = (None, Vec::new());
    for tok in query.split_whitespace() {
        if !tok.starts_with('-')
            && found.is_none()
            && let Some(rest) = tok
                .strip_prefix("site:")
                .or_else(|| tok.strip_prefix("SITE:"))
        {
            let clean = rest.trim_matches('"').trim_end_matches('/');
            let (h, path) = clean.split_once('/').unwrap_or((clean, ""));
            let host = h.trim_start_matches("www.").to_ascii_lowercase();
            if !host.is_empty() {
                found = Some(host);
                rem.extend(
                    path.split(['/', '-', '_'])
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                );
                continue;
            }
        }
        rem.push(tok.into());
    }
    found.map(|d| (d, rem.join(" ").trim().into()))
}

fn extract_arxiv_id(query: &str) -> Option<String> {
    if query.split_whitespace().count() > 4 {
        return None;
    }
    query.split_whitespace().find_map(|tok| {
        let lower = tok
            .trim_matches(['(', ')', '[', ']', ',', ';', '"'])
            .to_ascii_lowercase();
        let cand = lower.strip_prefix("arxiv:").unwrap_or(&lower);
        let (base, ver) = cand
            .split_once('v')
            .map_or((cand, None), |(b, v)| (b, Some(v)));
        if ver.is_some_and(|v| v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit())) {
            return None;
        }
        let (yymm, num) = base.split_once('.')?;
        (yymm.len() == 4
            && (4..=5).contains(&num.len())
            && yymm.bytes().chain(num.bytes()).all(|b| b.is_ascii_digit()))
        .then(|| cand.to_string())
    })
}

fn extract_doi(query: &str) -> Option<String> {
    if query.split_whitespace().count() > 4 {
        return None;
    }
    query.split_whitespace().find_map(|tok| {
        let clean = tok
            .trim_start_matches("https://doi.org/")
            .trim_start_matches("http://doi.org/")
            .trim_start_matches("doi:")
            .trim_start_matches("DOI:")
            .trim_matches(['(', ')', '[', ']', ',', ';', '.', '"']);
        let (reg, suf) = clean.strip_prefix("10.")?.split_once('/')?;
        ((4..=9).contains(&reg.len()) && reg.bytes().all(|b| b.is_ascii_digit()) && !suf.is_empty())
            .then(|| clean.to_string())
    })
}

async fn run_fanout(
    client: &Client,
    targets: Vec<(PublicEngine, String)>,
    opts: &SearchOptions,
) -> (Vec<SearchResult>, Vec<String>) {
    let total = targets.len();
    if total == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut set = JoinSet::new();
    for (eng, query) in targets {
        let (c, mut o) = (client.clone(), opts.clone());
        o.query = query;
        set.spawn(async move { (eng, query_engine(&c, eng, &o).await) });
    }
    let (start, mut done, mut results, mut degraded) = (Instant::now(), 0, Vec::new(), Vec::new());
    loop {
        let next = if total >= 4 && done * 2 >= total && results.len() >= 10 {
            let grace = start + Duration::from_millis(600);
            if Instant::now() >= grace {
                break;
            }
            match tokio::time::timeout_at(tokio::time::Instant::from_std(grace), set.join_next())
                .await
            {
                Ok(Some(j)) => j,
                _ => break,
            }
        } else {
            match set.join_next().await {
                Some(j) => j,
                None => break,
            }
        };
        done += 1;
        if let Ok((eng, outcome)) = next {
            match outcome {
                Ok(mut items) => {
                    let w = eng.weight();
                    for (idx, it) in items.iter_mut().enumerate() {
                        it.score = w / (idx as f64 + 1.0);
                        if it.engines.is_empty() {
                            it.engines.push(eng.name().into());
                        }
                    }
                    results.extend(items);
                }
                Err(e) => degraded.push(format!("{} ({e})", eng.name())),
            }
        }
    }
    (results, degraded)
}

async fn get_text(
    client: &Client,
    p: &str,
    url: &str,
    hdrs: &[(&str, String)],
    secs: u64,
) -> Result<String, String> {
    let mut req = client.get(url).timeout(Duration::from_secs(secs));
    for (k, v) in hdrs {
        req = req.header(*k, v);
    }
    let resp = req.send().await.map_err(|e| map_req_err(p, e))?;
    check_http_status(p, &resp)?;
    read_text_capped(p, resp).await
}

async fn get_json(
    client: &Client,
    p: &str,
    url: &str,
    hdrs: &[(&str, String)],
    secs: u64,
) -> Result<Value, String> {
    let body = get_text(client, p, url, hdrs, secs).await?;
    serde_json::from_str(&body).map_err(|e| format!("{p} JSON parse failed: {e}"))
}

fn make_res(
    eng: &str,
    title: String,
    url: String,
    snippet: String,
    published: Option<String>,
) -> SearchResult {
    SearchResult {
        title,
        url,
        snippet,
        published,
        engines: vec![eng.into()],
        score: 1.0,
        highlights: Vec::new(),
    }
}

async fn query_engine(
    client: &Client,
    engine: PublicEngine,
    opts: &SearchOptions,
) -> Result<Vec<SearchResult>, String> {
    let (page, eng) = (opts.page.max(1), engine.name());
    let (page_s, p0_s, off10_s) = (
        page.to_string(),
        (page - 1).to_string(),
        ((page - 1) * 10).to_string(),
    );
    match engine {
        PublicEngine::GitHub => {
            let u = url_query(
                "https://api.github.com/search/repositories",
                &[("per_page", "10"), ("page", &page_s), ("q", &opts.query)],
            );
            let mut hdrs = vec![("Accept", "application/vnd.github.v3+json".into())];
            if let Some(tok) = env_key("GITHUB_TOKEN") {
                hdrs.push(("Authorization", format!("Bearer {tok}")));
            }
            let v = get_json(client, eng, &u, &hdrs, 3).await?;
            Ok(jarr(&v, "/items")
                .iter()
                .filter_map(|it| {
                    let mut parts = Vec::new();
                    if let Some(l) = jstr(it, "language") {
                        parts.push(l.into());
                    }
                    if let Some(s) = ju64(it, "stargazers_count") {
                        parts.push(format!("{s} stars"));
                    }
                    if let Some(d) = jstr(it, "description") {
                        parts.push(d.into());
                    }
                    Some(make_res(
                        eng,
                        jstr(it, "full_name")?.into(),
                        jstr(it, "html_url")?.into(),
                        parts.join(" / "),
                        jstr(it, "updated_at").map(str::to_string),
                    ))
                })
                .collect())
        }
        PublicEngine::StackOverflow => {
            let u = url_query(
                "https://api.stackexchange.com/2.3/search/advanced",
                &[
                    ("q", &opts.query),
                    ("page", &page_s),
                    ("pagesize", "10"),
                    ("site", "stackoverflow"),
                    ("sort", "relevance"),
                    ("order", "desc"),
                ],
            );
            let v = get_json(client, eng, &u, &[], 3).await?;
            Ok(jarr(&v, "/items")
                .iter()
                .filter_map(|it| {
                    let qid = ju64(it, "question_id")?;
                    let tags: Vec<&str> =
                        jarr(it, "tags").iter().filter_map(Value::as_str).collect();
                    let ans = if it
                        .get("is_answered")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        " // answered"
                    } else {
                        ""
                    };
                    let title = html_escape::decode_html_entities(jstr(it, "title")?).into_owned();
                    let snip = html_escape::decode_html_entities(&format!(
                        "[{}]{ans} // score: {}",
                        tags.join(", "),
                        ji64(it, "score")
                    ))
                    .into_owned();
                    Some(make_res(
                        eng,
                        title,
                        format!("https://stackoverflow.com/q/{qid}"),
                        snip,
                        None,
                    ))
                })
                .collect())
        }
        PublicEngine::HackerNews => {
            let u = url_query(
                "https://hn.algolia.com/api/v1/search",
                &[
                    ("query", &opts.query),
                    ("tags", "story"),
                    ("hitsPerPage", "10"),
                    ("page", &p0_s),
                ],
            );
            let v = get_json(client, eng, &u, &[], 3).await?;
            Ok(jarr(&v, "/hits")
                .iter()
                .filter_map(|h| {
                    let oid = jstr(h, "objectID").unwrap_or("");
                    let url = jstr(h, "url")
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("https://news.ycombinator.com/item?id={oid}"));
                    let snip = format!(
                        "{} points, {} comments (https://news.ycombinator.com/item?id={oid})",
                        ji64(h, "points"),
                        ji64(h, "num_comments")
                    );
                    Some(make_res(
                        eng,
                        jstr(h, "title")?.into(),
                        url,
                        snip,
                        jstr(h, "created_at").map(str::to_string),
                    ))
                })
                .collect())
        }
        PublicEngine::Mdn => {
            let u = url_query(
                "https://developer.mozilla.org/api/v1/search",
                &[("q", &opts.query), ("page", &page_s)],
            );
            let v = get_json(client, eng, &u, &[], 3).await?;
            let base = Url::parse("https://developer.mozilla.org/").unwrap();
            Ok(jarr(&v, "/documents")
                .iter()
                .filter_map(|d| {
                    Some(make_res(
                        eng,
                        jstr(d, "title")?.into(),
                        base.join(jstr(d, "mdn_url")?).ok()?.to_string(),
                        jstr(d, "summary").unwrap_or("").into(),
                        None,
                    ))
                })
                .collect())
        }
        PublicEngine::CratesIo => {
            let u = url_query(
                "https://crates.io/api/v1/crates",
                &[("q", &opts.query), ("page", &page_s), ("per_page", "10")],
            );
            let v = get_json(client, eng, &u, &[], 3).await?;
            Ok(jarr(&v, "/crates")
                .iter()
                .filter_map(|c| {
                    let name = jstr(c, "name")?;
                    let ver = jstr(c, "newest_version")
                        .map(|s| format!("v{s} — "))
                        .unwrap_or_default();
                    Some(make_res(
                        eng,
                        name.into(),
                        format!("https://crates.io/crates/{name}"),
                        format!("{ver}{}", jstr(c, "description").unwrap_or("")),
                        jstr(c, "updated_at").map(str::to_string),
                    ))
                })
                .collect())
        }
        PublicEngine::Arxiv => {
            let u = if let Some(id) = extract_arxiv_id(&opts.query) {
                url_query("https://export.arxiv.org/api/query", &[("id_list", &id)])
            } else {
                let q = format_arxiv_query(&opts.query);
                url_query(
                    "https://export.arxiv.org/api/query",
                    &[
                        ("search_query", &q),
                        ("start", &off10_s),
                        ("max_results", "10"),
                    ],
                )
            };
            parse_arxiv_atom(&get_text(client, eng, &u, &[], 4).await?)
        }
        PublicEngine::OpenAlex => {
            let mailto = env_key("OPENALEX_MAILTO").unwrap_or_default();
            let u = if let Some(doi) = extract_doi(&opts.query) {
                let f = format!("doi:https://doi.org/{doi}");
                url_query(
                    "https://api.openalex.org/works",
                    &[("filter", &f), ("mailto", &mailto)],
                )
            } else {
                url_query(
                    "https://api.openalex.org/works",
                    &[
                        ("search", &opts.query),
                        ("page", &page_s),
                        ("per-page", "10"),
                        ("sort", "relevance_score:desc"),
                        ("mailto", &mailto),
                    ],
                )
            };
            let v = get_json(client, eng, &u, &[], 4).await?;
            Ok(jarr(&v, "/results")
                .iter()
                .filter_map(|w| {
                    let url = jstr(w, "doi")
                        .or_else(|| jstr(w, "/primary_location/landing_page_url"))
                        .or_else(|| jstr(w, "/primary_location/pdf_url"))
                        .or_else(|| jstr(w, "id"))?;
                    let abs = w
                        .get("abstract_inverted_index")
                        .and_then(Value::as_object)
                        .map(reconstruct_abstract)
                        .unwrap_or_default();
                    let cites = ju64(w, "cited_by_count").unwrap_or(0);
                    let snip = if abs.is_empty() {
                        format!("Cited by {cites}")
                    } else {
                        format!("[Cited by {cites}] {abs}")
                    };
                    Some(make_res(
                        eng,
                        jstr(w, "title")?.into(),
                        url.into(),
                        snip,
                        jstr(w, "publication_date").map(str::to_string),
                    ))
                })
                .collect())
        }
        PublicEngine::Wikipedia => {
            let s = sanitize_lang(opts.lang.as_deref().unwrap_or("en"));
            let lang = if s == "all" { "en" } else { s.as_str() };
            let off = if page > 1 {
                ((page - 1) * 8).to_string()
            } else {
                String::new()
            };
            let base = format!("https://{lang}.wikipedia.org/w/api.php");
            let u = url_query(
                &base,
                &[
                    ("action", "query"),
                    ("list", "search"),
                    ("format", "json"),
                    ("srlimit", "8"),
                    ("srsearch", &opts.query),
                    ("sroffset", &off),
                ],
            );
            let v = get_json(client, eng, &u, &[], 3).await?;
            Ok(jarr(&v, "/query/search")
                .iter()
                .filter_map(|h| {
                    let title = jstr(h, "title")?;
                    let mut art = Url::parse(&format!("https://{lang}.wikipedia.org/wiki/"))
                        .unwrap_or_else(|_| Url::parse("https://en.wikipedia.org/wiki/").unwrap());
                    if let Ok(mut segs) = art.path_segments_mut() {
                        segs.pop_if_empty().push(&title.replace(' ', "_"));
                    }
                    Some(make_res(
                        eng,
                        title.into(),
                        art.to_string(),
                        strip_html_tags(jstr(h, "snippet").unwrap_or("")),
                        jstr(h, "timestamp").map(str::to_string),
                    ))
                })
                .collect())
        }
        PublicEngine::GoogleNews => {
            if page > 1 {
                return Ok(Vec::new());
            }
            let lang = sanitize_lang(opts.lang.as_deref().unwrap_or("en"));
            let (hl, gl) = match lang.as_str() {
                "ru" => ("ru", "RU"),
                "de" => ("de", "DE"),
                "fr" => ("fr", "FR"),
                "es" => ("es", "ES"),
                "ja" => ("ja", "JP"),
                "uk" => ("uk", "UA"),
                _ => ("en-US", "US"),
            };
            let q = match opts.time_range {
                Some(TimeRange::Day) => format!("{} when:1d", opts.query),
                Some(TimeRange::Week) => format!("{} when:7d", opts.query),
                Some(TimeRange::Month) => format!("{} when:30d", opts.query),
                Some(TimeRange::Year) => format!("{} when:1y", opts.query),
                None => opts.query.clone(),
            };
            let ceid = format!("{gl}:{}", hl.split('-').next().unwrap_or("en"));
            let u = url_query(
                "https://news.google.com/rss/search",
                &[("q", &q), ("hl", hl), ("gl", gl), ("ceid", &ceid)],
            );
            parse_google_news_rss(&get_text(client, eng, &u, &[], 3).await?)
        }
    }
}

fn format_arxiv_query(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if ["ti:", "au:", "abs:", "cat:", "all:", "co:", "jr:", "rn:"]
        .iter()
        .any(|p| lower.contains(p))
    {
        return trimmed.into();
    }
    let (mut clauses, mut chars) = (Vec::new(), trimmed.chars().peekable());
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
        } else if ch == '"' {
            chars.next();
            let phrase: String = chars.by_ref().take_while(|&c| c != '"').collect();
            if !phrase.trim().is_empty() {
                clauses.push(format!("all:\"{}\"", phrase.trim()));
            }
        } else {
            let word: String =
                std::iter::from_fn(|| chars.next_if(|c| !c.is_whitespace())).collect();
            let clean = word.trim_matches(['(', ')', ',', ';']);
            if !clean.is_empty() {
                clauses.push(format!("all:{clean}"));
            }
        }
    }
    if clauses.is_empty() {
        format!("all:{trimmed}")
    } else {
        clauses.join(" AND ")
    }
}

fn xml_child(node: roxmltree::Node<'_, '_>, tag: &str) -> Option<String> {
    node.children()
        .find(|n| n.has_tag_name(tag))
        .and_then(|n| n.text())
        .map(collapse_ws)
        .filter(|s| !s.is_empty())
}

fn parse_arxiv_atom(xml: &str) -> Result<Vec<SearchResult>, String> {
    let doc =
        roxmltree::Document::parse(xml).map_err(|e| format!("arxiv XML parse failed: {e}"))?;
    let mut out = Vec::new();
    for entry in doc.descendants().filter(|n| n.has_tag_name("entry")) {
        let Some(id) = xml_child(entry, "id") else {
            continue;
        };
        if id.contains("arxiv.org/api/errors") {
            return Err("arxiv API returned an error entry".into());
        }
        let Some(title) = xml_child(entry, "title") else {
            continue;
        };
        let summary = xml_child(entry, "summary").unwrap_or_default();
        let authors: Vec<String> = entry
            .children()
            .filter(|n| n.has_tag_name("author"))
            .filter_map(|a| xml_child(a, "name"))
            .take(4)
            .collect();
        let snip = if authors.is_empty() {
            summary
        } else {
            format!("[{}] {summary}", authors.join(", "))
        };
        out.push(make_res(
            "arxiv",
            title,
            id,
            snip,
            xml_child(entry, "published"),
        ));
    }
    Ok(out)
}

fn reconstruct_abstract(index: &serde_json::Map<String, Value>) -> String {
    let mut pairs: Vec<(usize, &str)> = index
        .iter()
        .flat_map(|(w, pos)| {
            pos.as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .map(move |p| (p as usize, w.as_str()))
        })
        .collect();
    pairs.sort_unstable_by_key(|&(pos, _)| pos);
    pairs
        .into_iter()
        .take(80)
        .map(|(_, w)| w)
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_html_tags(input: &str) -> String {
    let (mut out, mut in_tag) = (String::with_capacity(input.len()), false);
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_ws(&html_escape::decode_html_entities(&out))
}

fn parse_google_news_rss(xml: &str) -> Result<Vec<SearchResult>, String> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|e| format!("google news XML parse failed: {e}"))?;
    Ok(doc
        .descendants()
        .filter(|n| n.has_tag_name("item"))
        .take(15)
        .filter_map(|it| {
            let (title, link) = (xml_child(it, "title")?, xml_child(it, "link")?);
            let snip = xml_child(it, "source")
                .map(|s| format!("Source: {s}"))
                .unwrap_or_default();
            Some(make_res(
                "google news",
                title,
                link,
                snip,
                xml_child(it, "pubDate"),
            ))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_router_matches_ids_prefixes_and_ignores_negated_site() {
        let mut o = SearchOptions {
            query: "arxiv 2307.08691".into(),
            ..Default::default()
        };
        assert_eq!(
            match_public_intent(&o),
            vec![(PublicEngine::Arxiv, "2307.08691".into())]
        );
        o.query = "doi 10.48550/arXiv.1706.03762".into();
        assert_eq!(
            match_public_intent(&o),
            vec![(PublicEngine::OpenAlex, "10.48550/arXiv.1706.03762".into())]
        );
        o.query = "wiki Raft consensus".into();
        assert_eq!(
            match_public_intent(&o),
            vec![(PublicEngine::Wikipedia, "Raft consensus".into())]
        );
        o.query = "-site:wikipedia.org rust async".into();
        assert!(match_public_intent(&o).is_empty());
        o.query = "site:github.com/tokio-rs tokio select".into();
        assert_eq!(
            match_public_intent(&o),
            vec![(PublicEngine::GitHub, "tokio rs tokio select".into())]
        );
    }
}
