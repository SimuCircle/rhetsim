#!/usr/bin/env bash
# Enforce the repository layer dependency direction.
#
# Rules:
# - foundation/ crates may depend only on foundation crates (and externals);
#   no dependency kind may point at simulator/, components/, entry/ or tests/.
# - simulator/ crates' normal/build dependencies may not point at concrete
#   components/ or entry/; they may depend on foundation/, simulator/,
#   test support and externals. Simulator dev-dependencies may use concrete
#   components as test fixtures.
# - entry/rhetsim-cli dependencies may point at foundation, simulator,
#   externals, or the entry rhetsim-builtin (and tools only as dev-deps);
#   no dependency kind may point at components/ or tests/ fixtures.
# - rhetsim-manifest must not depend on rhetsim-realizer (any kind).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MANIFEST="$ROOT/Cargo.toml"
while [ $# -gt 0 ]; do
    case "$1" in
        --manifest-path) MANIFEST="$2"; shift 2 ;;
        --manifest-path=*) MANIFEST="${1#*=}"; shift ;;
        --help|-h)
            echo "usage: $0 [--manifest-path PATH]"
            exit 0
            ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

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
            if dep_layer in ("simulator", "components", "entry", "tests"):
                errors.append(
                    f"foundation crate '{name}' depends on {dep_layer} crate '{dependency['name']}'"
                )

    if layer == "simulator":
        checked += 1
        for dependency in dependencies:
            if not is_normal_or_build(dependency):
                continue
            dep_layer = dependency_layer(dependency)
            if dep_layer in ("components", "entry"):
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
