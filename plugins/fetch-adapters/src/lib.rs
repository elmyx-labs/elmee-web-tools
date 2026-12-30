//! Structured fetch adapters (GitHub Issues/PRs/RepoTree, StackExchange Q&A, arXiv HTML5)
//! and PDF text extraction (`pdftotext`). Depends ONLY on `elmee-web-tools-core` (receives `HtmlConverter` via DI).

use elmee_web_tools_core::markdown::normalize_markdown;
use elmee_web_tools_core::rank::truncate_chars;
use elmee_web_tools_core::traits::{BoxFuture, FetchAdapter, HtmlConverter, PdfExtractor};
use elmee_web_tools_core::types::FetchedDoc;
use elmee_web_tools_core::{
    env_key, jarr, ji64, jstr, ju64, read_body_capped, send_with_safe_redirects,
};
use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

const MAX_API_JSON_BYTES: usize = 2 * 1024 * 1024;
const MAX_BODY_BYTES: usize = 5 * 1024 * 1024;
const MAX_PDF_TEXT_BYTES: usize = 2 * 1024 * 1024;

pub fn default_adapters(html: Arc<dyn HtmlConverter>) -> Vec<Arc<dyn FetchAdapter>> {
    vec![
        Arc::new(GitHubAdapter),
        Arc::new(StackExchangeAdapter {
            html: Arc::clone(&html),
        }),
        Arc::new(ArxivHtmlAdapter { html }),
    ]
}

// ── GitHub Adapter ──────────────────────────────────────────────────────────

pub struct GitHubAdapter;

impl FetchAdapter for GitHubAdapter {
    fn name(&self) -> &'static str {
        "github"
    }

    fn try_fetch<'a>(
        &'a self,
        client: &'a Client,
        raw_url: &'a str,
        timeout: Duration,
        _allow_private: bool,
    ) -> BoxFuture<'a, Option<(FetchedDoc, bool)>> {
        Box::pin(async move {
            let u = Url::parse(raw_url).ok()?;
            let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
            let host = host.strip_prefix("www.").unwrap_or(&host);
            if host != "github.com" {
                return None;
            }
            let target = parse_github_url(&u)?;
            let token = explicit_github_token().await;
            let tok = token.as_deref();
            let doc = match target {
                GhTarget::IssueOrPr {
                    owner,
                    repo,
                    num,
                    is_pr,
                } => {
                    fetch_gh_issue_pr(
                        client,
                        raw_url,
                        owner,
                        repo,
                        num,
                        is_pr,
                        u.fragment(),
                        tok,
                        timeout,
                    )
                    .await?
                }
                GhTarget::RepoOrTree {
                    owner,
                    repo,
                    git_ref,
                    path,
                } => {
                    fetch_gh_repo_tree(client, raw_url, owner, repo, git_ref, &path, tok, timeout)
                        .await?
                }
            };
            Some((doc, token.is_some()))
        })
    }
}

async fn explicit_github_token() -> Option<String> {
    if let Some(t) = env_key("GITHUB_TOKEN").or_else(|| env_key("GH_TOKEN")) {
        return Some(t);
    }
    if std::env::var("WEB_TOOLS_USE_GH_CLI")
        .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
        .unwrap_or(false)
        && let Ok((out, _)) = run_cmd_capped(
            "gh",
            &["auth".into(), "token".into()],
            None,
            4096,
            Duration::from_secs(3),
        )
        .await
    {
        let tok = String::from_utf8_lossy(&out).trim().to_string();
        if !tok.is_empty() {
            return Some(tok);
        }
    }
    None
}

enum GhTarget<'a> {
    IssueOrPr {
        owner: &'a str,
        repo: &'a str,
        num: u64,
        is_pr: bool,
    },
    RepoOrTree {
        owner: &'a str,
        repo: &'a str,
        git_ref: Option<&'a str>,
        path: String,
    },
}

