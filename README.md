# crolly

A **search-engine + web-crawler** native module for the Mozhi language, written
in **Rust**. It builds to a verified `.mzx` container that users install
**without a compiler or a source checkout**.

- **Spider** — `fetch` a page, `extract_links`, `normalize_url`.
- **Crawler** — one-shot breadth-first `crawl` with a visited-set / frontier
  tracker (multi-link tracking), same-host containment, and polite delays.
- **Search** — BM25-ranked full-text search, either one-shot (`search_docs`) or
  via a stateful index (`new_index` / `index_add` / `index_search`).

HTTP uses **ureq + rustls** (pure-Rust TLS + bundled root certificates), so the
compiled `.mzx` carries **no system-OpenSSL dependency** and stays portable.
HTML parsing uses **scraper**.

## Build

```bash
mz pkg build --format mzx .
```

`[build] language = "rust"` runs `cargo build --release` and wraps the cdylib.
The container is named for this machine's platform, e.g.
`build/crolly-linux-aarch64.mzx` (see `[release.platforms]`).

> Note: `mz pkg build` reuses an existing `build/crolly.so`. After changing
> Rust sources, run `rm -rf build` (or pass `--rebuild`) to force a recompile.

## Verify

```bash
bash tests/smoke.sh          # build + verify + inspect (platform-agnostic)
mz pkg inspect build/*.mzx   # manifest, exports, sha256 (no execution)
```

## API

| Export | Returns | Description |
| --- | --- | --- |
| `normalize_url(url)` | string | Lowercase scheme/host, drop default ports & fragment, resolve `.`/`..` |
| `extract_links(html, base)` | [url] | Every `<a href>` resolved against `base` (non-HTTP schemes dropped) |
| `fetch(url)` | map | `{ok, status, url, title, text, links, error}` |
| `crawl(seeds, max_pages, opts?)` | map | `{ok, pages, visited, crawled, error}` — BFS spider |
| `search_docs(docs, query, limit)` | [hit] | One-shot BM25 over `docs` |
| `new_index()` | int | Handle to a stateful BM25 index |
| `index_add(h, id, title, text, url)` | bool | Add a document to the index |
| `index_search(h, query, limit)` | [hit] | BM25 search the index |
| `free_index(h)` | bool | Release the index |

`crawl` opts: `{same_host: bool = true, delay_ms: int = 0, timeout_ms: int = 15000}`.
Each **hit** is `{id, title, url, score, snippet}`. Each crawled **page** is
`{url, status, title, text, links}`.

## Use from Mozhi

```text
import crolly

# Crawl a site (one page here; raise max_pages / same_host:false to go further)
let c = crolly.crawl(["https://example.com"], 25, {same_host: true, delay_ms: 100})

# Index what we crawled, then search it
let docs = []
for p in c.pages {
    docs.push({title: p.title, text: p.text, url: p.url})
}
let hits = crolly.search_docs(docs, "search engine", 10)
for h in hits {
    echo(h.title + "  (" + string(h.score) + ")")
}
```

Stateful index (build once, search many times):

```text
import crolly
let idx = crolly.new_index()
crolly.index_add(idx, "1", "Mozhi", "a full-stack language", "https://example.com/mozhi")
let r = crolly.index_search(idx, "language", 5)
crolly.free_index(idx)
```

## Layout

```text
crolly/
├── mozhi.toml                     # package manifest ([package]/[build]/[mzx]/[release])
├── Cargo.toml                     # Rust cdylib (ureq + scraper)
├── src/lib.rs                     # module: URL utils, spider, crawler, BM25 index
├── sdk/include/mzx_abi.h          # MZX ABI header (vendored reference)
├── tools/mzx_release_tools.py     # vendored release tooling (used by CI)
├── .github/workflows/release.yml  # self-contained MZX release pipeline
└── tests/smoke.sh                 # local build+verify
```

## Release (publishes a `.mzx` per platform)

The release pipeline is **self-contained** (it does not call the private
runtime repo's reusable workflow). Pushing a `v*` tag that matches the
manifest version builds on x86_64 **and** arm64, validates, smoke-tests, and
publishes a GitHub Release with one `.mzx` + `.sha256` per platform plus a
merged `release-manifest.json`.

```bash
# bump the version in mozhi.toml + Cargo.toml + src/lib.rs (VERSION) and
# CHANGELOG.md, then:
git tag v0.2.0
git push origin main --tags
```

The tag push triggers `.github/workflows/release.yml`. Watch it under the
repo's **Actions** tab. `workflow_dispatch` also runs it (build/test only,
no release).

## Install (consumer side)

```bash
mz install github:mozhi-cb/crolly          # latest release
mz install github:mozhi-cb/crolly@v0.2.0   # pinned tag
mz i @mozhi-cb/crolly                      # shorthand
```

The installer fetches `mozhi.toml`, resolves the release, downloads the
`.mzx` for **this machine's platform**, verifies the SHA-256 sidecar and the
container identity, and installs only `mozhi.toml` + `crolly.mzx` +
`metadata.json` — no source, no compiler needed.

## Notes

- `install = "binary-only"`: a missing/incompatible artifact is a hard error
  (it never silently falls back to source).
- Module code runs only when a Mozhi program imports it; install never
  executes it.
- Be a good citizen when crawling: keep `same_host: true`, set a `delay_ms`,
  and respect the target site's terms / robots policy.