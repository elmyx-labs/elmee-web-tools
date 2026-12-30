# Security Policy

## Threat Model

`web_search` and `web_fetch` sit between untrusted internet content and an LLM coding agent:

- **No JavaScript execution**: `web_fetch` is a pure Rust HTTP + HTML/Markdown parser. It never executes JavaScript, never loads third-party subresources, and never sends browser cookies.
- **SSRF protection with DNS pinning**:
  - `web_fetch` (and `web_search -H` inline highlights) blocks non-HTTP(S) schemes, internal hostnames (`localhost`, `*.localhost`, `*.local`, `*.internal`, `metadata.google.internal`), and all private/loopback/CGNAT/link-local/cloud-metadata/multicast/ULA/IPv6-transition IP ranges (`127.0.0.0/8`, `10.0.0.0/8`, `100.64.0.0/10`, `169.254.0.0/16`, `172.16.0.0/12`, `192.168.0.0/16`, `::1`, `::/96`, `64:ff9b::/96`, `2002::/16`, `2001::/32`, `fc00::/7`, `fe80::/10`, `::ffff:*`).
  - Automatic HTTP redirects are disabled; every redirect hop (max 8) is validated before connecting, and a custom `reqwest::dns::Resolve` validates the exact IP address dialed by the TCP connector to prevent DNS rebinding (TOCTOU).
  - Fetching local/private addresses requires explicit opt-in (`--allow-private` or `WEB_FETCH_ALLOW_PRIVATE=1`, or narrow VPN/split-horizon CIDR ranges via `WEB_FETCH_ALLOW_CIDRS`, rejecting `/0`) and is never written to the shared disk cache.
- **Prompt-injection hygiene**:
  - Untrusted page metadata (`Final URL`, `Title`, `Author`, `Published`, `Meta description`, section headings, and truncation outlines) and body text are enclosed inside `<fetched-web-content url="...">...</fetched-web-content>`, and search output inside `<web-search-results>...</web-search-results>`.
  - Closing delimiter tags inside untrusted content are neutralized case-insensitively (including whitespace before `>`), and XML attributes are escaped.
  - HTML comments (`<!-- ... -->`), `<script>`, `<style>`, `<noscript>`, `<template>`, and hidden DOM nodes (`hidden`, `aria-hidden="true"`, `display:none`, `visibility:hidden`, `opacity:0`, `font-size:0`, `clip-path:inset(100%)`) plus zero-width characters are stripped before Markdown conversion, and oversized inline `data:` URIs (`>= 256` bytes) are replaced with compact omission markers.
- **Bounded memory, recursion, and subprocess timeouts**:
  - HTTP responses are streamed with hard memory ceilings: 2 MiB for search APIs, 5 MiB for HTML/text/JSON, 15 MiB for PDF downloads, and 2 MiB for `pdftotext` output (with enforced timeout and excess-stdout draining to prevent SIGPIPE/deadlocks).
  - DOM traversal and `htmd` conversion enforce a 128-level nesting depth limit.
- **Credential & cache isolation**:
  - Keyed search APIs (`SERPER_API_KEY`, `BRAVE_API_KEY`, `KAGI_API_KEY`, `GOOGLE_API_KEY` + `GOOGLE_CSE_CX`, `EXA_API_KEY`, `TAVILY_API_KEY`, plus optional `GITHUB_TOKEN` / `OPENALEX_MAILTO` for higher public API quotas) are sent via a no-redirect HTTP client so credentials cannot leak cross-host, and HTTP errors strip query URLs before formatting.
  - `web_fetch` uses `GITHUB_TOKEN`/`GH_TOKEN` if set (and only invokes `gh auth token` when explicitly opted in via `WEB_TOOLS_USE_GH_CLI=1`), and never writes authenticated GitHub responses to disk cache.
  - Cache and pacing state directories are created with `0700` / `0600` permissions on Unix and refuse to follow symlinks.
- **Local-only SearXNG example**:
  - The optional `docker/docker-compose.yml` binds strictly to `127.0.0.1:8888` and requires a user-supplied `SEARXNG_SECRET`.

## Reporting a Vulnerability

Please report security issues privately via GitHub Security Advisories on `elmyx-labs/elmee-web-tools`.
