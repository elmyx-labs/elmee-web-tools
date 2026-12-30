use crate::rank::truncate_chars;
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchCategory {
    General,
    Code,
    Science,
    News,
}

impl SearchCategory {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "general" | "web" | "all" => Ok(Self::General),
            "code" | "it" | "dev" | "docs" | "tech" => Ok(Self::Code),
            "science" | "papers" | "academic" | "arxiv" => Ok(Self::Science),
            "news" => Ok(Self::News),
            other => Err(format!(
                "unknown category '{other}' (expected: general, code, science, news)"
            )),
        }
    }

    pub fn as_searx_category(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Code => "it",
            Self::Science => "science",
            Self::News => "news",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeRange {
    Day,
    Week,
    Month,
    Year,
}

impl TimeRange {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "day" | "d" | "24h" => Ok(Self::Day),
            "week" | "w" | "7d" => Ok(Self::Week),
            "month" | "m" | "30d" => Ok(Self::Month),
            "year" | "y" | "365d" => Ok(Self::Year),
            other => Err(format!(
                "unknown time range '{other}' (expected: day, week, month, year)"
            )),
        }
    }

    pub fn as_searx_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub query: String,
    pub limit: usize,
    pub page: usize,
    pub category: SearchCategory,
    pub time_range: Option<TimeRange>,
    pub lang: Option<String>,
    pub include_domains: Vec<String>,
    pub exclude_domains: Vec<String>,
    pub highlights_count: usize,
    pub highlight_chars: usize,
    /// `"auto"`, `"searxng"`, `"public"`, or any registered provider name/alias.
    pub backend: String,
    pub no_cache: bool,
    pub json: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            query: String::new(),
            limit: 8,
            page: 1,
            category: SearchCategory::General,
            time_range: None,
            lang: None,
            include_domains: Vec::new(),
            exclude_domains: Vec::new(),
            highlights_count: 0,
            highlight_chars: 1_800,
            backend: "auto".into(),
            no_cache: false,
            json: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<String>,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highlights: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub query: String,
    pub backend: String,
    pub elapsed_ms: u128,
    pub cached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instant_answer: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub degraded: Vec<String>,
    pub results: Vec<SearchResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchSearchResponse {
    pub elapsed_ms: u128,
    pub total_unique_results: usize,
    pub duplicates_removed: usize,
    pub searches: Vec<SearchResponse>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchFormat {
    Markdown,
    Text,
    Raw,
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub format: FetchFormat,
    pub max_chars: usize,
    pub lines: Option<(usize, usize)>,
    pub find: Option<String>,
    pub query: Option<String>,
    pub section: Option<String>,
    pub outline_only: bool,
    pub timeout: Duration,
    pub no_cache: bool,
    pub exact_url: bool,
    pub raw_frame: bool,
    pub json: bool,
    pub batch_mode: bool,
    pub allow_private: bool,
    pub base_url: Option<String>,
    pub user_agent: Option<String>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            format: FetchFormat::Markdown,
            max_chars: 12_000,
            lines: None,
            find: None,
            query: None,
            section: None,
            outline_only: false,
            timeout: Duration::from_secs(15),
            no_cache: false,
            exact_url: false,
            raw_frame: false,
            json: false,
            batch_mode: false,
            allow_private: false,
            base_url: None,
            user_agent: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchedDoc {
    pub requested_url: String,
    pub final_url: String,
    pub status: u16,
    pub content_type: String,
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub published: Option<String>,
    pub markdown: String,
    pub raw_body: String,
    pub js_hint: Option<String>,
    #[serde(default)]
    pub rewritten_from: Option<String>,
    #[serde(skip)]
    pub from_cache: bool,
}

impl FetchedDoc {
    pub fn new(
        requested_url: &str,
        final_url: impl Into<String>,
        status: u16,
        content_type: &str,
        markdown: String,
        raw_body: String,
    ) -> Self {
        Self {
            requested_url: requested_url.to_string(),
            final_url: final_url.into(),
            status,
            content_type: content_type.to_string(),
            title: None,
            description: None,
            author: None,
            published: None,
            markdown,
            raw_body,
            js_hint: None,
            rewritten_from: None,
            from_cache: false,
        }
    }

    pub fn from_pdf(
        req: &str,
        final_url: impl Into<String>,
        status: u16,
        markdown: String,
        rewritten_from: Option<String>,
    ) -> Self {
        let mut doc = Self::new(
            req,
            final_url,
            status,
            "application/pdf (pdftotext)",
            markdown.clone(),
            truncate_chars(&markdown, 200_000),
        );
        doc.title = crate::markdown::extract_md_title(&doc.markdown);
        doc.rewritten_from = rewritten_from;
        doc
    }
}
