# Changelog

All notable changes to `elmee-web-tools` are documented here.

## [0.1.0] - 2026-12-30

Initial public release of `web_search` and `web_fetch`.

### Added
- Microkernel workspace (`core` + 5 independent `plugins/*` + thin `apps/web-tools` composition root) with strict one-way dependencies (`apps -> plugins -> core`).
- `web_search`: parallel `-q` batching (up to 8 queries) with canonical cross-query URL deduplication, `-H` (`--highlights`) single-call search + top-page BM25 passage extraction, 9 built-in zero-key public REST/RSS APIs (`github`, `stackoverflow`, `hackernews`, `mdn`, `crates.io`, `arxiv`, `openalex`, `wikipedia`, `google news`), 6 official & AI-native keyed APIs with cross-process cooldown failover (`serper`, `brave`, `kagi`, `google`, `exa`, `tavily`), optional SearXNG-compatible JSON client (`SEARXNG_URL`), structural query-echo spam filtering, and atomic disk cache (`WEB_TOOLS_SEARCH_TTL`).
- `web_fetch`: Markdown-first `Accept` negotiation, forgiving `scraper` + `htmd` CommonMark/GFM extraction with under-extraction fallback, `__NEXT_DATA__` / JSON-LD recovery, MathML/KaTeX LaTeX preservation, inline `data:` URI sanitization, DNS-pinned SSRF guard (`--allow-private`, `WEB_FETCH_ALLOW_CIDRS`), GitHub repos/trees/PRs/issues/blobs & StackExchange adapters, arXiv HTML5 & `pdftotext` PDF extraction (remote & local), parallel multi-URL fetching (up to 8 targets), diacritic-insensitive `--find` with witness packing, `--query` BM25 highlights, `--outline`, `--section`, `--lines`, `--raw` piping, and 15-minute atomic disk cache.
- Local-only `docker/` SearXNG example Compose stack and `skills/web-tools/` (`SKILL.md` + `AGENTS.md`) for coding agents.
