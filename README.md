<h1 align="center"><img src="assets/elmee-web-tools-logo.svg" alt="elmee-web-tools logo" width="440"></h1>

[![CI](https://github.com/elmyx-labs/elmee-web-tools/actions/workflows/ci.yml/badge.svg)](https://github.com/elmyx-labs/elmee-web-tools/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/elmyx-labs/elmee-web-tools)](https://github.com/elmyx-labs/elmee-web-tools/releases)
[![npm](https://img.shields.io/npm/v/@elmyx-labs/elmee-web-tools)](https://www.npmjs.com/package/@elmyx-labs/elmee-web-tools)
[![crates.io](https://img.shields.io/crates/v/elmee-web-tools)](https://crates.io/crates/elmee-web-tools)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)

**Two ~3.5 MB native Rust binaries for web search and page reading — built for coding agents, outperforming built-in server search using 2.9× fewer input tokens.**

`web_search` and `web_fetch` give any shell-capable coding agent ([elmee](https://github.com/elmyx-labs/elmee), Claude Code, Codex, Gemini CLI, opencode, Pi, Goose, and others) fast, token-disciplined access to the web with no Python, Node, Docker, or Chromium runtime to install. Developer, science, and news search work immediately with zero API keys over official REST/RSS APIs; general web search routes across six official and AI-native Search APIs (or an optional SearXNG-compatible endpoint); and `web_fetch` turns HTML, GitHub threads, StackExchange Q&A, arXiv papers, and PDFs into clean, navigable Markdown.

```sh
web_search -q "tokio select cancel safety" -q "tokio Lines next_line" -H   # parallel search + BM25 highlights
web_search "axum graceful shutdown" -c code                                # zero-key official developer APIs
web_fetch https://docs.rs/tokio/latest/tokio/macro.select.html --find "cancel safe|branch"
web_fetch https://arxiv.org/abs/2307.08691 --outline                       # cached, navigate like a source file
```

## Benchmarks

Built-in agent web search tools often dump bloated results into the prompt and burn through context on long sessions. `elmee-web-tools` beats live server search in accuracy and wall time while cutting prompt token usage nearly 3×.

### Paired Real-Web Suite (`n = 112`)

Evaluated on `gpt-6.2-sol` (`effort=medium`, 2026-12-31), comparing `elmee` + `elmee-web-tools` (using a local SearXNG-compatible backend) against `codex --web-search live` on the same 112 tasks (16 Coding-Web, 32 SimpleQA, 32 FRAMES, 32 BrowseComp) under identical hybrid deterministic + LLM grading.

| Arm | Pass | Rate | Med wall | Med input tokens | Cache hit | Med output tokens |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `elmee` + `elmee-web-tools` | **100/112** | **89.3%** | **12.0 s** | **16,438** (2.94× less) | **86.7%** | 304 |
| `codex --web-search live` | 98/112 | 87.5% | 14.1 s | 48,272 | 79.1% | 264 |

Exact paired sign test: 3 unique wins vs 1 (`p = 0.6250`, 97 both-pass, 11 both-fail) at 2.94× lower input token cost and 15% faster median wall time.

| Suite | `elmee` + `elmee-web-tools` | `codex --web-search live` |
| --- | ---: | ---: |
| BrowseComp (`n = 32`) | **29/32 (91%)** | 27/32 (84%) |
| Coding-Web (`n = 16`) | **14/16 (88%)** | 13/16 (81%) |
| FRAMES (`n = 32`) | **26/32 (81%)** | **26/32 (81%)** |
| SimpleQA (`n = 32`) | 31/32 (97%) | **32/32 (100%)** |

### Deterministic HTTP Fixtures (`n = 10`, offline)

Tested against local HTTP fixtures covering nested sections, hidden prompt-injection attempts, wide tables, redirects, multi-hop link chains, `Accept: text/markdown` negotiation, JSON, plain logs, and JS-SPA / HTTP 403 hints:

- **`elmee` + `elmee-web-tools`**: **10/10 (100.0%)**, median **1.0 call**, **0 failed calls**, **4.7 s** median wall, **5,510** median input tokens.

## Philosophy: read the web like a source file

Most agent web tools are either heavyweight browser wrappers or thin `curl` scripts that paste raw HTML into the context window. `elmee-web-tools` treats web pages the way coding agents already treat local codebases:

- **Context is the scarce resource.** Batch up to 8 queries with `-q` (cross-query URL deduplication), use `-H` to fetch the top pages and return only the highest-scoring BM25 passages in one shell call, and cap every output with 70/30 head-tail truncation so neither summaries nor conclusions are silently lost.
- **API-first, zero hidden scrapers.** Nine built-in official REST/RSS APIs (`github`, `stackoverflow`, `hackernews`, `mdn`, `crates.io`, `arxiv`, `openalex`, `wikipedia`, `google news`) work with no keys. General web search fails over automatically across six official and AI-native Search APIs with cross-process `429 Retry-After` pacing, or talks to any SearXNG-compatible JSON endpoint (`SEARXNG_URL`).
- **Navigate large pages without re-downloading.** `web_fetch` negotiates `Accept: text/markdown`, decodes non-UTF-8 charsets (`encoding_rs`), recovers `__NEXT_DATA__` / JSON-LD and MathML/KaTeX LaTeX, adapts GitHub repos/PRs/issues, StackExchange Q&A, arXiv HTML5, and PDFs (`pdftotext`), and caches the normalized document on disk for 15 minutes so follow-up `--outline`, `--section`, `--lines`, `--find`, and `--query` calls finish in ~5 ms.
- **Small, static, and modular.** `web_search` (3.6 MB) and `web_fetch` (3.4 MB) start in ~10 ms. Inside the workspace, a provider-neutral microkernel (`elmee-web-tools-core`) has zero HTML/XML/Markdown-parser dependencies; every search provider and fetch adapter is a separate, replaceable plugin.

## Install

One command downloads the prebuilt binaries from GitHub Releases, verifies their SHA-256 checksum, and installs `web_search` and `web_fetch` to `~/.local/bin` (macOS and Linux, x86_64 and arm64):

```sh
curl -fsSL https://raw.githubusercontent.com/elmyx-labs/elmee-web-tools/main/install.sh | sh
```

Or with npm or Cargo:

```sh
npm install -g @elmyx-labs/elmee-web-tools     # prebuilt platform binaries
cargo install --locked elmee-web-tools         # from crates.io (Rust 1.89+)
```

Or directly from git:

```sh
cargo install --git https://github.com/elmyx-labs/elmee-web-tools --locked elmee-web-tools
```

`ELMEE_WEB_TOOLS_INSTALL_DIR` changes the installer destination and `ELMEE_WEB_TOOLS_INSTALL_VERSION=v0.1.0` pins a release. Tagged releases ship checksummed tarballs for Linux (`x86_64` and `aarch64`, glibc and static musl) and macOS (Intel and Apple Silicon) with GitHub build provenance attestations.

Optional PDF extraction uses system `pdftotext` (`brew install poppler` on macOS, `sudo apt install poppler-utils` on Debian/Ubuntu). `elmee-web-tools` targets Unix (macOS and Linux).

## Use it

### `web_search`

```sh
# 1-call search + read: fetches top 3 pages in parallel and extracts BM25 passages inline
web_search -q "tokio select cancel safety" -q "tokio Lines next_line" -H

# Zero-key code, science, news, and precision intent lookups
web_search "axum graceful shutdown" -c code
web_search "flash attention" -c science
web_search "Rust programming language" -c news
web_search "arxiv 2307.08691"

# Language hint, domain filter, time range, explicit backend
web_search "async cancellation" -d docs.rs -t year -b brave
```

### `web_fetch`

```sh
# Parallel fetch (up to 8 URLs) with diacritic-insensitive OR search & long-line windowing
web_fetch URL1 URL2 --find "cancel safe|next_line"

# Extract highest-scoring BM25 passages for a topic
web_fetch URL --query "task update inputRequests"

# Navigate large docs without wasting tokens (15-min disk cache makes follow-ups ~5 ms)
web_fetch URL --outline
web_fetch URL --section "Cancellation safety"
web_fetch URL --lines 1-120

# Plain text, local HTML/PDF files, stdin pipes, or local dev servers
web_fetch URL --format text
cat page.html | web_fetch - --base-url https://example.com --outline
web_fetch http://localhost:3000 --allow-private
```

Run `web_search --help` or `web_fetch --help` for the complete CLI reference.

## Search backends

| Mode | Configuration | Engines / Behavior |
| --- | --- | --- |
| **Zero-key public APIs** | Built-in (`-b public` or automatic for `-c code\|science\|news` and precision intents) | GitHub, StackOverflow, HackerNews (Algolia), MDN, crates.io, arXiv Atom, OpenAlex, Wikipedia, Google News RSS; optional `GITHUB_TOKEN`, `OPENALEX_MAILTO` |
| **Official & AI-native APIs** | `SERPER_API_KEY`, `BRAVE_API_KEY`, `KAGI_API_KEY`, `GOOGLE_API_KEY` + `GOOGLE_CSE_CX`, `EXA_API_KEY`, `TAVILY_API_KEY` | Automatic failover with cross-process `429 Retry-After` cooldowns; select explicitly with `-b <name>` |
| **Self-hosted SearXNG** | `SEARXNG_URL` (defaults to `http://127.0.0.1:8888` when reachable) | Clean JSON client with date-operator sanitization and query relaxation; localhost Compose example in [`docker/docker-compose.yml`](docker/docker-compose.yml) |

## Wiring into your coding agent

- **Zero extra turns (recommended)**: append [`skills/web-tools/AGENTS.md`](skills/web-tools/AGENTS.md) to your agent's global instructions (`~/.elmee/AGENTS.md`, `~/.claude/CLAUDE.md`, etc.).
- **As a skill**: symlink [`skills/web-tools/`](skills/web-tools) into `~/.elmee/skills/web-tools` or `~/.agents/skills/web-tools`.

## What bounds the tools

Web pages and search snippets are untrusted input. `elmee-web-tools` enforces two boundaries by default:

- **DNS-pinned SSRF guard.** Every remote fetch resolves DNS first, rejects loopback, RFC 1918 private networks, CGNAT, link-local, cloud metadata (`169.254.169.254`), and IPv6 ULA/link-local addresses across the initial request and every redirect, and pins the HTTP client to the verified IP to prevent DNS rebinding. Local targets require `--allow-private` (or `WEB_FETCH_ALLOW_CIDRS`).
- **Untrusted-content fencing and URI hygiene.** Search outputs and fetched pages are wrapped with explicit data-only fences so page text cannot masquerade as instructions, and inline `data:` URIs are stripped before reaching the model.

See [SECURITY.md](SECURITY.md) for the full threat model and vulnerability reporting.

## How it is built

```text
apps/web-tools          the binaries: web_search and web_fetch, wiring plugins into core
      |
plugins/*               independent search providers, HTML converter, and URL/PDF adapters
      |
core                    provider-neutral microkernel: traits, SSRF guard, cache, ranking
```

Dependencies point strictly downward (`apps -> plugins -> core`). Only `apps/web-tools` knows which plugins exist.

| Crate | Responsibility |
| --- | --- |
| [`core/`](core) (`elmee-web-tools-core`) | Provider-neutral microkernel: `SearchProvider` / `FetchAdapter` / `HtmlConverter` / `PdfExtractor` traits, DNS-pinned SSRF guard, URL canonicalization, atomic TTL cache, cross-process 429 pacer, BM25 + `--find` + `--outline`/`--section` + anti-spam, `SearchRouter`, `FetchEngine`, prompt-injection fencing |
| [`plugins/search-public/`](plugins/search-public) (`elmee-web-tools-search-public`) | Nine zero-key official REST/RSS APIs + stateless precision intent router |
| [`plugins/search-apis/`](plugins/search-apis) (`elmee-web-tools-search-apis`) | Six keyed official & AI-native Search APIs (`serper`, `brave`, `kagi`, `google`, `exa`, `tavily`) with cooldown failover |
| [`plugins/search-searxng/`](plugins/search-searxng) (`elmee-web-tools-search-searxng`) | SearXNG-compatible JSON client (`SEARXNG_URL`) with date-operator sanitization and query relaxation |
| [`plugins/fetch-html/`](plugins/fetch-html) (`elmee-web-tools-fetch-html`) | Forgiving HTML-to-Markdown converter (`encoding_rs` + `scraper` + `htmd`), JSON-LD, `__NEXT_DATA__`, MathML/LaTeX, Cloudflare/SPA hints |
| [`plugins/fetch-adapters/`](plugins/fetch-adapters) (`elmee-web-tools-fetch-adapters`) | Structured URL adapters (GitHub repos/trees/PRs/issues, StackExchange Q&A, arXiv HTML5) + `pdftotext` PDF extractor |
| [`apps/web-tools/`](apps/web-tools) (`elmee-web-tools`) | Composition root and CLI binaries (`web_search`, `web_fetch`) |

## Documentation

| | |
| --- | --- |
| [`skills/web-tools/SKILL.md`](skills/web-tools/SKILL.md) | Agent usage guide: query patterns, `--find` / `--outline` workflows, fallback rules |
| [`skills/web-tools/AGENTS.md`](skills/web-tools/AGENTS.md) | Compact global-prompt snippet for zero-extra-turn agent setups |
| [`docker/docker-compose.yml`](docker/docker-compose.yml) | Localhost-only SearXNG example Compose stack |
| [`SECURITY.md`](SECURITY.md) | SSRF boundary, untrusted-content fencing, and vulnerability reporting |
| [`CHANGELOG.md`](CHANGELOG.md) | Release history |

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked -- --test-threads=1
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
cargo deny check licenses advisories
```

## License

Apache License 2.0 — see [LICENSE](LICENSE). Contributions are accepted under the same terms, as its section 5 states.
