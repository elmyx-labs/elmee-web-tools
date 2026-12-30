use crate::markdown::{is_closing_fence, opening_fence};
use std::collections::{HashMap, HashSet};

/// Minimal function-word stoplist (preserves code keywords like `from`, `for`, `in`, `type`, `use`).
const STOPWORDS: &[&str] = &[
    "the", "and", "that", "with", "are", "was", "were", "what", "when", "where", "why", "how",
    "who", "about", "your", "you", "but", "its", "have", "has", "been", "will", "would", "could",
    "should", "как", "что", "для", "или", "при", "это", "все", "его", "она", "они", "без", "под",
];

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF)
}

/// Unicode-aware tokenizer supporting Latin/Cyrillic words, `snake_case` identifiers, and CJK bigrams.
pub fn tokenize(text: &str) -> Vec<String> {
    let (mut out, mut cur, mut cjk) = (Vec::new(), String::new(), Vec::new());
    let flush_word = |buf: &mut String, out: &mut Vec<String>| {
        let t = buf.trim_matches('_');
        if t.chars().count() >= 2 && !STOPWORDS.contains(&t) {
            out.push(t.to_string());
        }
        buf.clear();
    };
    let flush_cjk = |run: &mut Vec<char>, out: &mut Vec<String>| {
        if run.len() == 1 {
            out.push(run[0].to_string());
        } else {
            out.extend(
                run.windows(2)
                    .map(|p| [p[0], p[1]].into_iter().collect::<String>()),
            );
        }
        run.clear();
    };
    for ch in text.chars() {
        if is_cjk(ch) {
            if !cur.is_empty() {
                flush_word(&mut cur, &mut out);
            }
            cjk.push(ch);
        } else if ch.is_alphanumeric() || ch == '_' {
            if !cjk.is_empty() {
                flush_cjk(&mut cjk, &mut out);
            }
            cur.extend(ch.to_lowercase());
        } else {
            if !cur.is_empty() {
                flush_word(&mut cur, &mut out);
            }
            if !cjk.is_empty() {
                flush_cjk(&mut cjk, &mut out);
            }
        }
    }
    if !cur.is_empty() {
        flush_word(&mut cur, &mut out);
    }
    if !cjk.is_empty() {
        flush_cjk(&mut cjk, &mut out);
    }
    out
}

/// Domain-agnostic anti-spam detector for indexed site-search / query-echo pages.
pub fn is_query_echo_spam(url: &str, title: &str, query: &str) -> bool {
    let clean_title = title
        .trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}')
        })
        .to_lowercase();
    if clean_title.starts_with("search results for ")
        || clean_title.starts_with("articles about ")
        || title
            .split_whitespace()
            .any(|t| t.matches('+').count() >= 3 && !t.contains("++") && t.len() >= 12)
    {
        return true;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let raw_path = parsed.path();
    let lower_path = raw_path.to_ascii_lowercase();
    let trimmed = lower_path.trim_end_matches('/');
    if raw_path.split('/').any(|s| {
        s.matches('+').count() + s.to_ascii_lowercase().matches("%2b").count() >= 3 && s.len() >= 25
    }) {
        return true;
    }
    let q_terms: HashSet<String> = tokenize_query_without_ops(query).into_iter().collect();
    if q_terms.len() < 2 {
        return false;
    }
    let is_docs = [
        "/docs/",
        "/doc/",
        "/reference/",
        "/api/",
        "/rest/",
        "/latest/",
    ]
    .iter()
    .any(|p| lower_path.contains(p))
        || parsed
            .host_str()
            .is_some_and(|h| h.starts_with("docs.") || h.starts_with("developer."));
    let is_search_path = !is_docs
        && (matches!(
            trimmed,
            "/search" | "/find" | "/results" | "/s" | "/query" | "/web"
        ) || trimmed.ends_with("/search")
            || lower_path.contains("/search/"));
    let path_hits = || {
        q_terms
            .iter()
            .filter(|t| t.len() >= 3 && lower_path.contains(t.as_str()))
            .count()
    };
    if (is_search_path && path_hits() >= 2)
        || (q_terms.len() >= 3
            && (lower_path.contains("%27") || raw_path.contains('\''))
            && raw_path.len() >= 45
            && path_hits() >= 3)
    {
        return true;
    }
    parsed.query_pairs().any(|(k, v)| {
        let (kl, vl) = (k.to_ascii_lowercase(), v.to_lowercase());
        let hits = q_terms
            .iter()
            .filter(|t| t.len() >= 3 && vl.contains(t.as_str()))
            .count();
        let search_param = matches!(
            kl.as_str(),
            "q" | "query" | "search" | "k" | "keyword" | "keywords" | "term" | "s" | "p"
        );
        (search_param && (is_search_path || trimmed.is_empty()) && hits >= 2)
            || (hits >= 3 && vl.split_whitespace().count() >= 4)
    })
}

