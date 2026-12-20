#!/usr/bin/env bash
# Enforce the repository layer dependency direction.
#
# Rules:
# - foundation/ crates may depend only on foundation crates (and externals);
#   no dependency kind may point at simulator/, components/, entry/, tests/
#   or tools/.
# - simulator/ crates' normal/build dependencies may not point at concrete
#   components/, entry/, tests/ or tools/; they may depend on foundation/,
#   simulator/ and externals. Simulator dev-dependencies may use concrete
#   components as test fixtures.
# - entry/rhetsim-cli dependencies may point at foundation, simulator,
#   externals, or the entry rhetsim-builtin (and tools only as dev-deps);
#   no dependency kind may point at components/ or tests/ fixtures.
# - rhetsim-manifest must not depend on rhetsim-realizer (any kind).
#
# Pass --self-test to run synthetic negative and positive fixtures for these
# rules without touching the workspace.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MANIFEST="$ROOT/Cargo.toml"
SELF_TEST=0
while [ $# -gt 0 ]; do
    case "$1" in
        --manifest-path) MANIFEST="$2"; shift 2 ;;
        --manifest-path=*) MANIFEST="${1#*=}"; shift ;;
        --self-test) SELF_TEST=1; shift ;;
        --help|-h)
            echo "usage: $0 [--manifest-path PATH] [--self-test]"
            exit 0
            ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [ "$SELF_TEST" -eq 1 ]; then
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/foundation/f/src" "$tmp/simulator/s/src" "$tmp/tests/t/src" "$tmp/components/c/src" "$tmp/entry/rhetsim-cli/src" "$tmp/tools/tool/src"
    cat > "$tmp/Cargo.toml" <<'TOML'
[workspace]
resolver = "2"
members = ["foundation/f", "simulator/s", "tests/t", "components/c", "entry/rhetsim-cli", "tools/tool"]
TOML
    for spec in "foundation/f:f" "tests/t:t" "components/c:c" "tools/tool:tool"; do
        dir="${spec%%:*}"; name="${spec##*:}"
        cat > "$tmp/$dir/Cargo.toml" <<TOML
[package]
name = "$name"
version = "0.1.0"
edition = "2021"
TOML
        : > "$tmp/$dir/src/lib.rs"
    done
    cat > "$tmp/simulator/s/Cargo.toml" <<'TOML'
[package]
name = "s"
version = "0.1.0"
edition = "2021"
[dependencies]
f = { path = "../../foundation/f" }
TOML
    : > "$tmp/simulator/s/src/lib.rs"
    cat > "$tmp/entry/rhetsim-cli/Cargo.toml" <<'TOML'
[package]
name = "rhetsim-cli"
version = "0.1.0"
edition = "2021"
[dependencies]
f = { path = "../../foundation/f" }
TOML
    : > "$tmp/entry/rhetsim-cli/src/lib.rs"
    if ! "$0" --manifest-path "$tmp/Cargo.toml" >/dev/null; then
        echo "layer-deps self-test: clean fixture failed" >&2
        exit 1
    fi
    # Inject every forbidden edge and check the expected diagnostics.
    printf '%s\n' 't = { path = "../../tests/t" }' >> "$tmp/simulator/s/Cargo.toml"
    printf '%s\n' 'tool = { path = "../../tools/tool" }' >> "$tmp/simulator/s/Cargo.toml"
    printf '%s\n' 'c = { path = "../../components/c" }' >> "$tmp/entry/rhetsim-cli/Cargo.toml"
    printf '%s\n' 't = { path = "../../tests/t" }' >> "$tmp/entry/rhetsim-cli/Cargo.toml"
    printf '%s\n' '[dependencies]' 's = { path = "../../simulator/s" }' 'c = { path = "../../components/c" }' 'tool = { path = "../../tools/tool" }' >> "$tmp/foundation/f/Cargo.toml"
    if "$0" --manifest-path "$tmp/Cargo.toml" >"$tmp/out" 2>"$tmp/err"; then
        echo "layer-deps self-test: forbidden dependencies were accepted" >&2
        exit 1
    fi
    for needle in \
        "simulator crate 's' depends on tests crate 't'" \
        "simulator crate 's' depends on tools crate 'tool'" \
        "CLI must not depend directly on components crate 'c'" \
        "CLI must not depend directly on tests crate 't'" \
        "foundation crate 'f' depends on simulator crate 's'" \
        "foundation crate 'f' depends on components crate 'c'" \
        "foundation crate 'f' depends on tools crate 'tool'"; do
        if ! grep -Fq "$needle" "$tmp/err"; then
            echo "layer-deps self-test: missing diagnostic: $needle" >&2
            cat "$tmp/err" >&2
            exit 1
        fi
    done
    echo "layer-deps self-test: ok"
    exit 0
