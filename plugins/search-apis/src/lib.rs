//! Keyed official & AI-native search API providers plugin (6 mainstream backends):
//! Serper, Brave, Kagi, Exa, Tavily, and Google Custom Search.

use elmee_web_tools_core::traits::{BoxFuture, ProviderOutcome, ProviderRole, SearchProvider};
use elmee_web_tools_core::types::{SearchCategory, SearchOptions, SearchResult, TimeRange};
use elmee_web_tools_core::{
    check_http_status, env_key, jarr, jstr, ju64, map_req_err, pace, read_text_capped,
    sanitize_lang, url_query,
};
use reqwest::Client;
use serde_json::{Value, json};
use std::time::Duration;

pub struct KeyedApisProvider;

impl SearchProvider for KeyedApisProvider {
    fn id(&self) -> &'static str {
        "apis"
    }

    fn role(&self) -> ProviderRole {
        ProviderRole::Keyed
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["serper", "brave", "kagi", "exa", "tavily", "google"]
    }

    fn search<'a>(
        &'a self,
        client: &'a Client,
        opts: &'a SearchOptions,
        effective_query: &'a str,
        explicit: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ProviderOutcome, String>> {
        Box::pin(async move {
            if let Some(name) = explicit.filter(|&s| s != "apis") {
                let p = KeyedProvider::parse(name)?;
                let results =
                    query_one(client, p, opts, query_for(p, opts, effective_query)).await?;
                return Ok(ProviderOutcome {
                    backend_label: p.name().into(),
                    results,
                    instant_answer: None,
                    degraded: Vec::new(),
                    reachable: true,
                });
            }
            let mut degraded = Vec::new();
            let mut last_err = None;
            for &p in KeyedProvider::ALL.iter().filter(|p| p.is_configured()) {
                match query_one(client, p, opts, query_for(p, opts, effective_query)).await {
                    Ok(results) if !results.is_empty() => {
                        return Ok(ProviderOutcome {
                            backend_label: p.name().into(),
                            results,
                            instant_answer: None,
                            degraded,
                            reachable: true,
                        });
                    }
                    Ok(_) => {}
                    Err(e) => {
                        degraded.push(e.clone());
                        last_err = Some(e);
                    }
                }
            }
            if let Some(e) = last_err {
                Err(e)
            } else {
                Ok(ProviderOutcome {
                    degraded,
                    ..Default::default()
                })
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyedProvider {
    Serper,
    Brave,
    Kagi,
    Exa,
    Tavily,
    Google,
}

impl KeyedProvider {
    const ALL: &'static [Self] = &[
        Self::Serper,
        Self::Brave,
        Self::Kagi,
        Self::Exa,
        Self::Tavily,
        Self::Google,
    ];

    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "serper" => Ok(Self::Serper),
            "brave" => Ok(Self::Brave),
            "kagi" => Ok(Self::Kagi),
            "exa" => Ok(Self::Exa),
            "tavily" => Ok(Self::Tavily),
            "google" => Ok(Self::Google),
            other => Err(format!("unknown keyed API backend '{other}'")),
        }
    }

    fn meta(self) -> (&'static str, &'static str) {
        match self {
            Self::Serper => ("serper", "SERPER_API_KEY"),
            Self::Brave => ("brave", "BRAVE_API_KEY"),
            Self::Kagi => ("kagi", "KAGI_API_KEY"),
            Self::Exa => ("exa", "EXA_API_KEY"),
            Self::Tavily => ("tavily", "TAVILY_API_KEY"),
            Self::Google => ("google", "GOOGLE_API_KEY"),
        }
    }

    fn name(self) -> &'static str {
        self.meta().0
    }

    fn is_configured(self) -> bool {
        match self {
            Self::Google => {
                env_key("GOOGLE_API_KEY").is_some() && env_key("GOOGLE_CSE_CX").is_some()
            }
            other => env_key(other.meta().1).is_some(),
        }
    }
}

fn query_for<'a>(p: KeyedProvider, opts: &'a SearchOptions, eff_q: &'a str) -> &'a str {
    if !opts.include_domains.is_empty() && matches!(p, KeyedProvider::Exa | KeyedProvider::Tavily) {
        opts.query.trim()
    } else {
        eff_q
    }
}

struct ItemMap<'a>(&'a str, &'a str, &'a str, &'a str, &'a str);

