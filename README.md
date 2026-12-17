# crolly

An MZX native module written in **Rust** for the Mozhi language. It builds to
a verified `.mzx` container that users install **without a compiler or a source
checkout**.

## Build

```bash
mz pkg build --format mzx .
```

The `[build]` section uses `language = "rust"` (`cargo build --release`; the
cdylib is picked from `target/release/`). Requires a Rust toolchain. The
produced container is named for this machine's platform, e.g.
`build/crolly-linux-aarch64.mzx` (see `[release.platforms]`).

## Verify

```bash
bash tests/smoke.sh          # build + verify + inspect (platform-agnostic)
mz pkg inspect build/*.mzx   # manifest, exports, sha256 (no execution)
```

## Use from Mozhi

```text
import crolly

echo(crolly.add(20, 22))   # 42
```

## Layout

```text
crolly/
├── mozhi.toml                     # package manifest ([package]/[build]/[mzx]/[release])
├── Cargo.toml                     # Rust cdylib
├── src/lib.rs                     # Rust module source (exports add)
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
# bump the version in mozhi.toml ([package] version) and CHANGELOG.md, then:
git tag v0.1.1
git push origin v0.1.1
```

The tag push triggers `.github/workflows/release.yml`. Watch it under the
repo's **Actions** tab. `workflow_dispatch` also runs it (build/test only,
no release).

## Install (consumer side)

```bash
mz install github:mozhi-cb/crolly          # latest release
mz install github:mozhi-cb/crolly@v0.1.0   # pinned tag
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