fn parse_github_url(u: &Url) -> Option<GhTarget<'_>> {
    let segs: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() < 2 {
        return None;
    }
    let (owner, repo) = (segs[0], segs[1]);
    if matches!(
        owner,
        "topics"
            | "search"
            | "explore"
            | "settings"
            | "orgs"
            | "users"
            | "marketplace"
            | "sponsors"
            | "features"
            | "about"
            | "login"
            | "join"
    ) {
        return None;
    }
    match segs.as_slice() {
        [_, _] if u.query().is_none() => Some(GhTarget::RepoOrTree {
            owner,
            repo,
            git_ref: None,
            path: String::new(),
        }),
        [_, _, "tree", git_ref, rest @ ..] if u.query().is_none() => Some(GhTarget::RepoOrTree {
            owner,
            repo,
            git_ref: Some(git_ref),
            path: rest.join("/"),
        }),
        [_, _, kind @ ("issues" | "pull"), num_s] => Some(GhTarget::IssueOrPr {
            owner,
            repo,
            num: num_s.parse().ok()?,
            is_pr: *kind == "pull",
        }),
        [
            _,
            _,
            "pull",
            num_s,
            "files" | "commits" | "checks" | "conversation",
        ] => Some(GhTarget::IssueOrPr {
            owner,
            repo,
            num: num_s.parse().ok()?,
            is_pr: true,
        }),
        _ => None,
    }
}

fn gh_api_url(segments: &[&str], query: &[(&str, &str)]) -> Option<String> {
    let mut u = Url::parse("https://api.github.com").ok()?;
    {
        let mut p = u.path_segments_mut().ok()?;
        for seg in segments {
            p.push(seg);
        }
    }
    if !query.is_empty() {
        let mut qp = u.query_pairs_mut();
        for &(k, v) in query {
            qp.append_pair(k, v);
        }
    }
    Some(u.to_string())
}

async fn gh_get(
    client: &Client,
    url: &str,
    accept: &str,
    tok: Option<&str>,
    timeout: Duration,
) -> Option<(u16, Vec<u8>)> {
    let mut req = client
        .get(url)
        .timeout(timeout)
        .header(ACCEPT, accept)
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(t) = tok {
        req = req.header(AUTHORIZATION, format!("Bearer {t}"));
    }
    let resp = req.send().await.ok()?;
    let st = resp.status().as_u16();
    if !resp.status().is_success() {
        return None;
    }
    Some((
        st,
        read_body_capped(resp, MAX_API_JSON_BYTES, url).await.ok()?,
    ))
}

fn date10(raw: &str) -> String {
    raw.chars().take(10).collect()
}