async fn query_one(
    client: &Client,
    p: KeyedProvider,
    opts: &SearchOptions,
    query: &str,
) -> Result<Vec<SearchResult>, String> {
    let name = p.name();
    if let Some(rem) = pace::cooldown_remaining(name) {
        return Err(format!(
            "{name} is cooling down after recent rate limit ({rem}s remaining)"
        ));
    }
    let lim = opts.limit.clamp(5, 20);
    let (lim_s, page, is_news) = (
        lim.to_string(),
        opts.page.max(1),
        opts.category == SearchCategory::News,
    );
    let lang = opts
        .lang
        .as_deref()
        .map(sanitize_lang)
        .filter(|l| l != "all")
        .unwrap_or_default();

    match p {
        KeyedProvider::Serper => {
            let key = req_key("SERPER_API_KEY", name)?;
            let ep = if is_news {
                "https://google.serper.dev/news"
            } else {
                "https://google.serper.dev/search"
            };
            let mut body = json!({ "q": query, "num": lim, "page": page });
            if !lang.is_empty() {
                body["hl"] = json!(lang);
            }
            if let Some(tr) = opts.time_range {
                body["tbs"] = json!(match tr {
                    TimeRange::Day => "qdr:d",
                    TimeRange::Week => "qdr:w",
                    TimeRange::Month => "qdr:m",
                    TimeRange::Year => "qdr:y",
                });
            }
            let v = send_json(
                client.post(ep).header("X-API-KEY", key).json(&body),
                name,
                8,
            )
            .await?;
            Ok(map_items(
                &v,
                name,
                ItemMap(
                    if is_news { "/news" } else { "/organic" },
                    "link",
                    "title",
                    "snippet",
                    "date",
                ),
            ))
        }
        KeyedProvider::Brave => {
            let key = req_key("BRAVE_API_KEY", name)?;
            if page > 10 {
                return Ok(Vec::new());
            }
            let base = if is_news {
                "https://api.search.brave.com/res/v1/news/search"
            } else {
                "https://api.search.brave.com/res/v1/web/search"
            };
            let off = if page > 1 {
                (page - 1).to_string()
            } else {
                String::new()
            };
            let fresh = opts
                .time_range
                .map(|t| match t {
                    TimeRange::Day => "pd",
                    TimeRange::Week => "pw",
                    TimeRange::Month => "pm",
                    TimeRange::Year => "py",
                })
                .unwrap_or("");
            let u = url_query(
                base,
                &[
                    ("q", query),
                    ("count", &lim_s),
                    ("text_decorations", "false"),
                    ("offset", &off),
                    ("freshness", fresh),
                ],
            );
            let v = send_json(
                client
                    .get(&u)
                    .header("X-Subscription-Token", key)
                    .header("Accept", "application/json"),
                name,
                8,
            )
            .await?;
            let ptr = if !is_news && v.pointer("/web/results").is_some() {
                "/web/results"
            } else {
                "/results"
            };
            Ok(map_items(
                &v,
                name,
                ItemMap(ptr, "url", "title", "description", "age"),
            ))
        }
        KeyedProvider::Kagi => {
            let key = req_key("KAGI_API_KEY", name)?;
            let u = url_query(
                "https://kagi.com/api/v0/search",
                &[("q", query), ("limit", &lim_s)],
            );
            let v = send_json(
                client.get(&u).header("Authorization", format!("Bot {key}")),
                name,
                8,
            )
            .await?;
            let spec = ItemMap("/data", "url", "title", "snippet", "published");
            Ok(jarr(&v, "/data")
                .iter()
                .filter(|it| ju64(it, "t") == Some(0))
                .filter_map(|it| item_to_res(it, name, &spec))
                .enumerate()
                .map(|(i, mut r)| {
                    r.score = 1.0 / (i as f64 + 1.0);
                    r
                })
                .collect())
        }
        KeyedProvider::Google => {
            let (key, cx) = (
                req_key("GOOGLE_API_KEY", name)?,
                req_key("GOOGLE_CSE_CX", name)?,
            );
            if page > 10 {
                return Ok(Vec::new());
            }
            let (num, start) = (
                opts.limit.clamp(1, 10).to_string(),
                ((page - 1) * 10 + 1).to_string(),
            );
            let dr = opts
                .time_range
                .map(|t| match t {
                    TimeRange::Day => "d1",
                    TimeRange::Week => "w1",
                    TimeRange::Month => "m1",
                    TimeRange::Year => "y1",
                })
                .unwrap_or("");
            let u = url_query(
                "https://www.googleapis.com/customsearch/v1",
                &[
                    ("key", &key),
                    ("cx", &cx),
                    ("q", query),
                    ("num", &num),
                    ("start", &start),
                    ("dateRestrict", dr),
                ],
            );
            let v = send_json(client.get(&u), name, 8).await?;
            Ok(map_items(
                &v,
                name,
                ItemMap("/items", "link", "title", "snippet", ""),
            ))
        }
        KeyedProvider::Tavily => {
            let key = req_key("TAVILY_API_KEY", name)?;
            let mut body = json!({ "query": query, "max_results": lim, "search_depth": "basic", "topic": if is_news { "news" } else { "general" } });
            if !opts.include_domains.is_empty() {
                body["include_domains"] = json!(opts.include_domains);
            }
            if !opts.exclude_domains.is_empty() {
                body["exclude_domains"] = json!(opts.exclude_domains);
            }
            if let Some(tr) = opts.time_range {
                if is_news {
                    body["days"] = json!(match tr {
                        TimeRange::Day => 1,
                        TimeRange::Week => 7,
                        TimeRange::Month => 30,
                        TimeRange::Year => 365,
                    });
                } else {
                    body["time_range"] = json!(tr.as_searx_str());
                }
            }
            let v = send_json(
                client
                    .post("https://api.tavily.com/search")
                    .header("Authorization", format!("Bearer {key}"))
                    .json(&body),
                name,
                9,
            )
            .await?;
            Ok(map_items(
                &v,
                name,
                ItemMap("/results", "url", "title", "content", "published_date"),
            ))
        }
        KeyedProvider::Exa => {
            let key = req_key("EXA_API_KEY", name)?;
            let mut body = json!({ "query": query, "numResults": lim, "type": "auto" });
            if opts.highlights_count > 0 {
                body["contents"] =
                    json!({ "highlights": { "numSentences": 3, "highlightsPerUrl": 2 } });
            }
            if !opts.include_domains.is_empty() {
                body["includeDomains"] = json!(opts.include_domains);
            }
            if !opts.exclude_domains.is_empty() {
                body["excludeDomains"] = json!(opts.exclude_domains);
            }
            let v = send_json(
                client
                    .post("https://api.exa.ai/search")
                    .header("x-api-key", key)
                    .json(&body),
                name,
                9,
            )
            .await?;
            Ok(jarr(&v, "/results")
                .iter()
                .enumerate()
                .filter_map(|(i, it)| {
                    let url = jstr(it, "url")?.to_string();
                    let highlights: Vec<String> = jarr(it, "highlights")
                        .iter()
                        .filter_map(|s| s.as_str().map(str::to_string))
                        .collect();
                    let snippet = highlights
                        .first()
                        .cloned()
                        .or_else(|| jstr(it, "text").map(|t| t.chars().take(400).collect()))
                        .unwrap_or_default();
                    Some(SearchResult {
                        title: jstr(it, "title").unwrap_or("").into(),
                        url,
                        snippet,
                        published: jstr(it, "publishedDate").map(str::to_string),
                        engines: vec![name.into()],
                        score: 1.0 / (i as f64 + 1.0),
                        highlights,
                    })
                })
                .collect())
        }
    }
}

