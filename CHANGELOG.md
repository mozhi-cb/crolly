# Changelog

## 0.2.0 - 2026-12-17

- `crolly` is now a **search-engine + web-crawler library**.
- New exports:
  - `fetch(url)` — fetch a page (http/https), return title, text, links.
  - `crawl(seeds, max_pages, opts?)` — one-shot breadth-first spider with a
    visited-set / frontier tracker (`same_host`, `delay_ms`, `timeout_ms`).
  - `extract_links(html, base)` — resolve every `<a href>` to an absolute URL.
  - `normalize_url(url)` — lowercase scheme/host, drop default ports & fragment,
    resolve `.`/`..`.
  - `search_docs(docs, query, limit)` — one-shot BM25 search over a doc list.
  - Stateful BM25 index: `new_index` / `index_add` / `index_search` / `free_index`.
- HTTP via **ureq + rustls** (pure-Rust TLS + bundled roots — the `.mzx` has no
  system-OpenSSL dependency, so it stays portable). HTML parsing via **scraper**.
- Removed the `add` placeholder export from 0.1.0.

## 0.1.0 - 2026-12-17

- Initial scaffold for `crolly`.