fn tokenize_query_without_ops(query: &str) -> Vec<String> {
    let cleaned = query
        .split_whitespace()
        .filter(|t| {
            let l = t.to_ascii_lowercase();
            !(l.starts_with("site:") || l.starts_with("-site:"))
        })
        .collect::<Vec<_>>()
        .join(" ");
    tokenize(&cleaned)
}

pub fn query_overlap_multiplier(query: &str, title: &str, url: &str, snippet: &str) -> f64 {
    let q_terms: HashSet<String> = tokenize_query_without_ops(query).into_iter().collect();
    if q_terms.is_empty() {
        return 1.0;
    }
    let hay: HashSet<String> = tokenize(&format!("{title} {url} {snippet}"))
        .into_iter()
        .collect();
    let matched = q_terms.iter().filter(|t| hay.contains(*t)).count();
    if matched == 0 {
        0.15
    } else if q_terms.len() >= 3 && matched == 1 {
        0.40
    } else {
        0.65 + 0.35 * (matched as f64 / q_terms.len() as f64)
    }
}

#[derive(Debug, Clone)]
pub struct HighlightPassage {
    pub start_line: usize,
    pub end_line: usize,
    pub heading: Option<String>,
    pub text: String,
    pub score: f64,
}

/// Scores Markdown blocks with BM25 + heading/phrase boosts and returns top passages in reading order.
pub fn extract_highlights(
    markdown: &str,
    query: &str,
    max_passages: usize,
    max_chars: usize,
) -> Vec<HighlightPassage> {
    let q_unique: HashSet<String> = tokenize(query).into_iter().collect();
    let blocks = split_markdown_blocks(markdown);
    if q_unique.is_empty() || blocks.is_empty() {
        return Vec::new();
    }
    let (q_lower, n_docs) = (query.to_lowercase(), blocks.len() as f64);
    let mut doc_freq: HashMap<String, usize> = HashMap::new();
    let mut block_terms = Vec::with_capacity(blocks.len());
    let mut total_len = 0usize;

    for b in &blocks {
        let toks = tokenize(&b.text);
        total_len += toks.len().max(1);
        let mut tf: HashMap<String, usize> = HashMap::new();
        for t in toks {
            *tf.entry(t).or_insert(0) += 1;
        }
        for term in tf.keys().filter(|t| q_unique.contains(*t)) {
            *doc_freq.entry(term.clone()).or_insert(0) += 1;
        }
        block_terms.push(tf);
    }
    let avg_dl = (total_len as f64 / n_docs).max(1.0);
    let (k1, b_param) = (1.2, 0.75);

    let mut scored: Vec<(usize, f64)> = blocks
        .iter()
        .enumerate()
        .filter_map(|(idx, block)| {
            let tf = &block_terms[idx];
            let dl = tf.values().sum::<usize>().max(1) as f64;
            let (mut bm25, mut matched) = (0.0, 0usize);
            for term in &q_unique {
                if let Some(&f) = tf.get(term) {
                    matched += 1;
                    let df = *doc_freq.get(term).unwrap_or(&1) as f64;
                    let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.1);
                    let f = f as f64;
                    bm25 +=
                        idf * (f * (k1 + 1.0)) / (f + k1 * (1.0 - b_param + b_param * dl / avg_dl));
                }
            }
            if let Some(h) = &block.heading {
                let h_toks: HashSet<String> = tokenize(h).into_iter().collect();
                bm25 += q_unique.iter().filter(|t| h_toks.contains(*t)).count() as f64 * 0.5;
            }
            if q_lower.chars().count() >= 5 && block.text.to_lowercase().contains(&q_lower) {
                bm25 += 1.5;
            }
            let score = bm25 * (0.6 + 0.4 * (matched as f64 / q_unique.len() as f64));
            (score > 0.0).then_some((idx, score))
        })
        .collect();

    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(max_passages);
    scored.sort_by_key(|(idx, _)| *idx);

    let (mut out, mut used) = (Vec::new(), 0usize);
    for (idx, score) in scored {
        let b = &blocks[idx];
        let text = b.text.trim();
        if text.is_empty() {
            continue;
        }
        let len = text.chars().count();
        let over = used + len > max_chars && !out.is_empty();
        let capped = if over {
            let rem = max_chars.saturating_sub(used);
            if rem < 120 {
                break;
            }
            truncate_chars(text, rem)
        } else if len > max_chars {
            truncate_chars(text, max_chars)
        } else {
            text.to_string()
        };
        used += capped.chars().count();
        out.push(HighlightPassage {
            start_line: b.start_line,
            end_line: b.end_line,
            heading: b.heading.clone(),
            text: capped,
            score,
        });
        if over {
            break;
        }
    }
    out
}

