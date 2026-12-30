# elmee-web-tools (`web_search` & `web_fetch`)

Fast, modular, token-economical Rust CLIs for web search and HTTP/HTML/PDF fetching — built for coding agents (`elmee`, `codex`, `claude`, `pi`, `opencode`, etc.).

- **Two ~3.5 MB native Rust binaries** (`web_search` 3.6 MB, `web_fetch` 3.4 MB), zero Python/Node/Docker/Chromium runtime, ~10 ms startup.
- **2.3–3.2× fewer input tokens than built-in server search at matching accuracy** — critical for local models and long agent sessions.
- **Modular microkernel workspace (`apps -> plugins -> core`)**: provider-neutral `core/` (no HTML/XML/Markdown-parser dependencies), 5 independent plugins, and a thin composition root (`apps/web-tools`).
- **Zero-key developer, science, and news search out of the box**: 9 built-in official REST/RSS APIs (`github`, `stackoverflow`, `hackernews`, `mdn`, `crates.io`, `arxiv`, `openalex`, `wikipedia`, `google news` RSS) + zero-quota intent routing (`arxiv ID`, `DOI`, `wiki `, `crate `, `mdn `, `site:*`).
- **6 official & AI-native Search APIs with automatic failover**: Serper, Brave Search API, Kagi, Google Custom Search JSON API, Exa, and Tavily — plus optional SearXNG-compatible endpoint (`SEARXNG_URL`).
- **Agent-native `web_fetch`**: `encoding_rs` charset decoding (UTF-8, Windows-1251, Shift_JIS, GBK, ISO-8859-1), forgiving content extraction + under-extraction fallback + `htmd` CommonMark/GFM serializer, `__NEXT_DATA__` / JSON-LD recovery, MathML/KaTeX LaTeX preservation, `Accept: text/markdown` negotiation, GitHub repo/tree/PR/issue adapter (with review threads & comment anchors), StackExchange Q&A & arXiv HTML5 / `pdftotext` PDF adapters, DNS-pinned SSRF guard, inline `data:` URI sanitization, and source-file-style navigation (diacritic-insensitive `--find "a|b"` with witness packing, BM25 `--query`, `--outline`, `--section`, `--lines`, 70/30 head-tail truncation, local HTML/PDF files & `stdin`).

---

## Install

### Prebuilt binaries (npm)
```sh
npm install -g @elmyx-labs/elmee-web-tools
```

### From crates.io (Rust 1.89+)
```sh
cargo install --locked elmyx-web-tools
```

### From source
```sh
cargo install --path apps/web-tools --locked
```

Optional PDF extraction uses system `pdftotext` (`brew install poppler` on macOS, `sudo apt install poppler-utils` on Debian/Ubuntu).

---

## Architecture

Dependencies point strictly one way (`apps -> plugins -> core`). Only `apps/web-tools` knows which plugins exist.

```text
apps/web-tools  ──▶  plugins/*  ──▶  core (web-tools-core)
```

| Crate | Responsibility |
| --- | --- |
| [`core/`](core) (`web-tools-core`) | Provider-neutral microkernel: `SearchProvider` / `FetchAdapter` / `HtmlConverter` / `PdfExtractor` traits, DNS-pinned SSRF guard, URL canonicalization, atomic TTL cache, cross-process 429 pacer, BM25 + `--find` + `--outline`/`--section` + anti-spam, `SearchRouter`, `FetchEngine`, prompt-injection fencing |
| [`plugins/search-public/`](plugins/search-public) | 9 zero-key official REST/RSS APIs (`github`, `stackoverflow`, `hackernews`, `mdn`, `crates.io`, `arxiv`, `openalex`, `wikipedia`, `google news`) + stateless intent router |
| [`plugins/search-apis/`](plugins/search-apis) | 6 keyed official & AI-native Search APIs (`serper`, `brave`, `kagi`, `google`, `exa`, `tavily`) with cooldown failover |
| [`plugins/search-searxng/`](plugins/search-searxng) | Clean SearXNG-compatible JSON client (`SEARXNG_URL`) with date-operator sanitization and query relaxation |
| [`plugins/fetch-html/`](plugins/fetch-html) | Forgiving HTML→Markdown converter (`encoding_rs` + `scraper` + `htmd`), JSON-LD, `__NEXT_DATA__`, MathML/LaTeX, Cloudflare/SPA hints |
| [`plugins/fetch-adapters/`](plugins/fetch-adapters) | Structured URL adapters (GitHub repos/trees/PRs/issues, StackExchange Q&A, arXiv HTML5) + `pdftotext` PDF extractor |
| [`apps/web-tools/`](apps/web-tools) | Composition root and CLI binaries (`web_search`, `web_fetch`) |

---

## Search Backends

`web_search` is 100% API-first with zero hidden scrapers:

1. **Zero-key built-in official APIs (works immediately with no setup, or force with `-b public`)**:
   - `-c code` → GitHub, StackOverflow, HackerNews (Algolia), MDN, crates.io (parallel with 600 ms quorum cutoff; used automatically when `SEARXNG_URL` is not explicitly set)
   - `-c science` → arXiv Atom API + OpenAlex Works API
   - `-c news` → Google News RSS
   - Precision intents in `general`: `arxiv 2307.08691`, `doi 10.48550/...`, `wiki <topic>`, `crate <name>`, `mdn <topic>`, `site:github.com ...`
   - Optional higher-quota env vars: `GITHUB_TOKEN`, `OPENALEX_MAILTO`
