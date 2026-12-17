#!/usr/bin/env python3
"""mzx_release_tools.py — CI helpers for MZX library module releases.

Subcommands:
  validate-meta <mozhi.toml> <github-ref> [--env-file PATH]
      Read and validate the binary release configuration, write a
      build-meta.env file, and enforce tag/version agreement for v* tags.
  detect-language <mozhi.toml>
      Print the [build] language id ("" when unset).
  platform-artifact <mozhi.toml> <platform-triple>
      Print the [release.platforms] artifact filename for the triple
      (empty when the release does not declare one).
  release-manifest <name> <version> <artifact> <sha256> <platform>
      Print the per-platform release-manifest.json fragment.
  merge-release-manifest <out.json> <fragment.json> [<fragment.json> ...]
      Merge per-platform fragments into release-manifest.json and reject
      duplicate artifact filenames across platforms (they would silently
      overwrite each other on the GitHub Release).

Exit code 0 = OK; any non-zero aborts the workflow. Never executes
package code.
"""
import json
import os
import re
import sys


def read_section(text: str, name: str) -> str:
    m = re.search(rf"(?ms)^\[{re.escape(name)}\]\s*$(.*?)(?=^\[|\Z)", text)
    return m.group(1) if m else ""


def read_value(text: str, section: str, key: str) -> str:
    body = read_section(text, section)
    m = re.search(rf'^{key}\s*=\s*(?:"([^"]*)"|\'([^\']*)\'|([^\s#]+))',
                  body, re.M)
    if not m:
        return ""
    for g in m.groups():
        if g is not None:
            return g
    return ""


def cmd_validate_meta(argv: list[str]) -> int:
    if len(argv) < 2:
        print("usage: validate-meta <mozhi.toml> <github-ref> [--env-file PATH]",
              file=sys.stderr)
        return 2
    manifest, github_ref = argv[0], argv[1]
    env_file = argv[argv.index("--env-file") + 1] if "--env-file" in argv else None
    try:
        text = open(manifest, encoding="utf-8").read()
    except OSError as e:
        print(f"::error::cannot read {manifest}: {e}", file=sys.stderr)
        return 1

    name = read_value(text, "package", "name")
    version = read_value(text, "package", "version")
    if not re.fullmatch(r"[a-z0-9_\-]{1,64}", name or ""):
        print(f"::error::invalid [package] name: {name!r}", file=sys.stderr)
        return 1
    if not re.fullmatch(r"\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?", version or ""):
        print(f"::error::invalid [package] version: {version!r}", file=sys.stderr)
        return 1
    if read_value(text, "release", "enabled").lower() != "true":
        print('::error::[release] enabled must be true for an MZX release',
              file=sys.stderr)
        return 1
    if read_value(text, "release", "format") != "mzx":
        print('::error::[release] format must be "mzx"', file=sys.stderr)
        return 1
    artifact = read_value(text, "release", "artifact") or f"{name}.mzx"
    if not re.fullmatch(r"[A-Za-z0-9._\-]+\.mzx", artifact):
        print(f"::error::invalid [release] artifact: {artifact!r}", file=sys.stderr)
        return 1
    module = read_value(text, "mzx", "module")
    if not re.fullmatch(r"[A-Za-z0-9_]{1,128}", module or ""):
        print(f"::error::invalid [mzx] module: {module!r}", file=sys.stderr)
        return 1
    exports = re.findall(
        r'^([A-Za-z0-9_]+)\s*=\s*("variadic"|-?\d+)',
        read_section(text, "mzx.exports"), re.M)
    if not exports:
        print("::error::[mzx.exports] must declare at least one export",
              file=sys.stderr)
        return 1

    tag = github_ref[10:] if github_ref.startswith("refs/tags/") else ""
    if tag:
        if not re.fullmatch(r"v\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?", tag):
            print(f"::error::release tag {tag!r} must look like v1.0.0",
                  file=sys.stderr)
            return 1
        if tag[1:] != version:
            print(f"::error::tag {tag} does not match manifest version {version}",
                  file=sys.stderr)
            return 1

    if env_file:
        with open(env_file, "w", encoding="utf-8") as fh:
            fh.write(f"name={name}\nversion={version}\n"
                     f"artifact={artifact}\nmodule={module}\n")
    print(f"validated: {name} {version} -> {artifact} (module {module}, "
          f"{len(exports)} export(s))")
    return 0


def cmd_detect_language(argv: list[str]) -> int:
    if not argv:
        print("usage: detect-language <mozhi.toml>", file=sys.stderr)
        return 2
    text = open(argv[0], encoding="utf-8").read()
    lang = read_value(text, "build", "language").lower()
    if lang and lang not in ("c", "cpp", "c++", "rust", "go"):
        print(f"::warning::unknown [build] language '{lang}' — "
              f"set build_command explicitly", file=sys.stderr)
    print(lang)
    return 0


