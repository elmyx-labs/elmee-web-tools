use crate::types::{FetchedDoc, SearchOptions, SearchResult};
use reqwest::Client;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Default)]
pub struct ProviderOutcome {
    pub backend_label: String,
    pub results: Vec<SearchResult>,
    pub instant_answer: Option<String>,
    pub degraded: Vec<String>,
    /// True if the upstream endpoint answered cleanly (even with 0 results).
    pub reachable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderRole {
    /// Zero-quota public REST/RSS APIs + precision intent router (`arxiv`, `doi`, `wiki`, `site:*`).
    Public,
    /// Self-hosted SearXNG-compatible JSON metasearch endpoint (`SEARXNG_URL`).
    Searxng,
    /// Keyed official / AI-native search APIs (`serper`, `brave`, `kagi`, `google`, `exa`, `tavily`).
    Keyed,
}

/// Universal contract for search provider plugins (`plugins/search-*`).
pub trait SearchProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn role(&self) -> ProviderRole;

    /// Optional backend names accepted by `-b <name>` (in addition to `id()`).
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// Cache key discriminator (e.g. configured endpoint URL) so switching endpoints never collides.
    fn cache_discriminator(&self) -> String {
        String::new()
    }

    /// Optional high-precision intent match (zero-quota direct API route before general search).
    fn search_intent<'a>(
        &'a self,
        _client: &'a Client,
        _opts: &'a SearchOptions,
        _effective_query: &'a str,
    ) -> BoxFuture<'a, Option<ProviderOutcome>> {
        Box::pin(async { None })
    }

    /// Executes a search against this provider (or specific named sub-provider when `explicit` is `Some`).
    fn search<'a>(
        &'a self,
        client: &'a Client,
        opts: &'a SearchOptions,
        effective_query: &'a str,
        explicit: Option<&'a str>,
    ) -> BoxFuture<'a, Result<ProviderOutcome, String>>;
}

#[derive(Debug, Clone, Default)]
pub struct ParsedHtml {
    pub title: Option<String>,
    pub description: Option<String>,
    pub author: Option<String>,
    pub published: Option<String>,
    pub markdown: String,
    pub js_hint: Option<String>,
}

/// Universal contract for HTML decoding & HTML-to-Markdown conversion (`plugins/fetch-html`).
pub trait HtmlConverter: Send + Sync {
    fn decode_bytes(&self, bytes: &[u8], content_type_header: Option<&str>) -> String;
    fn html_to_markdown(
        &self,
        html: &str,
        base_url: Option<&str>,
        status: u16,
        cf_mitigated: bool,
    ) -> ParsedHtml;
}

/// Universal contract for structured URL fetch adapters (`plugins/fetch-adapters`: GitHub, StackExchange, arXiv HTML5).
pub trait FetchAdapter: Send + Sync {
    fn name(&self) -> &'static str;

    /// Returns `Some((doc, authenticated))` when this adapter handles `raw_url`.
    /// Authenticated responses are never persisted to the shared disk cache.
    fn try_fetch<'a>(
        &'a self,
        client: &'a Client,
        raw_url: &'a str,
        timeout: Duration,
        allow_private: bool,
    ) -> BoxFuture<'a, Option<(FetchedDoc, bool)>>;
}

/// Universal contract for extracting Markdown text from PDF bytes (`plugins/fetch-adapters`).
pub trait PdfExtractor: Send + Sync {
    fn extract<'a>(
        &'a self,
        pdf_bytes: Vec<u8>,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<String, String>>;
}
