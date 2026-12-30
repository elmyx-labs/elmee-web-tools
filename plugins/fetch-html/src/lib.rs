//! Forgiving HTML-to-Markdown converter plugin (`encoding_rs` + `scraper` + `htmd`).

use elmee_web_tools_core::markdown::{normalize_markdown, sanitize_inline_data_uris};
use elmee_web_tools_core::traits::{HtmlConverter, ParsedHtml};
use elmee_web_tools_core::{collapse_ws, jstr};
use encoding_rs::Encoding;
use htmd::HtmlToMarkdownBuilder;
use htmd::element_handler::{Element, HandlerResult, Handlers};
use htmd::options::{
    BulletListMarker, CodeBlockFence, CodeBlockStyle, HeadingStyle, NestingDepthLimit, Options,
};
use scraper::{ElementRef, Html, Node, Selector};
use serde_json::Value;
use std::sync::OnceLock;
use url::Url;

const MAX_DOM_DEPTH: usize = 128;

const HARD_SKIP_TAGS: &[&str] = &[
    "script", "style", "noscript", "template", "iframe", "object", "embed", "svg", "canvas",
    "audio", "video", "nav", "footer", "button", "input", "select", "textarea", "dialog",
];

const SKIP_ROLES: &[&str] = &[
    "navigation",
    "banner",
    "contentinfo",
    "complementary",
    "search",
    "dialog",
    "alertdialog",
    "menu",
    "menubar",
];

const CHROME_TOKENS: &[&str] = &[
    "cookie-banner",
    "cookie-consent",
    "cookie-notice",
    "gdpr-banner",
    "consent-banner",
    "onetrust",
    "newsletter",
    "newsletter-signup",
    "subscribe-box",
    "share-buttons",
    "social-share",
    "breadcrumbs",
    "breadcrumb",
    "mw-editsection",
    "mw-jump-link",
    "catlinks",
    "navbox",
    "p-lang",
    "vector-page-toolbar",
    "printfooter",
    "sr-only",
    "visually-hidden",
    "screen-reader-text",
];

pub struct DefaultHtmlConverter;

impl HtmlConverter for DefaultHtmlConverter {
    fn decode_bytes(&self, bytes: &[u8], content_type_header: Option<&str>) -> String {
        decode_bytes(bytes, content_type_header)
    }

    fn html_to_markdown(
        &self,
        html: &str,
        base_url: Option<&str>,
        status: u16,
        cf_mitigated: bool,
    ) -> ParsedHtml {
        convert_html(html, base_url, status, cf_mitigated)
    }
}