def platform_entries(text: str) -> dict[str, str]:
    """[release.platforms] entries: flat table keys and
    [release.platforms.<triple>] subtable `artifact` keys."""
    out: dict[str, str] = {}
    body = read_section(text, "release.platforms")
    for line in body.splitlines():
        m = re.match(r'^\s*([A-Za-z0-9._+\-]+)\s*=\s*"([^"]+)"', line)
        if m:
            out[m.group(1)] = m.group(2)
    for m in re.finditer(
            r"(?ms)^\[release\.platforms\.([^\]]+)\]\s*$(.*?)(?=^\[|\Z)",
            text):
        triple = m.group(1).strip()
        art = re.search(r'^artifact\s*=\s*"([^"]+)"', m.group(2), re.M)
        if art:
            out[triple] = art.group(1)
    return out


def cmd_platform_artifact(argv: list[str]) -> int:
    if len(argv) != 2:
        print("usage: platform-artifact <mozhi.toml> <platform-triple>",
              file=sys.stderr)
        return 2
    text = open(argv[0], encoding="utf-8").read()
    print(platform_entries(text).get(argv[1], ""))
    return 0


def cmd_release_manifest(argv: list[str]) -> int:
    # Accept the 5 positional args plus an optional "--abi N" flag (the
    # release workflow reads the ABI from mozhi.toml and passes it through).
    abi = 1
    pos: list[str] = []
    i = 0
    while i < len(argv):
        if argv[i] == "--abi":
            if i + 1 >= len(argv):
                print("error: --abi requires a value", file=sys.stderr)
                return 2
            try:
                abi = int(argv[i + 1])
            except ValueError:
                print("error: --abi must be an integer", file=sys.stderr)
                return 2
            i += 2
        else:
            pos.append(argv[i])
            i += 1
    if len(pos) != 5:
        print("usage: release-manifest <name> <version> <artifact> <sha256> "
              "<platform> [--abi N]", file=sys.stderr)
        return 2
    name, version, artifact, sha, platform = pos
    doc = {
        "name": name,
        "version": version,
        "abi": abi,
        "platform": platform,
        "artifact": artifact,
        "artifact_sha256": sha,
        "format": "MZXL/1",
    }
    print(json.dumps(doc, indent=2))
    return 0


def cmd_merge_release_manifest(argv: list[str]) -> int:
    if len(argv) < 2:
        print("usage: merge-release-manifest <out.json> <fragment.json> ...",
              file=sys.stderr)
        return 2
    out_path, fragments = argv[0], argv[1:]
    platforms: dict[str, dict] = {}
    seen_artifacts: dict[str, str] = {}
    base: dict = {}
    for frag_path in fragments:
        try:
            frag = json.load(open(frag_path, encoding="utf-8"))
        except (OSError, ValueError) as e:
            print(f"::error::cannot read fragment {frag_path}: {e}",
                  file=sys.stderr)
            return 1
        plat = frag.get("platform", "")
        art = frag.get("artifact", "")
        if not plat or not art:
            print(f"::error::fragment {frag_path} lacks platform/artifact",
                  file=sys.stderr)
            return 1
        if plat in platforms:
            print(f"::error::platform '{plat}' declared twice "
                  f"({frag_path})", file=sys.stderr)
            return 1
        if art in seen_artifacts and seen_artifacts[art] != plat:
            print("::error::artifact filename used by two platforms: "
                  f"'{art}' is declared for '{seen_artifacts[art]}' and "
                  f"'{plat}' — give every platform its own file via "
                  "[release.platforms] in mozhi.toml, or the Release upload "
                  "would silently overwrite one with the other",
                  file=sys.stderr)
            return 1
        seen_artifacts[art] = plat
        base = {k: v for k, v in frag.items()
                if k in ("name", "version", "abi", "format")}
        platforms[plat] = frag
    if not platforms:
        print("::error::no fragments given", file=sys.stderr)
        return 1
    doc = dict(base)
    doc["platforms"] = platforms
    with open(out_path, "w", encoding="utf-8") as fh:
        json.dump(doc, fh, indent=2)
        fh.write("\n")
    print(f"merged {len(platforms)} platform(s) -> {out_path}: "
          + ", ".join(sorted(platforms)))
    return 0


def main() -> int:
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    cmd, rest = sys.argv[1], sys.argv[2:]
    if cmd == "validate-meta":
        return cmd_validate_meta(rest)
    if cmd == "detect-language":
        return cmd_detect_language(rest)
    if cmd == "platform-artifact":
        return cmd_platform_artifact(rest)
    if cmd == "release-manifest":
        return cmd_release_manifest(rest)
    if cmd == "merge-release-manifest":
        return cmd_merge_release_manifest(rest)
    print(f"unknown subcommand: {cmd}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
