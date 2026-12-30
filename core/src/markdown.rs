//! Pure string-level Markdown utilities, inline `data:` URI sanitizer, and XML fence neutralizer.

pub fn opening_fence(trimmed_line: &str) -> Option<(char, usize)> {
    let first = trimmed_line
        .chars()
        .next()
        .filter(|&c| c == '`' || c == '~')?;
    let count = trimmed_line.chars().take_while(|&c| c == first).count();
    (count >= 3 && !(first == '`' && trimmed_line[count..].contains('`'))).then_some((first, count))
}

pub fn is_closing_fence(trimmed_line: &str, fch: char, min_len: usize) -> bool {
    let count = trimmed_line.chars().take_while(|&c| c == fch).count();
    count >= min_len && trimmed_line[count..].trim().is_empty()
}

pub fn normalize_markdown(input: &str) -> String {
    let (mut out, mut blank_run, mut fence) = (String::with_capacity(input.len()), 0usize, None);
    for raw in input.lines() {
        let line: String = raw
            .chars()
            .filter(|c| !matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}'))
            .collect();
        let trimmed_end = line.trim_end();
        let trimmed = trimmed_end.trim_start();
        if let Some((fch, flen)) = fence {
            out.push_str(trimmed_end);
            out.push('\n');
            if is_closing_fence(trimmed, fch, flen) {
                fence = None;
            }
            blank_run = 0;
            continue;
        }
        if let Some(f) = opening_fence(trimmed) {
            fence = Some(f);
            out.push_str(trimmed_end);
            out.push('\n');
            blank_run = 0;
        } else if trimmed.is_empty() {
            blank_run += 1;
            if blank_run == 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_run = 0;
            out.push_str(trimmed_end);
            out.push('\n');
        }
    }
    out.trim().to_string()
}