fn parse_anchor_id(fragment: Option<&str>) -> Option<(bool, u64)> {
    let f = fragment?.trim();
    if let Some(id) = f.strip_prefix("issuecomment-") {
        return Some((false, id.parse().ok()?));
    }
    if let Some(id) = f.strip_prefix("discussion_r") {
        return Some((true, id.parse().ok()?));
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn fetch_gh_issue_pr(
    client: &Client,
    raw_url: &str,
    owner: &str,
    repo: &str,
    num: u64,
    is_pr: bool,
    anchor: Option<&str>,
    tok: Option<&str>,
    timeout: Duration,
) -> Option<FetchedDoc> {
    let (num_s, acc) = (num.to_string(), "application/vnd.github+json");
    let main_u = gh_api_url(
        &[
            "repos",
            owner,
            repo,
            if is_pr { "pulls" } else { "issues" },
            &num_s,
        ],
        &[],
    )?;
    let comm_u = gh_api_url(
        &["repos", owner, repo, "issues", &num_s, "comments"],
        &[("per_page", "30")],
    )?;
    let (main_r, comm_r, rev_r, files_r) = if is_pr {
        let rev_u = gh_api_url(
            &["repos", owner, repo, "pulls", &num_s, "comments"],
            &[("per_page", "30")],
        )?;
        let files_u = gh_api_url(
            &["repos", owner, repo, "pulls", &num_s, "files"],
            &[("per_page", "30")],
        )?;
        tokio::join!(
            gh_get(client, &main_u, acc, tok, timeout),
            gh_get(client, &comm_u, acc, tok, timeout),
            gh_get(client, &rev_u, acc, tok, timeout),
            gh_get(client, &files_u, acc, tok, timeout)
        )
    } else {
        let (a, b) = tokio::join!(
            gh_get(client, &main_u, acc, tok, timeout),
            gh_get(client, &comm_u, acc, tok, timeout)
        );
        (a, b, None, None)
    };

    let (status, main_bytes) = main_r?;
    let item: Value = serde_json::from_slice(&main_bytes).ok()?;
    let to_vec = |r: Option<(u16, Vec<u8>)>| -> Vec<Value> {
        r.and_then(|(_, b)| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    };
    let (mut comments, mut reviews, files) = (to_vec(comm_r), to_vec(rev_r), to_vec(files_r));

    if let Some((is_rev, cid)) = parse_anchor_id(anchor) {
        let list = if is_rev { &mut reviews } else { &mut comments };
        if !list.iter().any(|c| ju64(c, "id") == Some(cid)) {
            let cid_s = cid.to_string();
            if let Some(u) = gh_api_url(
                &[
                    "repos",
                    owner,
                    repo,
                    if is_rev { "pulls" } else { "issues" },
                    "comments",
                    &cid_s,
                ],
                &[],
            ) && let Some((_, b)) = gh_get(client, &u, acc, tok, timeout).await
                && let Ok(c) = serde_json::from_slice::<Value>(&b)
            {
                list.insert(0, c);
            }
        }
    }

    let title = jstr(&item, "title").unwrap_or("GitHub");
    let merged = item.get("merged").and_then(Value::as_bool).unwrap_or(false)
        || item.get("merged_at").is_some_and(|v| !v.is_null());
    let state = if merged {
        "merged"
    } else if item.get("draft").and_then(Value::as_bool).unwrap_or(false) {
        "draft"
    } else {
        jstr(&item, "state").unwrap_or("open")
    };
    let author = jstr(&item, "/user/login").unwrap_or("unknown");
    let created = jstr(&item, "created_at").map(date10).unwrap_or_default();
    let total_c = ju64(&item, "comments").unwrap_or(comments.len() as u64);
    let labels: Vec<&str> = jarr(&item, "labels")
        .iter()
        .filter_map(|l| jstr(l, "name"))
        .collect();

    let mut md = format!(
        "# {title} ({owner}/{repo} {} #{num})\n\nState: `{state}` | Author: `@{author}`",
        if is_pr { "PR" } else { "Issue" }
    );
    if !created.is_empty() {
        md.push_str(&format!(" | Created: {created}"));
    }
    if is_pr {
        if let (Some(b), Some(h)) = (jstr(&item, "/base/ref"), jstr(&item, "/head/ref")) {
            md.push_str(&format!(" | `{b}` ← `{h}`"));
        }
        if let (Some(a), Some(d), Some(cf)) = (
            ju64(&item, "additions"),
            ju64(&item, "deletions"),
            ju64(&item, "changed_files"),
        ) {
            md.push_str(&format!(" | +{a}/-{d} ({cf} files)"));
        }
    }
    if !labels.is_empty() {
        md.push_str(&format!(" | Labels: {}", labels.join(", ")));
    }
    md.push_str("\n\n");

    if let Some((is_rev, cid)) = parse_anchor_id(anchor)
        && let Some(c) = (if is_rev { &reviews } else { &comments })
            .iter()
            .find(|c| ju64(c, "id") == Some(cid))
    {
        md.push_str(&format!(
            "## Anchored Comment (#{})\n\n",
            anchor.unwrap_or_default()
        ));
        push_comment(&mut md, c);
    }
    if let Some(body) = jstr(&item, "body") {
        md.push_str(&format!("{body}\n\n"));
    }
    if !files.is_empty() {
        md.push_str(&format!("## Changed Files ({})\n\n", files.len()));
        for f in files.iter().take(30) {
            if let Some(n) = jstr(f, "filename") {
                md.push_str(&format!(
                    "- `{n}` ({}, +{}/-{})\n",
                    jstr(f, "status").unwrap_or("modified"),
                    ju64(f, "additions").unwrap_or(0),
                    ju64(f, "deletions").unwrap_or(0)
                ));
            }
        }
        md.push('\n');
    }
    if !reviews.is_empty() {
        md.push_str(&format!("## Review Comments ({})\n\n", reviews.len()));
        reviews.iter().for_each(|c| push_comment(&mut md, c));
    }
    if !comments.is_empty() {
        let heading = if total_c > comments.len() as u64 {
            format!("showing first {} of {total_c}", comments.len())
        } else {
            comments.len().to_string()
        };
        md.push_str(&format!("## Comments ({heading})\n\n"));
        comments.iter().for_each(|c| push_comment(&mut md, c));
    }

    let mut doc = FetchedDoc::new(
        raw_url,
        raw_url,
        status,
        "text/markdown (github-api)",
        normalize_markdown(&md),
        String::from_utf8_lossy(&main_bytes).into_owned(),
    );
    doc.title = Some(format!("{title} · {owner}/{repo} #{num}"));
    doc.author = Some(format!("@{author}"));
    doc.published = (!created.is_empty()).then_some(created);
    Some(doc)
}

fn push_comment(md: &mut String, c: &Value) {
    let Some(body) = jstr(c, "body") else { return };
    let loc = jstr(c, "path")
        .map(|p| {
            let ln = ju64(c, "line")
                .or_else(|| ju64(c, "original_line"))
                .map(|n| format!(":{n}"))
                .unwrap_or_default();
            format!(" on `{p}{ln}`")
        })
        .unwrap_or_default();
    md.push_str(&format!(
        "### @{} ({}){loc}\n\n{body}\n\n",
        jstr(c, "/user/login").unwrap_or("unknown"),
        jstr(c, "created_at").map(date10).unwrap_or_default()
    ));
}

#[allow(clippy::too_many_arguments)]
async fn fetch_gh_repo_tree(
    client: &Client,
    raw_url: &str,
    owner: &str,
    repo: &str,
    git_ref: Option<&str>,
    path: &str,
    tok: Option<&str>,
    timeout: Duration,
) -> Option<FetchedDoc> {
    let acc = "application/vnd.github+json";
    let mut segs: Vec<&str> = vec!["repos", owner, repo, "contents"];
    segs.extend(path.split('/').filter(|s| !s.is_empty()));
    let query: Vec<(&str, &str)> = git_ref.map(|r| vec![("ref", r)]).unwrap_or_default();
    let contents_u = gh_api_url(&segs, &query)?;

    let (meta_r, cont_r, readme_r) = if git_ref.is_none() {
        let repo_u = gh_api_url(&["repos", owner, repo], &[])?;
        let readme_u = gh_api_url(&["repos", owner, repo, "readme"], &[])?;
        tokio::join!(
            gh_get(client, &repo_u, acc, tok, timeout),
            gh_get(client, &contents_u, acc, tok, timeout),
            gh_get(
                client,
                &readme_u,
                "application/vnd.github.raw+json",
                tok,
                timeout
            )
        )
    } else {
        (
            None,
            gh_get(client, &contents_u, acc, tok, timeout).await,
            None,
        )
    };

    let (status, bytes) = cont_r?;
    let mut entries: Vec<Value> = serde_json::from_slice(&bytes).ok()?;
    entries.sort_by(|a, b| {
        (jstr(a, "type") != Some("dir"))
            .cmp(&(jstr(b, "type") != Some("dir")))
            .then_with(|| {
                jstr(a, "name")
                    .unwrap_or("")
                    .cmp(jstr(b, "name").unwrap_or(""))
            })
    });

    let mut md = match git_ref {
        Some(r) if path.is_empty() => format!("# {owner}/{repo} @ `{r}`\n\n"),
        Some(r) => format!("# {owner}/{repo}/{path} @ `{r}`\n\n"),
        None => format!("# {owner}/{repo}\n\n"),
    };
    let mut desc = None;
    if let Some((_, mb)) = meta_r
        && let Ok(mv) = serde_json::from_slice::<Value>(&mb)
    {
        if let Some(d) = jstr(&mv, "description") {
            desc = Some(d.into());
            md.push_str(&format!("{d}\n\n"));
        }
        let mut bits = Vec::new();
        if let Some(l) = jstr(&mv, "language") {
            bits.push(format!("Language: `{l}`"));
        }
        if let Some(s) = ju64(&mv, "stargazers_count") {
            bits.push(format!("Stars: {s}"));
        }
        if let Some(b) = jstr(&mv, "default_branch") {
            bits.push(format!("Default branch: `{b}`"));
        }
        if let Some(l) = jstr(&mv, "/license/spdx_id") {
            bits.push(format!("License: `{l}`"));
        }
        if !bits.is_empty() {
            md.push_str(&format!("{}\n\n", bits.join(" | ")));
        }
    }
    md.push_str("## Files\n\n");
    for e in entries.iter().take(120) {
        let Some(name) = jstr(e, "name") else {
            continue;
        };
        let (dir, url, sz) = (
            jstr(e, "type") == Some("dir"),
            jstr(e, "html_url").unwrap_or(""),
            ju64(e, "size").unwrap_or(0),
        );
        match (dir, url.is_empty()) {
            (true, false) => md.push_str(&format!("- [{name}/]({url})\n")),
            (true, true) => md.push_str(&format!("- {name}/\n")),
            (false, false) => md.push_str(&format!("- [{name}]({url}) ({sz} B)\n")),
            (false, true) => md.push_str(&format!("- {name} ({sz} B)\n")),
        }
    }
    if let Some((_, rb)) = readme_r {
        let t = String::from_utf8_lossy(&rb);
        if !t.trim().is_empty() {
            md.push_str(&format!("\n## README\n\n{}\n", t.trim()));
        }
    }

    let mut doc = FetchedDoc::new(
        raw_url,
        raw_url,
        status,
        "text/markdown (github-api)",
        normalize_markdown(&md),
        String::from_utf8_lossy(&bytes).into_owned(),
    );
    doc.title = Some(format!("{owner}/{repo}"));
    doc.description = desc;
    doc.author = Some(format!("@{owner}"));
    Some(doc)
}

// ── StackExchange Adapter ───────────────────────────────────────────────────

pub struct StackExchangeAdapter {
    html: Arc<dyn HtmlConverter>,
}

fn stackexchange_site(host: &str) -> Option<&str> {
    match host {
        "stackoverflow.com" => Some("stackoverflow"),
        "superuser.com" => Some("superuser"),
        "serverfault.com" => Some("serverfault"),
        "askubuntu.com" => Some("askubuntu"),
        "mathoverflow.net" => Some("mathoverflow"),
        "stackapps.com" => Some("stackapps"),
        other => other
            .strip_suffix(".stackexchange.com")
            .filter(|s| !s.is_empty() && !s.contains('.')),
    }
}

impl FetchAdapter for StackExchangeAdapter {
    fn name(&self) -> &'static str {
        "stackexchange"
    }

    fn try_fetch<'a>(
        &'a self,
        client: &'a Client,
        raw_url: &'a str,
        timeout: Duration,
        _allow_private: bool,
    ) -> BoxFuture<'a, Option<(FetchedDoc, bool)>> {
        Box::pin(async move {
            let u = Url::parse(raw_url).ok()?;
            let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
            let site = stackexchange_site(host.strip_prefix("www.").unwrap_or(&host))?;
            let segs: Vec<&str> = u.path_segments()?.filter(|s| !s.is_empty()).collect();
            if segs.len() < 2 || !matches!(segs[0], "questions" | "q") {
                return None;
            }
            let qid: u64 = segs[1].parse().ok()?;
            let q_u = format!(
                "https://api.stackexchange.com/2.3/questions/{qid}?order=desc&sort=activity&site={site}&filter=withbody"
            );
            let a_u = format!(
                "https://api.stackexchange.com/2.3/questions/{qid}/answers?order=desc&sort=votes&site={site}&filter=withbody&pagesize=8"
            );
            let (q_r, a_r) = tokio::join!(
                client.get(&q_u).timeout(timeout).send(),
                client.get(&a_u).timeout(timeout).send()
            );
            let q_resp = q_r.ok()?;
            let status = q_resp.status().as_u16();
            if !q_resp.status().is_success() {
                return None;
            }
            let q_bytes = read_body_capped(q_resp, MAX_API_JSON_BYTES, &q_u)
                .await
                .ok()?;
            let q_json: Value = serde_json::from_slice(&q_bytes).ok()?;
            let q = q_json.pointer("/items/0")?;
            let answers: Vec<Value> = match a_r {
                Ok(r) if r.status().is_success() => read_body_capped(r, MAX_API_JSON_BYTES, &a_u)
                    .await
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .map(|v| jarr(&v, "items").to_vec())
                    .unwrap_or_default(),
                _ => Vec::new(),
            };

            let title = html_escape::decode_html_entities(jstr(q, "title").unwrap_or("Question"))
                .into_owned();
            let tags: Vec<&str> = jarr(q, "tags").iter().filter_map(Value::as_str).collect();
            let mut md = format!("# {title}\n\nScore: {}", ji64(q, "score"));
            if !tags.is_empty() {
                md.push_str(&format!(" | Tags: {}", tags.join(", ")));
            }
            md.push_str(&format!(
                "\n\n{}\n\n",
                self.html
                    .html_to_markdown(jstr(q, "body").unwrap_or(""), Some(raw_url), 200, false)
                    .markdown
            ));
            if !answers.is_empty() {
                md.push_str(&format!("## Answers ({})\n\n", answers.len()));
                for (i, a) in answers.iter().enumerate() {
                    let acc = if a
                        .get("is_accepted")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        " [Accepted]"
                    } else {
                        ""
                    };
                    md.push_str(&format!(
                        "### Answer {} (score {}){acc}\n\n{}\n\n",
                        i + 1,
                        ji64(a, "score"),
                        self.html
                            .html_to_markdown(
                                jstr(a, "body").unwrap_or(""),
                                Some(raw_url),
                                200,
                                false
                            )
                            .markdown
                    ));
                }
            }
            let mut doc = FetchedDoc::new(
                raw_url,
                raw_url,
                status,
                "text/markdown (stackexchange-api)",
                normalize_markdown(&md),
                String::from_utf8_lossy(&q_bytes).into_owned(),
            );
            doc.title = Some(title);
            Some((doc, false))
        })
    }
}