struct MdBlock {
    start_line: usize,
    end_line: usize,
    heading: Option<String>,
    text: String,
}

fn parse_atx_heading(trimmed: &str) -> Option<(usize, String)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    let rest = (1..=6).contains(&hashes).then(|| &trimmed[hashes..])?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    (!title.is_empty()).then(|| (hashes, title.to_string()))
}

fn split_markdown_blocks(md: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = md.lines().collect();
    let (mut blocks, mut heading, mut cur, mut chars, mut start, mut fence) = (
        Vec::<MdBlock>::new(),
        None::<String>,
        Vec::<&str>::new(),
        0usize,
        1usize,
        None,
    );

    let flush = |blocks: &mut Vec<MdBlock>,
                 cur: &mut Vec<&str>,
                 chars: &mut usize,
                 start: usize,
                 end: usize,
                 h: &Option<String>| {
        if cur.is_empty() {
            return;
        }
        let text = cur.join("\n").trim().to_string();
        cur.clear();
        *chars = 0;
        if text.is_empty() {
            return;
        }
        if let Some(prev) = blocks.last_mut()
            && prev.heading == *h
            && prev.text.chars().count() < 180
            && prev.text.chars().count() + text.chars().count() <= 700
        {
            prev.text.push_str("\n\n");
            prev.text.push_str(&text);
            prev.end_line = end;
        } else {
            blocks.push(MdBlock {
                start_line: start,
                end_line: end,
                heading: h.clone(),
                text,
            });
        }
    };

    for (i, &line) in lines.iter().enumerate() {
        let (lineno, trimmed) = (i + 1, line.trim_start());
        if let Some((fch, flen)) = fence {
            if cur.is_empty() {
                start = lineno;
            }
            cur.push(line);
            chars += line.chars().count() + 1;
            if is_closing_fence(trimmed, fch, flen) {
                fence = None;
            } else if chars >= 1_400 && trimmed.is_empty() {
                flush(&mut blocks, &mut cur, &mut chars, start, lineno, &heading);
            }
        } else if let Some(f) = opening_fence(trimmed) {
            fence = Some(f);
            if cur.is_empty() {
                start = lineno;
            }
            cur.push(line);
            chars += line.chars().count() + 1;
        } else if let Some((_, title)) = parse_atx_heading(trimmed) {
            flush(
                &mut blocks,
                &mut cur,
                &mut chars,
                start,
                lineno.saturating_sub(1),
                &heading,
            );
            heading = Some(title);
            start = lineno;
            cur.push(line);
            chars += line.chars().count() + 1;
        } else if trimmed.is_empty() {
            flush(
                &mut blocks,
                &mut cur,
                &mut chars,
                start,
                lineno.saturating_sub(1),
                &heading,
            );
        } else {
            if cur.is_empty() {
                start = lineno;
            }
            cur.push(line);
            chars += line.chars().count() + 1;
            if chars >= 900 {
                flush(&mut blocks, &mut cur, &mut chars, start, lineno, &heading);
            }
        }
    }
    flush(
        &mut blocks,
        &mut cur,
        &mut chars,
        start,
        lines.len(),
        &heading,
    );
    blocks
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    match s.char_indices().nth(max_chars) {
        None => s.to_string(),
        Some((idx, _)) if max_chars == 1 => s[..idx].to_string(),
        Some((idx, _)) => {
            let prev = s
                .char_indices()
                .nth(max_chars - 1)
                .map(|(i, _)| i)
                .unwrap_or(idx);
            format!("{}…", s[..prev].trim_end())
        }
    }
}