fn req_key(env: &str, provider: &str) -> Result<String, String> {
    env_key(env).ok_or_else(|| format!("{env} is not set for `{provider}` backend"))
}

async fn send_json(
    req: reqwest::RequestBuilder,
    provider: &str,
    secs: u64,
) -> Result<Value, String> {
    let resp = req
        .timeout(Duration::from_secs(secs))
        .send()
        .await
        .map_err(|e| map_req_err(provider, e))?;
    check_http_status(provider, &resp)?;
    let text = read_text_capped(provider, resp).await?;
    serde_json::from_str(&text).map_err(|e| format!("{provider} JSON parse failed: {e}"))
}

fn item_to_res(it: &Value, engine: &str, spec: &ItemMap<'_>) -> Option<SearchResult> {
    Some(SearchResult {
        title: jstr(it, spec.2).unwrap_or("").into(),
        url: jstr(it, spec.1)?.into(),
        snippet: jstr(it, spec.3).unwrap_or("").into(),
        published: jstr(it, spec.4).map(str::to_string),
        engines: vec![engine.into()],
        score: it
            .get("score")
            .and_then(Value::as_f64)
            .filter(|&s| s > 0.0)
            .unwrap_or(0.0),
        highlights: Vec::new(),
    })
}

fn map_items(root: &Value, engine: &str, spec: ItemMap<'_>) -> Vec<SearchResult> {
    jarr(root, spec.0)
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            let mut r = item_to_res(it, engine, &spec)?;
            if r.score <= 0.0 {
                r.score = 1.0 / (i as f64 + 1.0);
            }
            Some(r)
        })
        .collect()
}