// ── arXiv HTML5 Adapter ─────────────────────────────────────────────────────

pub struct ArxivHtmlAdapter {
    html: Arc<dyn HtmlConverter>,
}

pub fn arxiv_html_url(raw_url: &str) -> Option<String> {
    let u = Url::parse(raw_url).ok()?;
    let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    if host != "arxiv.org" && !host.ends_with(".arxiv.org") {
        return None;
    }
    let id = u
        .path()
        .strip_prefix("/pdf/")?
        .trim_end_matches(".pdf")
        .trim_matches('/');
    (!id.is_empty()).then(|| format!("https://arxiv.org/html/{id}"))
}

impl FetchAdapter for ArxivHtmlAdapter {
    fn name(&self) -> &'static str {
        "arxiv-html"
    }

    fn try_fetch<'a>(
        &'a self,
        client: &'a Client,
        raw_url: &'a str,
        timeout: Duration,
        allow_private: bool,
    ) -> BoxFuture<'a, Option<(FetchedDoc, bool)>> {
        Box::pin(async move {
            let html_url = arxiv_html_url(raw_url)?;
            let (resp, final_url) = send_with_safe_redirects(
                client,
                &html_url,
                timeout,
                allow_private,
                &[(ACCEPT.as_str(), "text/html, */*;q=0.1")],
            )
            .await
            .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let status = resp.status().as_u16();
            let raw_ct = resp
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let bytes = read_body_capped(resp, MAX_BODY_BYTES, &final_url)
                .await
                .ok()?;
            let body = self.html.decode_bytes(&bytes, raw_ct.as_deref());
            let page = self
                .html
                .html_to_markdown(&body, Some(&final_url), status, false);
            if page.markdown.chars().count() < 200 {
                return None;
            }
            let raw_body = if body.len() > 200_000 {
                truncate_chars(&body, 200_000)
            } else {
                body
            };
            let mut doc = FetchedDoc::new(
                raw_url,
                final_url,
                status,
                "text/html (arxiv-html)",
                page.markdown,
                raw_body,
            );
            doc.title = page.title;
            doc.description = page.description;
            doc.author = page.author;
            doc.published = page.published;
            doc.js_hint = page.js_hint;
            doc.rewritten_from = Some(raw_url.into());
            Some((doc, false))
        })
    }
}