fi

python3 - "$MANIFEST" <<'PY'
import json
import os
import subprocess
import sys

manifest = sys.argv[1]
manifest_dir = os.path.dirname(os.path.abspath(manifest))
metadata = json.loads(
    subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1",
         "--manifest-path", manifest],
        text=True,
    )
)
packages = {package["name"]: package for package in metadata["packages"]}


def path_layer(path):
    if not path:
        return None
    try:
        rel = os.path.relpath(os.path.abspath(path), manifest_dir)
    except ValueError:
        return None
    if rel.startswith(".."):
        return None
    top = rel.split(os.sep)[0]
    if top in ("foundation", "simulator", "components", "entry", "tests", "tools"):
        return top
    return None


def package_layer(package):
    return path_layer(package["manifest_path"])


def dependency_layer(dependency):
    return path_layer(dependency.get("path"))


def is_normal(dependency):
    return dependency.get("kind") in (None, "normal")


def is_normal_or_build(dependency):
    return dependency.get("kind") in (None, "normal", "build")


errors = []
checked = 0
for name, package in sorted(packages.items()):
    layer = package_layer(package)
    dependencies = package.get("dependencies", [])

    if layer == "foundation":
        checked += 1
        for dependency in dependencies:
            dep_layer = dependency_layer(dependency)
            if dep_layer in ("simulator", "components", "entry", "tests", "tools"):
                errors.append(
                    f"foundation crate '{name}' depends on {dep_layer} crate '{dependency['name']}'"
                )

    if layer == "simulator":
        checked += 1
        for dependency in dependencies:
            if not is_normal_or_build(dependency):
                continue
            dep_layer = dependency_layer(dependency)
            if dep_layer in ("components", "entry", "tests", "tools"):
                errors.append(
                    f"simulator crate '{name}' depends on {dep_layer} crate '{dependency['name']}'"
                )
        if name == "rhetsim-manifest":
            for dependency in dependencies:
                if dependency["name"] == "rhetsim-realizer":
                    errors.append(
                        "simulator crate 'rhetsim-manifest' must not depend on 'rhetsim-realizer'"
                    )

    if name == "rhetsim-cli":
        checked += 1
        for dependency in dependencies:
            dep_layer = dependency_layer(dependency)
            if dep_layer in ("components", "tests"):
                errors.append(
                    f"CLI must not depend directly on {dep_layer} crate '{dependency['name']}'"
                )
                continue
            if is_normal(dependency) and dependency.get("path"):
                allowed = dep_layer in ("foundation", "simulator") or (
                    dep_layer == "entry" and dependency["name"] == "rhetsim-builtin"
                )
                if not allowed:
                    errors.append(
                        f"CLI production dependency '{dependency['name']}' must be foundation, simulator or rhetsim-builtin"
                    )

if errors:
    for error in errors:
        print(f"layer-deps: {error}", file=sys.stderr)
    sys.exit(1)
print(f"layer-deps: {checked} checked package(s), {len(packages)} workspace package(s) ok")
PY