2. **Official & AI-native Search APIs (for general web search & high-load research)**:
   Set one or more keys and `web_search` automatically fails over across them (respecting `429 Retry-After` cooldowns across CLI invocations):
   - Official SERP APIs: `SERPER_API_KEY`, `BRAVE_API_KEY`, `KAGI_API_KEY`, `GOOGLE_API_KEY` + `GOOGLE_CSE_CX`
   - AI-Native APIs: `EXA_API_KEY`, `TAVILY_API_KEY`
   - Select any explicitly with `-b <name>`.
3. **Optional self-hosted SearXNG-compatible endpoint**:
   Set `SEARXNG_URL` (defaults to `http://127.0.0.1:8888` if reachable). A localhost-only example Compose stack lives in [docker/docker-compose.yml](docker/docker-compose.yml):
   ```sh
   cd docker && SEARXNG_SECRET="$(openssl rand -hex 32)" docker compose up -d
   ```

---

## Usage

### `web_search`
```sh
# 1-call search + read: fetches top 3 pages in parallel and extracts BM25 passages inline
web_search -q "tokio select cancel safety" -q "tokio Lines next_line" -H

# Zero-key code, science, news, and intent lookups
web_search "axum graceful shutdown" -c code
web_search "flash attention" -c science
web_search "Rust programming language" -c news
web_search "arxiv 2307.08691"

# Language hint, domain filter, time range, pagination, explicit backend
web_search "запрос" -l ru -H
web_search "async cancellation" -d docs.rs -t year -b brave
```

### `web_fetch`
```sh
# Parallel fetch (up to 8 URLs) with diacritic-insensitive `a|b|c` OR search & long-line windowing
web_fetch URL1 URL2 --find "cancel safe|next_line"

# Extract highest-scoring BM25 passages
web_fetch URL --query "task update inputRequests"

# Navigate large docs without wasting tokens (15-min disk cache makes follow-ups ~5 ms)
web_fetch URL --outline
web_fetch URL --section "Cancellation safety"
web_fetch URL --lines 1-120

# Plain text output, local HTML/PDF files, or stdin pipes
web_fetch URL --format text
cat page.html | web_fetch - --base-url https://example.com --outline
web_fetch http://localhost:3000 --allow-private
```

---

## Wiring into Your Coding Agent

- **Zero extra turns (recommended)**: append [skills/web-tools/AGENTS.md](skills/web-tools/AGENTS.md) to your agent's global instructions (`~/.elmee/AGENTS.md`, `~/.claude/CLAUDE.md`, etc.).
- **As a skill**: symlink `skills/web-tools/` into `~/.elmee/skills/web-tools` or `~/.agents/skills/web-tools`.

---

## Benchmarks

Evaluated on `gpt-6.2-sol` (`effort=medium`, 2026-12-30) comparing **`elmee` + `elmee-web-tools`** (using a local SearXNG-compatible backend) against **`codex --web-search live`** on identical tasks with hybrid deterministic + LLM grading.

### Paired Real-Web Suite (`n = 112`: 16 Coding-Web + 32 SimpleQA + 32 FRAMES + 32 BrowseComp)

| Arm | Pass | Rate | Med turns | Med calls | Med wall | Med input tok | Cache hit | Med output tok |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `elmee` + `elmee-web-tools` | 98/112 | **87.5%** | 5.0 | 3.0 | 14.6 s | **21,141** (2.28× less) | **86.3%** | 361 |
| `codex --web-search live` | 98/112 | **87.5%** | 1.0 | 2.0 | 14.1 s | 48,272 | 79.1% | 264 |

Exact paired sign test: `p = 1.0000` (2 unique wins each — exact tie).

| Suite | `elmee` + `elmee-web-tools` | `codex --web-search live` |
| --- | ---: | ---: |
| Coding-Web (`n = 16`) | **15/16 (94%)** | 13/16 (81%) |
| SimpleQA (`n = 32`) | **32/32 (100%)** | **32/32 (100%)** |
| FRAMES (`n = 32`) | **26/32 (81%)** | **26/32 (81%)** |
| BrowseComp (`n = 32`) | 25/32 (78%) | **27/32 (84%)** |

### Deterministic HTTP Fixtures (`n = 10`, zero external network)

Covers nested sections, hidden prompt-injection fencing, wide tables, redirects, multi-hop link chains, `Accept: text/markdown` negotiation, JSON, plain logs, and JS-SPA / HTTP 403 hints:

- **`elmee` + `elmee-web-tools`**: **10/10 (100.0%)**, median **1.0 call**, **0 failed calls**, **4.7 s** med wall, **5,510** med input tokens.

---

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked -- --test-threads=1
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo deny check licenses advisories
```

---

## License

Apache-2.0 — see [LICENSE](LICENSE). Security model, DNS-pinned SSRF protection, and untrusted-content fencing are documented in [SECURITY.md](SECURITY.md).