#[derive(Debug, Clone)]
pub struct OutlineEntry {
    pub level: usize,
    pub line: usize,
    pub title: String,
}

fn scan_headings(lines: &[&str]) -> Vec<(usize, usize, String)> {
    let (mut out, mut fence) = (Vec::new(), None);
    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if let Some((fch, flen)) = fence {
            if is_closing_fence(trimmed, fch, flen) {
                fence = None;
            }
        } else if let Some(f) = opening_fence(trimmed) {
            fence = Some(f);
        } else if let Some((level, title)) = parse_atx_heading(trimmed) {
            out.push((i, level, title));
        }
    }
    out
}

pub fn extract_outline(markdown: &str, max_entries: usize) -> Vec<OutlineEntry> {
    let lines: Vec<&str> = markdown.lines().collect();
    scan_headings(&lines)
        .into_iter()
        .take(max_entries)
        .map(|(i, level, title)| OutlineEntry {
            level,
            line: i + 1,
            title,
        })
        .collect()
}

#[derive(Debug, Clone)]
pub struct SectionSlice {
    pub heading: String,
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

pub fn extract_section(markdown: &str, heading_query: &str) -> Option<SectionSlice> {
    let q = heading_query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let q_terms: HashSet<String> = tokenize(&q).into_iter().collect();
    let lines: Vec<&str> = markdown.lines().collect();
    let headings = scan_headings(&lines);

    let (chosen_idx, _) = headings
        .iter()
        .enumerate()
        .filter_map(|(idx, (_, _, title))| {
            let tl = title.to_lowercase();
            let score = if tl == q {
                100
            } else if tl.starts_with(&q) {
                85
            } else if tl.contains(&q) {
                70
            } else if !q_terms.is_empty() {
                let t_terms: HashSet<String> = tokenize(&tl).into_iter().collect();
                (q_terms.iter().filter(|t| t_terms.contains(*t)).count() * 50 / q_terms.len())
                    as u32
            } else {
                0
            };
            (score > 0).then_some((idx, score))
        })
        .max_by_key(|&(_, s)| s)?;

    let (start_idx, level, ref title) = headings[chosen_idx];
    let end_idx = headings[chosen_idx + 1..]
        .iter()
        .find(|&&(_, hl, _)| hl <= level)
        .map(|&(hl, _, _)| hl)
        .unwrap_or(lines.len());
    Some(SectionSlice {
        heading: title.clone(),
        start_line: start_idx + 1,
        end_line: end_idx,
        text: lines[start_idx..end_idx].join("\n").trim().to_string(),
    })
}

#[derive(Debug, Clone)]
pub struct FindWindow {
    pub start_line: usize,
    pub end_line: usize,
    pub text: String,
}

const DIACRITIC_FOLDS: &[(&str, char)] = &[
    ("áàâäãåāăą", 'a'),
    ("ćĉċčç", 'c'),
    ("ďđ", 'd'),
    ("éèêëēĕėęě", 'e'),
    ("ĝğġģ", 'g'),
    ("ĥħ", 'h'),
    ("íìîïĩīĭįı", 'i'),
    ("ĵ", 'j'),
    ("ķ", 'k'),
    ("ĺļľł", 'l'),
    ("ńņňñ", 'n'),
    ("óòôöõøōŏő", 'o'),
    ("ŕŗř", 'r'),
    ("śŝşš", 's'),
    ("ţťŧ", 't'),
    ("úùûüũūŭůűų", 'u'),
    ("ŵ", 'w'),
    ("ýÿŷ", 'y'),
    ("źżž", 'z'),
    ("\u{00a0}\u{2009}\u{202f}", ' '),
    ("\u{2018}\u{2019}", '\''),
    ("\u{201c}\u{201d}", '"'),
    ("\u{2013}\u{2014}", '-'),
];

pub fn fold_diacritics(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        for lc in ch.to_lowercase() {
            if matches!(lc, '\u{0300}'..='\u{036f}') {
                continue;
            }
            out.push(if lc.is_ascii() {
                lc
            } else {
                DIACRITIC_FOLDS
                    .iter()
                    .find(|(chars, _)| chars.contains(lc))
                    .map(|&(_, r)| r)
                    .unwrap_or(lc)
            });
        }
    }
    out
}