pub fn decode_bytes(bytes: &[u8], content_type_header: Option<&str>) -> String {
    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        return enc.decode(&bytes[bom_len..]).0.into_owned();
    }
    let label = content_type_header
        .and_then(extract_header_charset)
        .map(str::to_string)
        .or_else(|| sniff_meta_charset(&bytes[..bytes.len().min(2048)]));
    if let Some(lbl) = label
        && let Some(enc) = Encoding::for_label(lbl.as_bytes())
    {
        return enc.decode(bytes).0.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn extract_header_charset(ct: &str) -> Option<&str> {
    ct.split(';').skip(1).find_map(|part| {
        let p = part.trim();
        let rest = p
            .get(..8)
            .filter(|s| s.eq_ignore_ascii_case("charset="))
            .map(|_| &p[8..])?;
        let val = rest.trim().trim_matches(['"', '\'']);
        (!val.is_empty()).then_some(val)
    })
}

fn sniff_meta_charset(head: &[u8]) -> Option<String> {
    let ascii = String::from_utf8_lossy(head).to_ascii_lowercase();
    let rest = ascii
        .split_once("charset=")?
        .1
        .trim_start_matches(['"', '\'', ' ']);
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .unwrap_or(rest.len());
    (!rest[..end].is_empty()).then(|| rest[..end].to_string())
}

pub fn convert_html(
    html: &str,
    base_url: Option<&str>,
    status: u16,
    cf_mitigated: bool,
) -> ParsedHtml {
    let doc = Html::parse_document(html);
    let base = base_url.and_then(|u| Url::parse(u).ok());
    let mut meta = extract_head_meta(&doc);

    let ld = extract_json_ld(&doc);
    meta.title = meta.title.or(ld.headline);
    meta.description = meta.description.or(ld.description);
    meta.author = meta.author.or(ld.author);
    meta.published = meta.published.or(ld.date_published);

    let root = select_main_root(&doc);
    let converter = build_htmd_converter();
    let render_el = |el: ElementRef<'_>| -> String {
        let mut cleaned = String::with_capacity(html.len().min(256 * 1024));
        serialize_clean_children(
            el,
            base.as_ref(),
            matches!(el.value().name(), "main" | "article"),
            0,
            &mut cleaned,
        );
        normalize_markdown(&converter.convert(&cleaned).unwrap_or_default())
    };

    let mut markdown = root.map(render_el).unwrap_or_default();

    // Under-extraction guard: if a semantic container kept <50% of visible body text, fall back to `<body>`.
    if let Some(sel_root) = root
        && sel_root.value().name() != "body"
        && let Some(body_el) = doc.select(body_sel()).next()
    {
        let body_visible = text_and_link_stats(body_el, 0).0;
        let cur_len = markdown.chars().count();
        if body_visible >= 600 && cur_len * 2 < body_visible {
            let body_md = render_el(body_el);
            let b_len = body_md.chars().count();
            if b_len * 2 >= cur_len * 3 && b_len >= 300 {
                markdown = body_md;
            }
        }
    }

    // Recover prose from Next.js `__NEXT_DATA__` or JSON-LD `articleBody` when the DOM shell is sparse.
    if markdown.chars().count() < 300
        && let Some(next_md) = extract_next_data_prose(&doc, base.as_ref())
        && next_md.chars().count() > markdown.chars().count()
    {
        markdown = next_md;
    }
    if markdown.chars().count() < 220
        && let Some(ld_body) = ld.article_body
        && ld_body.chars().count() > markdown.chars().count()
    {
        let combined = match &meta.title {
            Some(t) => format!("# {t}\n\n{ld_body}"),
            None => ld_body,
        };
        markdown = normalize_markdown(&combined);
    }

    markdown = sanitize_inline_data_uris(&markdown);
    let js_hint = detect_js_or_block(html, &markdown, status, cf_mitigated);

    ParsedHtml {
        title: meta.title,
        description: meta.description,
        author: meta.author,
        published: meta.published,
        markdown,
        js_hint,
    }
}

fn body_sel() -> &'static Selector {
    static S: OnceLock<Selector> = OnceLock::new();
    S.get_or_init(|| Selector::parse("body").unwrap())
}

#[derive(Default)]
struct HeadMeta {
    title: Option<String>,
    description: Option<String>,
    author: Option<String>,
    published: Option<String>,
}

