#!/usr/bin/env python3
"""Static gate keeping documentation crate lists aligned with the workspace.

Checks README.md, README.zh-CN.md and docs/architecture/layering.md against the
root Cargo.toml workspace members:

- every workspace crate under foundation/, simulator/, entry/ and tools/ must
  be mentioned in each document;
- every tree entry named `rhetsim-*/` in those documents must correspond to a
  real workspace crate.

Component crates are intentionally grouped by category in README/layering and
test fixtures are internal, so neither is required to be listed individually.
"""

import re
import sys
import tempfile
from pathlib import Path

LAYERS = ("foundation", "simulator", "entry", "tools")
DOCS = ("README.md", "README.zh-CN.md", "docs/architecture/layering.md")
TREE_ENTRY = re.compile(r"^[│\s]*(?:├──|└──)\s+(rhetsim-[a-z0-9-]+)/", re.M)
CRATE_TOKEN = r"(?<![a-z0-9_-]){}(?![a-z0-9_-])"


def workspace_members(root: Path) -> list[str]:
    text = (root / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r"(?ms)^members\s*=\s*\[(.*?)\]", text)
    if not match:
        raise ValueError("missing workspace members list")
    return re.findall(r'"([^"]+)"', match.group(1))


def crate_name(root: Path, member: str) -> str:
    manifest = root / member / "Cargo.toml"
    if not manifest.is_file():
        raise ValueError(f"workspace member '{member}' has no Cargo.toml")
    text = manifest.read_text(encoding="utf-8")
    match = re.search(r'(?m)^name\s*=\s*"([^"]+)"', text)
    if not match:
        raise ValueError(f"workspace member '{member}' has no package name")
    return match.group(1)


def mentioned(text: str, crate: str) -> bool:
    return re.search(CRATE_TOKEN.format(re.escape(crate)), text) is not None


def check_tree(root: Path) -> list[str]:
    failures: list[str] = []
    try:
        members = workspace_members(root)
        known = {crate_name(root, member) for member in members}
        expected = {
            crate_name(root, member)
            for member in members
            if len(member.split("/")) == 2 and member.split("/")[0] in LAYERS
        }
    except (OSError, ValueError) as error:
        return [f"Cargo.toml: {error}"]

    for doc in DOCS:
        path = root / doc
        if not path.is_file():
            failures.append(f"{doc}: missing documentation file")
            continue
        text = path.read_text(encoding="utf-8")
        for crate in sorted(expected):
            if not mentioned(text, crate):
                failures.append(f"{doc}: missing workspace crate '{crate}'")
        for entry in sorted(set(TREE_ENTRY.findall(text))):
            if entry not in known:
                failures.append(
                    f"{doc}: tree entry '{entry}/' is not a workspace crate"
                )
    return failures


def write_fixture(root: Path) -> None:
    members = [
        "foundation/rhetsim-a",
        "foundation/rhetsim-dtb",
        "simulator/rhetsim-b",
        "entry/rhetsim-c",
        "tools/rhetsim-d",
    ]
    lines = ["[workspace]", "members = ["]
    lines.extend(f'    "{member}",' for member in members)
    lines.append("]")
    (root / "Cargo.toml").write_text("\n".join(lines) + "\n", encoding="utf-8")
    for member in members:
        crate = member.split("/")[-1]
        crate_dir = root / member
        crate_dir.mkdir(parents=True, exist_ok=True)
        (crate_dir / "Cargo.toml").write_text(
            f'[package]\nname = "{crate}"\nversion = "0.1.0"\nedition = "2021"\n',
            encoding="utf-8",
        )

    crates = " ".join(member.split("/")[-1] for member in members)
    tree = (
        "```text\n"
        "foundation/\n"
        "├── rhetsim-a/\n"
        "├── rhetsim-dtb/\n"
        "simulator/\n"
        "├── rhetsim-b/\n"
        "entry/\n"
        "├── rhetsim-c/\n"
        "tools/\n"
        "├── rhetsim-d/\n"
        "```\n"
    )
    for doc in DOCS:
        path = root / doc
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"# fixture\n\n{crates}\n\n{tree}", encoding="utf-8")


def self_test() -> int:
    with tempfile.TemporaryDirectory(prefix="rhetsim-doc-crates-") as tmp_name:
        tmp = Path(tmp_name)
        write_fixture(tmp)

        clean = check_tree(tmp)
        if clean:
            print("doc-crates self-test: clean fixture failed:", file=sys.stderr)
            for line in clean:
                print(f"  {line}", file=sys.stderr)
            return 1

        zh_path = tmp / "README.zh-CN.md"
        zh_text = zh_path.read_text(encoding="utf-8")
        zh_path.write_text(zh_text.replace("rhetsim-b", ""), encoding="utf-8")
        missing = check_tree(tmp)
        if not any(
            "README.zh-CN.md" in line
            and "missing workspace crate 'rhetsim-b'" in line
            for line in missing
        ):
            print(
                "doc-crates self-test: missing crate diagnostic not reported",
                file=sys.stderr,
            )
            for line in missing:
                print(f"  {line}", file=sys.stderr)
            return 1
        zh_path.write_text(zh_text, encoding="utf-8")

        layering_path = tmp / "docs/architecture/layering.md"
        layering_text = layering_path.read_text(encoding="utf-8")
        layering_path.write_text(
            layering_text + "\n```text\nsimulator/\n├── rhetsim-ghost/\n```\n",
            encoding="utf-8",
        )
        ghost = check_tree(tmp)
        if not any(
            "docs/architecture/layering.md" in line
            and "tree entry 'rhetsim-ghost/'" in line
            for line in ghost
        ):
            print(
                "doc-crates self-test: ghost tree entry not reported",
                file=sys.stderr,
            )
            for line in ghost:
                print(f"  {line}", file=sys.stderr)
            return 1

        print("doc-crates self-test: ok")
        return 0


def main() -> int:
    args = sys.argv[1:]
    if "--self-test" in args:
        return self_test()
    if len(args) > 1:
        print(f"usage: {sys.argv[0]} [--self-test] [rhetsim-src]", file=sys.stderr)
        return 2
    src = Path(args[0]) if args else Path(__file__).resolve().parent.parent
    if not src.is_dir():
        print(f"missing rhetsim source directory: {src}", file=sys.stderr)
        return 1
    failures = check_tree(src)
    if failures:
        for line in failures:
            print(line)
        return 1
    print("doc crate lists OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