// ── PDF Extractor (`pdftotext`) ─────────────────────────────────────────────

pub struct PdftotextExtractor;

impl PdfExtractor for PdftotextExtractor {
    fn extract<'a>(
        &'a self,
        pdf_bytes: Vec<u8>,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let args = vec![
                "-enc".into(),
                "UTF-8".into(),
                "-nopgbrk".into(),
                "-".into(),
                "-".into(),
            ];
            let (out, truncated) = run_cmd_capped("pdftotext", &args, Some(pdf_bytes), MAX_PDF_TEXT_BYTES, timeout.min(Duration::from_secs(20)))
                .await
                .map_err(|e| if e.contains("No such file") { "PDF detected, but `pdftotext` is not installed (install `poppler` / `poppler-utils`)".into() } else { e })?;
            let mut md = normalize_markdown(&String::from_utf8_lossy(&out));
            if truncated {
                md.push_str("\n\n[PDF text truncated at 2 MiB extraction cap]");
            }
            Ok(md)
        })
    }
}

async fn run_cmd_capped(
    bin: &str,
    args: &[String],
    stdin_bytes: Option<Vec<u8>>,
    max_stdout: usize,
    timeout: Duration,
) -> Result<(Vec<u8>, bool), String> {
    let (bin, args) = (bin.to_string(), args.to_vec());
    tokio::task::spawn_blocking(move || {
        let mut child = Command::new(&bin)
            .args(&args)
            .env("GH_PROMPT_DISABLED", "1")
            .stdin(if stdin_bytes.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("failed spawning `{bin}`: {e}"))?;

        let mut stdout = child.stdout.take().ok_or("missing stdout")?;
        let mut stderr = child.stderr.take().ok_or("missing stderr")?;
        let out_h = std::thread::spawn(move || {
            let (mut buf, mut trunc, mut chunk) = (Vec::new(), false, [0u8; 8192]);
            while let Ok(n) = stdout.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                if buf.len() < max_stdout {
                    let take = (max_stdout - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    trunc |= take < n;
                } else {
                    trunc = true;
                }
            }
            (buf, trunc)
        });
        let err_h = std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = stderr.by_ref().take(64 * 1024).read_to_end(&mut b);
            b
        });
        if let Some(data) = stdin_bytes
            && let Some(mut s) = child.stdin.take()
        {
            let _ = s.write_all(&data);
        }
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_h.join();
                    let _ = err_h.join();
                    return Err(format!("`{bin}` timed out after {}s", timeout.as_secs()));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(e) => return Err(format!("`{bin}` wait failed: {e}")),
            }
        };
        let (out, trunc) = out_h.join().unwrap_or_default();
        let err = err_h.join().unwrap_or_default();
        if !status.success() {
            return Err(format!(
                "`{bin}` exited with {status}: {}",
                String::from_utf8_lossy(&err).trim()
            ));
        }
        Ok((out, trunc))
    })
    .await
    .map_err(|e| format!("command task panicked: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_stackexchange_and_arxiv_targets() {
        assert_eq!(
            stackexchange_site("stackoverflow.com"),
            Some("stackoverflow")
        );
        assert_eq!(stackexchange_site("unix.stackexchange.com"), Some("unix"));
        assert_eq!(
            arxiv_html_url("https://arxiv.org/pdf/2307.08691.pdf").as_deref(),
            Some("https://arxiv.org/html/2307.08691")
        );
        assert!(matches!(
            parse_github_url(&Url::parse("https://github.com/org/repo/pull/42/files").unwrap()),
            Some(GhTarget::IssueOrPr {
                num: 42,
                is_pr: true,
                ..
            })
        ));
        assert!(parse_github_url(&Url::parse("https://github.com/topics/rust").unwrap()).is_none());
        let encoded = gh_api_url(
            &["repos", "o", "r", "contents", "a?b#c"],
            &[("ref", "v1&x=2")],
        )
        .unwrap();
        assert!(encoded.contains("a%3Fb%23c") && encoded.contains("ref=v1%26x%3D2"));
    }
}