fn extract_head_meta(doc: &Html) -> HeadMeta {
    static SEL: OnceLock<Selector> = OnceLock::new();
    let sel = SEL.get_or_init(|| Selector::parse("title, meta, time[datetime]").unwrap());
    let (mut m, mut html_title, mut og_desc, mut art_author, mut date_meta, mut time_dt) =
        (HeadMeta::default(), None, None, None, None, None);

    for el in doc.select(sel) {
        let v = el.value();
        match v.name() {
            "title" if html_title.is_none() => {
                html_title =
                    Some(collapse_ws(&el.text().collect::<String>())).filter(|s| !s.is_empty());
            }
            "time" if time_dt.is_none() => {
                time_dt = v
                    .attr("datetime")
                    .map(collapse_ws)
                    .filter(|s| !s.is_empty());
            }
            "meta" => {
                let Some(c) = v.attr("content").map(collapse_ws).filter(|s| !s.is_empty()) else {
                    continue;
                };
                match (v.attr("property"), v.attr("name")) {
                    (Some("og:title"), _) if m.title.is_none() => m.title = Some(c),
                    (_, Some("description")) if m.description.is_none() => m.description = Some(c),
                    (Some("og:description"), _) if og_desc.is_none() => og_desc = Some(c),
                    (_, Some("author")) if m.author.is_none() => m.author = Some(c),
                    (Some("article:author"), _) if art_author.is_none() => art_author = Some(c),
                    (Some("article:published_time"), _) if m.published.is_none() => {
                        m.published = Some(c)
                    }
                    (_, Some("date")) if date_meta.is_none() => date_meta = Some(c),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    m.title = m.title.or(html_title);
    m.description = m.description.or(og_desc);
    m.author = m.author.or(art_author);
    m.published = m.published.or(date_meta).or(time_dt);
    m
}

fn extract_next_data_prose(doc: &Html, base: Option<&Url>) -> Option<String> {
    static SEL: OnceLock<Selector> = OnceLock::new();
    let script = doc
        .select(SEL.get_or_init(|| Selector::parse("script#__NEXT_DATA__").unwrap()))
        .next()?;
    let val: Value = serde_json::from_str(script.text().collect::<String>().trim()).ok()?;
    let props = val.pointer("/props/pageProps").unwrap_or(&val);
    let (mut chunks, mut total) = (Vec::new(), 0usize);
    collect_json_prose(props, 0, &mut chunks, &mut total);
    if total < 200 {
        return None;
    }
    let joined = chunks.join("\n\n");
    let md = if joined.contains("<p") || joined.contains("<div") || joined.contains("<h1") {
        let frag = Html::parse_fragment(&joined);
        let mut cleaned = String::with_capacity(joined.len());
        serialize_clean_children(frag.root_element(), base, true, 0, &mut cleaned);
        normalize_markdown(&build_htmd_converter().convert(&cleaned).unwrap_or_default())
    } else {
        normalize_markdown(&joined)
    };
    (md.chars().count() >= 180).then_some(md)
}

fn collect_json_prose(v: &Value, depth: usize, out: &mut Vec<String>, total: &mut usize) {
    if depth > 12 || *total >= 120_000 {
        return;
    }
    match v {
        Value::Array(arr) => arr
            .iter()
            .for_each(|x| collect_json_prose(x, depth + 1, out, total)),
        Value::Object(map) => {
            for (k, val) in map {
                let kl = k.to_ascii_lowercase();
                if matches!(
                    kl.as_str(),
                    "id" | "slug"
                        | "url"
                        | "href"
                        | "src"
                        | "image"
                        | "token"
                        | "cookie"
                        | "css"
                        | "style"
                        | "classname"
                ) {
                    continue;
                }
                if let Some(s) = val.as_str() {
                    let t = s.trim();
                    let good_key = matches!(
                        kl.as_str(),
                        "content"
                            | "body"
                            | "text"
                            | "markdown"
                            | "html"
                            | "articlebody"
                            | "description"
                            | "summary"
                            | "abstract"
                            | "excerpt"
                            | "title"
                            | "headline"
                    );
                    if t.chars().count() >= if good_key { 40 } else { 140 }
                        && t.contains(' ')
                        && !t.starts_with("http://")
                        && !t.starts_with("https://")
                        && !t.starts_with("data:")
                        && !out.iter().any(|p| p == t)
                    {
                        *total += t.len();
                        out.push(t.to_string());
                    }
                } else {
                    collect_json_prose(val, depth + 1, out, total);
                }
            }
        }
        _ => {}
    }
}

fn build_htmd_converter() -> htmd::HtmlToMarkdown {
    let options = Options {
        heading_style: HeadingStyle::Atx,
        code_block_style: CodeBlockStyle::Fenced,
        code_block_fence: CodeBlockFence::Backticks,
        bullet_list_marker: BulletListMarker::Dash,
        ul_bullet_spacing: 1,
        ol_number_spacing: 1,
        pad_table_cells: false,
        bare_pre_as_code_block: true,
        nesting_depth_limit: NestingDepthLimit::Omit(MAX_DOM_DEPTH),
        ..Options::default()
    };
    HtmlToMarkdownBuilder::new()
        .options(options)
        .skip_tags(vec![
            "script", "style", "noscript", "template", "iframe", "svg",
        ])
        .add_handler(vec!["pre"], |_h: &dyn Handlers, element: &Element| {
            let (mut lang, mut code) = (String::new(), String::new());
            collect_pre_text_and_lang(element.node, &mut lang, &mut code, 0);
            let trimmed = code.trim_matches('\n');
            if trimmed.is_empty() {
                return Some(HandlerResult::from(String::new()));
            }
            let fence = "`".repeat(longest_backtick_run(trimmed).max(2) + 1);
            Some(HandlerResult::from(format!(
                "\n\n{fence}{lang}\n{trimmed}\n{fence}\n\n"
            )))
        })
        .build()
}

fn collect_pre_text_and_lang(
    node: &htmd::node::Node<'_>,
    lang: &mut String,
    out: &mut String,
    depth: usize,
) {
    if depth > MAX_DOM_DEPTH {
        return;
    }
    if let Some(t) = node.text() {
        out.push_str(&t);
        return;
    }
    if let Some(tag) = node.tag_name() {
        if lang.is_empty()
            && tag == "code"
            && let Some(class) = node.attr("class")
            && let Some(l) = class.split_whitespace().find_map(|t| {
                t.strip_prefix("language-")
                    .or_else(|| t.strip_prefix("lang-"))
            })
        {
            *lang = l
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '#' | '-' | '_'))
                .collect();
        }
        if tag == "br" {
            out.push('\n');
            return;
        }
    }
    for child in node.children().iter() {
        collect_pre_text_and_lang(&child, lang, out, depth + 1);
    }
}

fn longest_backtick_run(s: &str) -> usize {
    let (mut best, mut cur) = (0, 0);
    for b in s.bytes() {
        cur = if b == b'`' { cur + 1 } else { 0 };
        best = best.max(cur);
    }
    best
}

#[derive(Default)]
struct JsonLdMeta {
    headline: Option<String>,
    description: Option<String>,
    author: Option<String>,
    date_published: Option<String>,
    article_body: Option<String>,
}

fn extract_json_ld(doc: &Html) -> JsonLdMeta {
    static SEL: OnceLock<Selector> = OnceLock::new();
    let sel = SEL.get_or_init(|| Selector::parse("script[type='application/ld+json']").unwrap());
    let mut meta = JsonLdMeta::default();
    for script in doc.select(sel).take(6) {
        if let Ok(val) = serde_json::from_str::<Value>(script.text().collect::<String>().trim()) {
            collect_json_ld(&val, &mut meta, 0);
        }
    }
    meta
}

fn collect_json_ld(val: &Value, out: &mut JsonLdMeta, depth: usize) {
    if depth > 8 {
        return;
    }
    match val {
        Value::Array(arr) => arr.iter().for_each(|v| collect_json_ld(v, out, depth + 1)),
        Value::Object(map) => {
            if let Some(g) = map.get("@graph") {
                collect_json_ld(g, out, depth + 1);
            }
            let non_empty = |k: &str| jstr(val, k).map(collapse_ws).filter(|s| !s.is_empty());
            out.headline = out.headline.take().or_else(|| non_empty("headline"));
            out.description = out.description.take().or_else(|| non_empty("description"));
            out.date_published = out
                .date_published
                .take()
                .or_else(|| jstr(val, "datePublished").map(str::to_string));
            if out.author.is_none()
                && let Some(a) = map.get("author")
            {
                out.author = match a {
                    Value::String(s) => Some(s.trim().to_string()),
                    Value::Object(_) => jstr(a, "name").map(str::to_string),
                    Value::Array(arr) => arr.first().and_then(|x| {
                        x.as_str()
                            .or_else(|| jstr(x, "name"))
                            .map(|s| s.trim().to_string())
                    }),
                    _ => None,
                }
                .filter(|s| !s.is_empty());
            }
            if out.article_body.is_none()
                && let Some(b) = jstr(val, "articleBody").filter(|s| s.chars().count() >= 120)
            {
                out.article_body = Some(b.to_string());
            }
        }
        _ => {}
    }
}

fn select_main_root<'a>(doc: &'a Html) -> Option<ElementRef<'a>> {
    static PRIMARY: OnceLock<Vec<Selector>> = OnceLock::new();
    let primary = PRIMARY.get_or_init(|| {
        [
            "#mw-content-text .mw-parser-output",
            ".markdown-body",
            "main",
            "[role='main']",
            "#main-content",
            "#content",
        ]
        .iter()
        .filter_map(|s| Selector::parse(s).ok())
        .collect()
    });
    for sel in primary {
        if let Some((_, el)) = doc
            .select(sel)
            .map(|el| (text_and_link_stats(el, 0).0, el))
            .filter(|(n, _)| *n >= 160)
            .max_by_key(|(n, _)| *n)
        {
            return Some(el);
        }
    }
    static ARTICLE: OnceLock<Selector> = OnceLock::new();
    let articles: Vec<(usize, ElementRef<'a>)> = doc
        .select(ARTICLE.get_or_init(|| Selector::parse("article").unwrap()))
        .map(|el| (text_and_link_stats(el, 0).0, el))
        .filter(|(n, _)| *n >= 120)
        .collect();
    if articles.len() == 1 {
        return Some(articles[0].1);
    }
    if articles.len() > 1 {
        let sum: usize = articles.iter().map(|(l, _)| *l).sum();
        if let Some((max_len, el)) = articles.iter().max_by_key(|(l, _)| *l)
            && *max_len * 100 >= sum * 75
        {
            return Some(*el);
        }
    }
    doc.select(body_sel())
        .next()
        .or_else(|| Some(doc.root_element()))
}

fn text_and_link_stats(el: ElementRef<'_>, depth: usize) -> (usize, usize) {
    if depth > MAX_DOM_DEPTH || HARD_SKIP_TAGS.contains(&el.value().name()) || is_hidden_element(el)
    {
        return (0, 0);
    }
    let (mut total, mut linked, in_link) = (0, 0, el.value().name() == "a");
    for child in el.children() {
        match child.value() {
            Node::Text(t) => {
                let n = t.trim().chars().count();
                total += n;
                if in_link {
                    linked += n;
                }
            }
            Node::Element(_) => {
                if let Some(sub) = ElementRef::wrap(child) {
                    let (st, sl) = text_and_link_stats(sub, depth + 1);
                    total += st;
                    linked += if in_link { st } else { sl };
                }
            }
            _ => {}
        }
    }
    (total, linked)
}

fn contains_rich_nodes(el: ElementRef<'_>, depth: usize) -> bool {
    depth <= 24
        && (matches!(el.value().name(), "pre" | "table" | "math")
            || el
                .children()
                .filter_map(ElementRef::wrap)
                .any(|s| contains_rich_nodes(s, depth + 1)))
}

fn is_math_container(el: ElementRef<'_>) -> bool {
    el.value().name() == "math"
        || el.value().attr("class").is_some_and(|c| {
            c.split_whitespace()
                .any(|t| matches!(t, "katex" | "MathJax" | "mwe-math-element"))
        })
}

fn extract_latex_annotation(el: ElementRef<'_>) -> Option<String> {
    static SEL: OnceLock<Selector> = OnceLock::new();
    el.select(
        SEL.get_or_init(|| Selector::parse("annotation[encoding='application/x-tex']").unwrap()),
    )
    .next()
    .map(|a| a.text().collect::<String>().trim().to_string())
    .filter(|s| !s.is_empty())
}

fn is_hidden_element(el: ElementRef<'_>) -> bool {
    let val = el.value();
    if val.attr("hidden").is_some()
        || (val
            .attr("aria-hidden")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            && !is_math_container(el))
    {
        return true;
    }
    let Some(style) = val.attr("style") else {
        return false;
    };
    for decl in style.split(';') {
        let Some((raw_prop, raw_val)) = decl.split_once(':') else {
            continue;
        };
        let prop = raw_prop.trim().to_ascii_lowercase();
        let val_clean = raw_val
            .split('!')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match prop.as_str() {
            "display" if val_clean == "none" => return true,
            "visibility" if val_clean == "hidden" => return true,
            "opacity" if val_clean.parse::<f64>().is_ok_and(|n| n == 0.0) => return true,
            "font-size" => {
                let num = val_clean.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c == '%');
                if !num.is_empty() && num.parse::<f64>().is_ok_and(|n| n == 0.0) {
                    return true;
                }
            }
            "clip-path"
                if val_clean
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .eq("inset(100%)".chars()) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn should_skip_element(el: ElementRef<'_>, inside_main: bool) -> bool {
    let (val, tag) = (el.value(), el.value().name());
    if HARD_SKIP_TAGS.contains(&tag) || is_hidden_element(el) {
        return true;
    }
    if tag == "header" && !inside_main {
        static H1: OnceLock<Selector> = OnceLock::new();
        if el
            .select(H1.get_or_init(|| Selector::parse("h1").unwrap()))
            .next()
            .is_none()
        {
            return true;
        }
    }
    if val
        .attr("role")
        .is_some_and(|r| SKIP_ROLES.contains(&r.to_ascii_lowercase().as_str()))
    {
        return true;
    }
    let matches_chrome = val.attr("class").is_some_and(|c| {
        c.split_whitespace()
            .any(|t| CHROME_TOKENS.contains(&t.to_ascii_lowercase().as_str()))
    }) || val
        .attr("id")
        .is_some_and(|id| CHROME_TOKENS.contains(&id.to_ascii_lowercase().as_str()));
    if matches_chrome {
        if matches!(tag, "body" | "main" | "article") {
            return false;
        }
        let (total, linked) = text_and_link_stats(el, 0);
        return !(total >= 400 && linked * 100 < total * 65);
    }
    if matches!(tag, "div" | "section" | "aside" | "ul") && !contains_rich_nodes(el, 0) {
        let (total, linked) = text_and_link_stats(el, 0);
        if total >= 80 && total.saturating_sub(linked) < 120 && linked * 100 >= total * 78 {
            return true;
        }
    }
    false
}

fn try_extract_code_table_pre<'a>(el: ElementRef<'a>) -> Option<ElementRef<'a>> {
    static PRE: OnceLock<Selector> = OnceLock::new();
    let pres: Vec<ElementRef<'a>> = el
        .select(PRE.get_or_init(|| Selector::parse("pre").unwrap()))
        .collect();
    if pres.len() == 2 {
        let first: String = pres[0].text().collect();
        if !first.trim().is_empty()
            && first
                .split_whitespace()
                .all(|t| t.chars().all(|c| c.is_ascii_digit()))
        {
            return Some(pres[1]);
        }
    }
    None
}

fn serialize_clean_children(
    el: ElementRef<'_>,
    base: Option<&Url>,
    inside_main: bool,
    depth: usize,
    out: &mut String,
) {
    if depth >= MAX_DOM_DEPTH {
        return;
    }
    for child in el.children() {
        match child.value() {
            Node::Text(t) => push_escaped(t, out, false),
            Node::Element(_) => {
                if let Some(sub) = ElementRef::wrap(child) {
                    serialize_clean_element(sub, base, inside_main, depth + 1, out);
                }
            }
            _ => {}
        }
    }
}

fn serialize_clean_element(
    el: ElementRef<'_>,
    base: Option<&Url>,
    inside_main: bool,
    depth: usize,
    out: &mut String,
) {
    if depth >= MAX_DOM_DEPTH || should_skip_element(el, inside_main) {
        return;
    }
    if is_math_container(el)
        && let Some(tex) = extract_latex_annotation(el)
    {
        let display = el.value().attr("display") == Some("block")
            || el
                .value()
                .attr("class")
                .is_some_and(|c| c.contains("katex-display"));
        let (open, close) = if display {
            ("<p>$$", "$$</p>")
        } else {
            ("<code>$", "$</code>")
        };
        out.push_str(open);
        push_escaped(&tex, out, false);
        out.push_str(close);
        return;
    }
    let tag = el.value().name();
    if tag == "table"
        && let Some(code_pre) = try_extract_code_table_pre(el)
    {
        serialize_clean_element(code_pre, base, true, depth + 1, out);
        return;
    }
    let child_in_main = inside_main || matches!(tag, "main" | "article");
    if matches!(tag, "br" | "hr") {
        out.push_str(&format!("<{tag}>"));
        return;
    }
    if tag == "img" {
        let alt = el.value().attr("alt").unwrap_or("").trim();
        if !alt.is_empty() {
            out.push_str("[image: ");
            push_escaped(alt, out, false);
            out.push(']');
        }
        return;
    }
    if tag == "a" {
        if let Some(href) = resolve_safe_href(el.value().attr("href").unwrap_or("").trim(), base) {
            out.push_str("<a href=\"");
            push_escaped(&href, out, true);
            out.push_str("\">");
            serialize_clean_children(el, base, child_in_main, depth, out);
            out.push_str("</a>");
        } else {
            serialize_clean_children(el, base, child_in_main, depth, out);
        }
        return;
    }
    out.push('<');
    out.push_str(tag);
    for (wanted_tag, attr) in [("code", "class"), ("pre", "class"), ("ol", "start")] {
        if tag == wanted_tag
            && let Some(v) = el.value().attr(attr)
        {
            out.push_str(&format!(" {attr}=\""));
            push_escaped(v, out, true);
            out.push('"');
        }
    }
    out.push('>');
    serialize_clean_children(el, base, child_in_main, depth, out);
    out.push_str(&format!("</{tag}>"));
}

fn resolve_safe_href(raw: &str, base: Option<&Url>) -> Option<String> {
    if raw.is_empty()
        || ["#", "javascript:", "data:", "mailto:"]
            .iter()
            .any(|p| raw.starts_with(p))
    {
        return None;
    }
    let resolved = base
        .and_then(|b| b.join(raw).ok())
        .map(|u| u.to_string())
        .unwrap_or_else(|| raw.to_string());
    Some(resolved.replace('(', "%28").replace(')', "%29"))
}

fn push_escaped(s: &str, out: &mut String, escape_quote: bool) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if escape_quote => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

fn detect_js_or_block(
    raw_html: &str,
    markdown: &str,
    status: u16,
    cf_mitigated: bool,
) -> Option<String> {
    let (lower_md, lower_html) = (markdown.to_ascii_lowercase(), raw_html.to_ascii_lowercase());
    let md_len = markdown.trim().chars().count();
    if cf_mitigated
        || lower_html.contains("/cdn-cgi/challenge-platform/")
        || (md_len < 400
            && [
                "cf-browser-verification",
                "just a moment...",
                "attention required! | cloudflare",
                "checking your browser",
                "verify you are human",
                "enable javascript and cookies to continue",
            ]
            .iter()
            .any(|m| lower_html.contains(m) || lower_md.contains(m)))
    {
        return Some("blocked by anti-bot challenge (Cloudflare/WAF); use a browser tool or pick another source".into());
    }
    if status >= 400 {
        return None;
    }
    if md_len < 260
        && [
            "enable javascript",
            "javascript is required",
            "you need to enable javascript",
            "please enable js",
            "__next_data__",
            "id=\"root\"></div>",
            "id=\"app\"></div>",
            "id=\"__nuxt\"></div>",
        ]
        .iter()
        .any(|m| lower_html.contains(m))
    {
        return Some("page appears to require JavaScript rendering (empty SPA shell); use a browser tool if needed".into());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_html_hidden_css_math_jsonld_cloudflare_and_encoding() {
        let (encoded, _, _) = encoding_rs::WINDOWS_1251.encode("<p>Привет мир</p>");
        assert!(
            decode_bytes(&encoded, Some("text/html; charset=windows-1251")).contains("Привет мир")
        );

        let html = r#"<html><body><main>
            <p style="font-size: 0.85em">Footnote survives.</p>
            <p style="font-size: 0px">hidden zero</p>
            <p style="opacity: 0.0 !important">hidden op</p>
            <p>Energy <math><semantics><annotation encoding="application/x-tex">E = mc^2</annotation></semantics></math></p>
            <pre><code class="language-rust"><a href="/std">pub fn</a> main() {}</code></pre>
        </main></body></html>"#;
        let p = convert_html(html, Some("https://docs.example.com"), 200, false);
        assert!(
            p.markdown.contains("Footnote survives.")
                && !p.markdown.contains("hidden zero")
                && !p.markdown.contains("hidden op")
        );
        assert!(
            p.markdown.contains("$E = mc^2$")
                && p.markdown.contains("```rust\npub fn main() {}\n```")
        );

        let cf = r#"<html><head><title>Just a moment...</title></head><body><noscript>Enable JavaScript</noscript><script src="/cdn-cgi/challenge-platform/h/b/x"></script></body></html>"#;
        let hint = convert_html(cf, None, 403, true).js_hint.unwrap();
        assert!(hint.contains("anti-bot challenge") && !hint.contains("SPA shell"));
    }
}