fn split_find_patterns(needle: &str) -> Vec<String> {
    let (mut parts, mut cur, mut chars) = (Vec::new(), String::new(), needle.chars().peekable());
    while let Some(ch) = chars.next() {
        if ch == '\\' && chars.peek() == Some(&'|') {
            cur.push('|');
            chars.next();
        } else if ch == '|' {
            if !cur.trim().is_empty() {
                parts.push(fold_diacritics(cur.trim()));
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        parts.push(fold_diacritics(cur.trim()));
    }
    parts
}

fn pattern_matches_folded(folded_line: &str, pattern: &str) -> bool {
    if !pattern.contains(".*") && !pattern.contains(".+") {
        return folded_line.contains(pattern);
    }
    let mut pos = 0;
    for seg in pattern
        .replace(".+", ".*")
        .split(".*")
        .filter(|s| !s.is_empty())
    {
        let Some(found) = folded_line[pos..].find(seg) else {
            return false;
        };
        pos += found + seg.len();
    }
    true
}

/// Case- and diacritic-insensitive search with `|` alternation (witness-packed), `\|` escaping,
/// lightweight `.*`/`.+` wildcards, and Unicode-safe long-line windowing.
pub fn find_in_text(
    text: &str,
    needle: &str,
    context_lines: usize,
    max_windows: usize,
) -> Vec<FindWindow> {
    let patterns = split_find_patterns(needle);
    if patterns.is_empty() {
        return Vec::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut per_pattern = vec![Vec::new(); patterns.len()];
    for (i, line) in lines.iter().enumerate() {
        let folded = fold_diacritics(line);
        for (p_idx, p) in patterns.iter().enumerate() {
            if pattern_matches_folded(&folded, p) {
                per_pattern[p_idx].push(i);
            }
        }
    }
    let witnesses: HashSet<usize> = per_pattern
        .iter()
        .filter_map(|h| h.first().copied())
        .collect();
    if witnesses.is_empty() {
        return Vec::new();
    }
    let mut all_hits: Vec<usize> = per_pattern.into_iter().flatten().collect();
    all_hits.sort_unstable();
    all_hits.dedup();

    let all_ranges = merge_line_ranges(&all_hits, lines.len(), context_lines);
    let chosen = if all_ranges.len() <= max_windows {
        all_ranges
    } else {
        let (mut kept, mut used) = (Vec::with_capacity(max_windows), HashSet::new());
        for (r_idx, &(s, e)) in all_ranges.iter().enumerate() {
            if kept.len() < max_windows && witnesses.iter().any(|&w| w >= s && w <= e) {
                kept.push((s, e));
                used.insert(r_idx);
            }
        }
        for (r_idx, &range) in all_ranges.iter().enumerate() {
            if kept.len() < max_windows && used.insert(r_idx) {
                kept.push(range);
            }
        }
        kept.sort_by_key(|&(s, _)| s);
        kept
    };
    let anchors: Vec<String> = patterns
        .iter()
        .flat_map(|p| {
            p.replace(".+", ".*")
                .split(".*")
                .filter(|s| s.len() >= 2)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect();
    chosen
        .iter()
        .map(|&(s, e)| {
            let text = lines[s..=e]
                .iter()
                .enumerate()
                .map(|(off, line)| {
                    format!(
                        "L{}: {}",
                        s + off + 1,
                        window_long_line(line, &anchors, 360)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            FindWindow {
                start_line: s + 1,
                end_line: e + 1,
                text,
            }
        })
        .collect()
}

fn merge_line_ranges(matched: &[usize], total: usize, ctx: usize) -> Vec<(usize, usize)> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for &m in matched {
        let (s, e) = (
            m.saturating_sub(ctx),
            (m + ctx).min(total.saturating_sub(1)),
        );
        if let Some(last) = ranges.last_mut()
            && s <= last.1 + 1
        {
            last.1 = last.1.max(e);
        } else {
            ranges.push((s, e));
        }
    }
    ranges
}

fn window_long_line(line: &str, patterns: &[String], max_chars: usize) -> String {
    let orig: Vec<char> = line.chars().collect();
    if orig.len() <= max_chars {
        return line.to_string();
    }
    let (mut folded, mut byte_to_orig, mut tmp) = (
        String::with_capacity(line.len()),
        Vec::with_capacity(line.len()),
        String::with_capacity(8),
    );
    for (idx, &ch) in orig.iter().enumerate() {
        tmp.clear();
        tmp.push(ch);
        let before = folded.len();
        folded.push_str(&fold_diacritics(&tmp));
        byte_to_orig.resize(byte_to_orig.len() + folded.len() - before, idx);
    }
    let Some(pos) = patterns
        .iter()
        .filter(|p| !p.is_empty())
        .filter_map(|p| folded.find(p.as_str()))
        .min()
        .and_then(|b| byte_to_orig.get(b).copied())
    else {
        return truncate_chars(line, max_chars);
    };
    let end = (pos.saturating_sub(max_chars / 2) + max_chars).min(orig.len());
    let start = end.saturating_sub(max_chars);
    let slice: String = orig[start..end].iter().collect();
    format!(
        "{}{slice}{}",
        if start > 0 { "…" } else { "" },
        if end < orig.len() { "…" } else { "" }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenize_truncate_outline_and_window_work_across_unicode() {
        let toks = tokenize("impl From<T> for next_line in 東京大学");
        for w in ["from", "for", "next_line", "東京", "京大", "大学"] {
            assert!(toks.contains(&w.to_string()));
        }
        assert_eq!(
            (
                truncate_chars("abc", 1),
                truncate_chars("abc", 3),
                truncate_chars("abcdef", 4)
            ),
            ("a".into(), "abc".into(), "abc…".into())
        );
        let line = format!("{} TARGET {}", "İ".repeat(250), "🚀".repeat(200));
        let w = window_long_line(&line, &["target".into()], 120);
        assert!(w.contains("TARGET") && w.chars().count() <= 124);
        let md = "````c\n#include <stdio.h>\n```\n# Fake Heading\n````\n\n# Real Heading\n\n#### Subheading\n";
        let outline = extract_outline(md, 10);
        assert_eq!(outline.len(), 2);
        assert_eq!(
            (outline[0].title.as_str(), outline[1].level),
            ("Real Heading", 4)
        );
    }

    #[test]
    fn highlights_find_witnesses_and_antispam_behave_accurately() {
        let md = "# Overview\n\nCafé naïve résumé.\n\n# Cancellation Safety\n\nUse `Lines::next_line` safely | Widget_Alpha | 42,000 |.\n";
        assert_eq!(
            extract_highlights(md, "cancel safe next_line", 2, 1000)[0]
                .heading
                .as_deref(),
            Some("Cancellation Safety")
        );
        assert!(
            find_in_text(md, "Cafe naive|resume", 0, 5)[0]
                .text
                .contains("Café")
        );
        assert!(
            find_in_text(md, r"\|.*Widget_Alpha|nonexistent", 0, 5)[0]
                .text
                .contains("42,000")
        );
        let long_doc = format!(
            "{}omega target\n",
            (0..10)
                .map(|i| format!("alpha {i}\n\n\n\n\n"))
                .collect::<String>()
        );
        let packed = find_in_text(&long_doc, "alpha|omega", 0, 3);
        assert_eq!(packed.len(), 3);
        assert!(packed.iter().any(|w| w.text.contains("omega target")));

        assert!(is_query_echo_spam(
            "https://agg.example/search/rust-async-tokio-guide",
            "Search results for rust async",
            "rust async tokio"
        ));
        assert!(!is_query_echo_spam(
            "https://en.wikipedia.org/wiki/C%2B%2B",
            "C++ - Wikipedia",
            "c++ templates guide"
        ));
        assert!(!is_query_echo_spam(
            "https://docs.github.com/en/rest/search/search",
            "REST API search",
            "github rest search api"
        ));
    }
}
