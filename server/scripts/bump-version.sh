#!/usr/bin/env bash
# Bump the DroppedNeedle workspace crate version across server/Cargo.toml,
# server/tool/Cargo.toml, and the workspace package entries in server/Cargo.lock.
#
# Usage: server/scripts/bump-version.sh <major.minor.patch>
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "usage: $0 <major.minor.patch>" >&2
  exit 2
fi

version="${1#v}"
if [[ ! "$version" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
  echo "error: '$1' is not a core semver version (expected e.g. 3.5.0)" >&2
  exit 2
fi

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

python3 - "$repo_root" "$version" <<'PY'
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1])
new_version = sys.argv[2]

def rewrite(path: pathlib.Path, fn) -> None:
    original = path.read_text(encoding="utf-8")
    updated = fn(original)
    if updated != original:
        path.write_text(updated, encoding="utf-8")

# 1. server/Cargo.toml: [workspace.package] version and droppedneedle-* workspace deps.
def update_workspace_toml(text: str) -> str:
    out = []
    section = ""
    for line in text.splitlines(keepends=True):
        m = re.match(r"^\s*\[([^\]]+)\]\s*$", line)
        if m:
            section = m.group(1).strip()
        elif section == "workspace.package" and re.match(r"^version\s*=", line):
            line = re.sub(r'version\s*=\s*"[^"]+"', f'version = "{new_version}"', line, count=1)
        elif section == "workspace.dependencies" and re.match(r"^droppedneedle-[a-z0-9_-]+\s*=", line):
            line = re.sub(r'version\s*=\s*"[^"]+"', f'version = "{new_version}"', line, count=1)
        out.append(line)
    return "".join(out)

rewrite(root / "server" / "Cargo.toml", update_workspace_toml)

# 2. server/tool/Cargo.toml: path dependency on root droppedneedle crate.
def update_tool_toml(text: str) -> str:
    return re.sub(
        r'(^droppedneedle\s*=\s*\{[^}\n]*path\s*=\s*"\.\."[^}\n]*version\s*=\s*")[^"]+(")',
        rf'\g<1>{new_version}\2',
        text,
        flags=re.MULTILINE,
    )

rewrite(root / "server" / "tool" / "Cargo.toml", update_tool_toml)

# 3. server/Cargo.lock: only workspace [[package]] blocks whose Cargo.toml uses
# version.workspace = true (skips fixed-version helper crates like droppedneedle-testkit).
workspace_packages = set()
for cargo_toml in (root / "server").glob("**/Cargo.toml"):
    content = cargo_toml.read_text(encoding="utf-8")
    if re.search(r"^\s*version\.workspace\s*=\s*true\s*$", content, flags=re.MULTILINE):
        pkg_section = re.search(r"^\s*\[package\]\s*$(.*?)(?=^\s*\[|\Z)", content, flags=re.MULTILINE | re.DOTALL)
        if pkg_section:
            name_m = re.search(r'^\s*name\s*=\s*"([^"]+)"', pkg_section.group(1), flags=re.MULTILINE)
            if name_m:
                workspace_packages.add(name_m.group(1))

def update_lock(text: str) -> str:
    blocks = text.split("\n[[package]]\n")
    updated = [blocks[0]]
    for block in blocks[1:]:
        name_m = re.search(r'^name\s*=\s*"([^"]+)"', block, flags=re.MULTILINE)
        has_source = re.search(r'^source\s*=', block, flags=re.MULTILINE) is not None
        if name_m and not has_source and name_m.group(1) in workspace_packages:
            block = re.sub(
                r'^(version\s*=\s*")[^"]+(")',
                rf'\g<1>{new_version}\2',
                block,
                count=1,
                flags=re.MULTILINE,
            )
        updated.append(block)
    return "\n[[package]]\n".join(updated)

rewrite(root / "server" / "Cargo.lock", update_lock)
PY