pub fn extract_md_title(md: &str) -> Option<String> {
    md.lines().take(25).find_map(|l| {
        l.trim()
            .strip_prefix("# ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

pub fn markdown_to_plain_text(md: &str) -> String {
    let (mut out, mut fence) = (String::with_capacity(md.len()), None);
    for line in md.lines() {
        let trimmed = line.trim_start();
        if let Some((fch, flen)) = fence {
            if is_closing_fence(trimmed, fch, flen) {
                fence = None;
            } else {
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        if let Some(f) = opening_fence(trimmed) {
            fence = Some(f);
            continue;
        }
        let mut s = trimmed;
        let hashes = s.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && s.as_bytes().get(hashes) == Some(&b' ') {
            s = s[hashes + 1..].trim_start();
        }
        while let Some(rest) = s.strip_prefix("> ") {
            s = rest;
        }
        out.push_str(&strip_inline_markdown(s));
        out.push('\n');
    }
    normalize_markdown(&out)
}

fn strip_inline_markdown(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let (mut out, mut i) = (String::with_capacity(s.len()), 0);
    while i < chars.len() {
        if chars[i] == '['
            && let Some(cb) = chars[i + 1..].iter().position(|&c| c == ']')
            && chars.get(i + 2 + cb) == Some(&'(')
            && let Some(cp) = chars[i + 3 + cb..].iter().position(|&c| c == ')')
        {
            out.extend(&chars[i + 1..i + 1 + cb]);
            i += 4 + cb + cp;
            continue;
        }
        if chars[i] == '`'
            && let Some(end) = chars[i + 1..].iter().position(|&c| c == '`')
        {
            out.extend(&chars[i + 1..i + 1 + end]);
            i += 2 + end;
            continue;
        }
        if chars.get(i..i + 2) == Some(&['*', '*'])
            && chars.get(i + 2).is_some_and(|c| !c.is_whitespace())
            && let Some(end) = chars[i + 2..].windows(2).position(|w| w == ['*', '*'])
            && end > 0
        {
            out.extend(&chars[i + 2..i + 2 + end]);
            i += 4 + end;
            continue;
        }
        if chars[i] == '*'
            && chars
                .get(i + 1)
                .is_some_and(|&c| !c.is_whitespace() && c != '*')
            && let Some(end) = chars[i + 1..].iter().position(|&c| c == '*')
            && end > 0
            && !chars[i + end].is_whitespace()
        {
            out.extend(&chars[i + 1..i + 1 + end]);
            i += 2 + end;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Replaces oversized inline `data:` URIs (`>= 256` bytes) with a compact placeholder without
/// ever slicing mid-UTF-8 codepoint.
pub fn sanitize_inline_data_uris(text: &str) -> String {
    let bytes = text.as_bytes();
    if bytes.len() < 260 {
        return text.to_string();
    }
    let (mut out, mut i, mut last, mut changed) = (String::with_capacity(text.len()), 0, 0, false);
    while i + 5 <= bytes.len() {
        if bytes[i..i + 5].eq_ignore_ascii_case(b"data:")
            && let Some((end, mime)) = scan_data_uri(bytes, i)
            && end - i >= 256
        {
            out.push_str(&text[last..i]);
            out.push_str(&format!("[inline {mime} omitted, {} bytes]", end - i));
            i = end;
            last = end;
            changed = true;
            continue;
        }
        i += 1;
    }
    if !changed {
        text.to_string()
    } else {
        out.push_str(&text[last..]);
        out
    }
}

fn scan_data_uri(bytes: &[u8], start: usize) -> Option<(usize, &str)> {
    let after = start + 5;
    let comma = (after..bytes.len().min(after + 128)).find(|&p| bytes[p] == b',')?;
    let header = std::str::from_utf8(&bytes[after..comma]).ok()?;
    if header
        .bytes()
        .any(|b| b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b'"' | b'\''))
    {
        return None;
    }
    let mime = header.split(';').next().unwrap_or("").trim();
    if !mime.is_empty() && !mime.contains('/') {
        return None;
    }
    let mut end = comma + 1;
    while end < bytes.len() {
        let b = bytes[end];
        if b.is_ascii_whitespace() || matches!(b, b')' | b']' | b'"' | b'\'' | b'<' | b'>') {
            break;
        }
        end += 1;
    }
    Some((end, if mime.is_empty() { "data" } else { mime }))
}

/// Neutralizes closing delimiter tags (any ASCII case or whitespace before `>`) so
/// attacker-controlled page/search content cannot escape the fence.
pub fn neutralize_closing_tag(s: &str, tag_lower: &str) -> String {
    let needle_len = 2 + tag_lower.len();
    if s.len() < needle_len {
        return s.to_string();
    }
    let (bytes, tag_bytes) = (s.as_bytes(), tag_lower.as_bytes());
    let (mut out, mut i) = (String::with_capacity(s.len()), 0);
    while i < bytes.len() {
        if i + needle_len <= bytes.len()
            && bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + needle_len].eq_ignore_ascii_case(tag_bytes)
            && bytes
                .get(i + needle_len)
                .is_none_or(|&b| b == b'>' || b.is_ascii_whitespace())
        {
            out.push_str("<\\/");
            out.push_str(&s[i + 2..i + needle_len]);
            i += needle_len;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_data_uris_and_fence_neutralization_handle_unicode() {
        assert_eq!(
            markdown_to_plain_text(
                "# Hello\n\nSee [Tokio](https://tokio.rs) **now** (`2 * 3` and *.rs).\n"
            ),
            "Hello\n\nSee Tokio now (2 * 3 and *.rs)."
        );
        let big = format!(
            "![img](data:image/png;base64,{}) и Data: привет",
            "A".repeat(400)
        );
        let clean = sanitize_inline_data_uris(&big);
        assert!(clean.contains("[inline image/png omitted,") && clean.contains("привет"));
        let mixed = neutralize_closing_tag(
            "a </Fetched-Web-Content> b </fetched-web-content > c",
            "fetched-web-content",
        );
        assert!(!mixed.to_ascii_lowercase().contains("</fetched-web-content"));
    }
}
