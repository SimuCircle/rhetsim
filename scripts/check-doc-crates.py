#!/usr/bin/env python3
"""Static gate keeping documentation crate lists aligned with the workspace.

Checks README.md, README.zh-CN.md and docs/architecture/layering.md against the
root Cargo.toml workspace members:

- every workspace crate under foundation/, simulator/, entry/ and tools/ must
  be mentioned in each document;
- every tree entry named `rhetsim-*/` in those documents must correspond to a
  real workspace crate and appear under its own top-level layer;
- every `rhetsim-*` crate-like token must name a real workspace crate (or an
  explicitly documented non-crate/historical name);
- layering.md must mention each layer's crates in that layer's section.

Component crates are intentionally grouped by category in README/layering and
test fixtures are internal, so neither is required to be listed individually.
"""

import re
import sys
import tempfile
from pathlib import Path

LAYERS = ("foundation", "simulator", "entry", "tools")
ALL_LAYERS = ("foundation", "simulator", "components", "entry", "tools")
DOCS = ("README.md", "README.zh-CN.md", "docs/architecture/layering.md")
TREE_ENTRY = re.compile(r"^[│\s]*(?:├──|└──)\s+(rhetsim-[a-z0-9-]+)/", re.M)
LAYER_LINE = re.compile(
    r"^[│\s]*(?:├──|└──)?\s*(foundation|simulator|components|entry|tests|tools)/",
    re.M,
)
CRATE_TOKEN = r"(?<![a-z0-9_-]){}(?![a-z0-9_-])"
ANY_CRATE_TOKEN = re.compile(r"(?<![a-z0-9_-])rhetsim-[a-z0-9-]+(?![a-z0-9_-])")
# Tokens that are not workspace crates: external repo, historical/planned
# names, prefixes, and test target names.
NON_CRATE_TOKENS = {
    "rhetsim-dev-platform",
    "rhetsim-core-time-tests",
    "rhetsim-cpu-profile",
    "rhetsim-exec-",
    "rhetsim-machines",
    "rhetsim-platform",
}
LAYER_SECTIONS = {
    "3": ("foundation",),
    "4": ("simulator",),
    "5": ("components",),
    "6": ("entry", "tools"),
}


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


def tree_layer_entries(text: str):
    """Yield (entry, layer) for `rhetsim-*/` entries found inside code blocks."""
    in_code = False
    layer = None
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith("```"):
            in_code = not in_code
            layer = None
            continue
        if not in_code:
            continue
        layer_match = LAYER_LINE.match(line)
        if layer_match:
            layer = layer_match.group(1)
            continue
        entry_match = TREE_ENTRY.search(line)
        if entry_match and layer:
            yield entry_match.group(1), layer


def layering_sections(text: str) -> dict[str, str]:
    sections = {}
    matches = list(re.finditer(r"(?m)^##\s+(\d+)\.[^\n]*$", text))
    for index, match in enumerate(matches):
        end = matches[index + 1].start() if index + 1 < len(matches) else len(text)
        sections[match.group(1)] = text[match.end() : end]
    return sections


def check_tree(root: Path) -> list[str]:
    failures: list[str] = []
    try:
        members = workspace_members(root)
        crate_members = {crate_name(root, member): member for member in members}
        known = set(crate_members)
        expected = {
            name
            for name, member in crate_members.items()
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
        for token in sorted(set(ANY_CRATE_TOKEN.findall(text))):
            if token not in known and token not in NON_CRATE_TOKENS:
                failures.append(
                    f"{doc}: references unknown crate-like token '{token}'"
                )
        for entry, layer in tree_layer_entries(text):
            if entry not in known:
                failures.append(
                    f"{doc}: tree entry '{entry}/' is not a workspace crate"
                )
                continue
            member = crate_members[entry]
            actual_layer = member.split("/", 1)[0]
            if actual_layer != layer:
                failures.append(
                    f"{doc}: tree entry '{entry}/' listed under {layer}/ "
                    f"but workspace member is {member}"
                )
        if doc == "docs/architecture/layering.md":
            sections = layering_sections(text)
            for number, layers in LAYER_SECTIONS.items():
                if number not in sections:
                    failures.append(
                        f"{doc}: missing layer section {number}. for {', '.join(layers)}"
                    )
                    continue
                section_text = sections[number]
                for crate in sorted(expected):
                    member = crate_members[crate]
                    if member.split("/", 1)[0] in layers and not mentioned(
                        section_text, crate
                    ):
                        failures.append(
                            f"{doc}: crate '{crate}' missing from section {number}. "
                            f"({', '.join(layers)})"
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
        if doc == "docs/architecture/layering.md":
            text = (
                "# fixture\n\n"
                "## 3. foundation\nrhetsim-a rhetsim-dtb\n\n"
                "## 4. simulator\nrhetsim-b\n\n"
                "## 5. components\nnone\n\n"
                "## 6. entry 与 tools\nrhetsim-c rhetsim-d\n\n"
                f"{tree}"
            )
        else:
            text = f"# fixture\n\n{crates}\n\n{tree}"
        path.write_text(text, encoding="utf-8")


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
        layering_path.write_text(layering_text, encoding="utf-8")

        # Semantic: crate-like token must exist.
        zh_path.write_text(
            zh_text + "\nSee `rhetsim-ghost` for details.\n", encoding="utf-8"
        )
        unknown = check_tree(tmp)
        if not any(
            "README.zh-CN.md" in line
            and "references unknown crate-like token 'rhetsim-ghost'" in line
            for line in unknown
        ):
            print(
                "doc-crates self-test: unknown crate token not reported",
                file=sys.stderr,
            )
            for line in unknown:
                print(f"  {line}", file=sys.stderr)
            return 1
        zh_path.write_text(zh_text, encoding="utf-8")

        # Semantic: tree entry must be under its workspace layer.
        zh_path.write_text(
            zh_text.replace(
                "```text\nfoundation/\n",
                "```text\nfoundation/\n├── rhetsim-b/\n",
                1,
            ),
            encoding="utf-8",
        )
        misplaced = check_tree(tmp)
        if not any(
            "tree entry 'rhetsim-b/' listed under foundation/" in line
            for line in misplaced
        ):
            print(
                "doc-crates self-test: misplaced tree layer not reported",
                file=sys.stderr,
            )
            for line in misplaced:
                print(f"  {line}", file=sys.stderr)
            return 1
        zh_path.write_text(zh_text, encoding="utf-8")

        # Semantic: layering.md must mention layer crates in their own section.
        layering_path.write_text(
            layering_text.replace("## 4. simulator\nrhetsim-b", "## 4. simulator\n"),
            encoding="utf-8",
        )
        role = check_tree(tmp)
        if not any(
            "crate 'rhetsim-b' missing from section 4." in line for line in role
        ):
            print(
                "doc-crates self-test: layer role mismatch not reported",
                file=sys.stderr,
            )
            for line in role:
                print(f"  {line}", file=sys.stderr)
            return 1

        print("doc-crates self-test: ok")
        return 0


def scope_summary(src: Path) -> str:
    try:
        members = workspace_members(src)
        layer_count = sum(1 for m in members if m.split("/", 1)[0] in LAYERS)
        return f"{len(DOCS)} docs, {len(members)} workspace crates ({layer_count} layer-listed)"
    except (OSError, ValueError):
        return f"{len(DOCS)} docs"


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
    print(f"doc crate lists OK: {scope_summary(src)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
