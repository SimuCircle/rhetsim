#!/usr/bin/env bash
# Enforce the Component Kit dependency rules for every component class/model
# crate in the workspace.
#
# Rules:
# - IP class crates depend only on the `rhetsim-component` façade, allowlisted
#   foundation crates (architecture foundations and contract crates), model
#   API crates and the shared `rhetsim-disk-image` support library. They must
#   not depend on `rhetsim-core`, `linkme` or sibling component crates.
# - Model API crates depend only on the façade and foundation crates.
# - Model crates (performance/independent model implementations) depend only
#   on the façade, foundation crates, model API crates and their own stack.
# - `rhetsim-disk-image` is a shared support library: no sibling component
#   dependencies.
# - Dev/build dependencies are ignored (test fixtures may use sibling crates).
#
# The default check covers every package under `components/`; pass --all to
# check every package in a (nested) workspace, which is what the
# external-author template does.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MANIFEST="$ROOT/Cargo.toml"
ALL=0
while [ $# -gt 0 ]; do
    case "$1" in
        --manifest-path) MANIFEST="$2"; shift 2 ;;
        --manifest-path=*) MANIFEST="${1#*=}"; shift ;;
        --migrated-file|--migrated-file=*)
            # Accepted for backwards compatibility; the gate now discovers
            # every class/model crate automatically.
            if [ "$1" = "--migrated-file" ]; then shift 2; else shift; fi
            ;;
        --all) ALL=1; shift ;;
        --help|-h)
            echo "usage: $0 [--manifest-path PATH] [--all]"
            exit 0
            ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

python3 - "$MANIFEST" "$ALL" <<'PY'
import json
import os
import subprocess
import sys

manifest, all_mode = sys.argv[1], sys.argv[2] == "1"
metadata = json.loads(
    subprocess.check_output(
        ["cargo", "metadata", "--no-deps", "--format-version", "1",
         "--manifest-path", manifest],
        text=True,
    )
)
manifest_dir = os.path.dirname(os.path.abspath(manifest))
components_dir = os.path.join(manifest_dir, "components")
packages = {package["name"]: package for package in metadata["packages"]}

# Foundation crates that IP class and model crates may depend on.
FOUNDATION_ALLOWLIST = {
    "rhetsim-tcg",
    "rhetsim-cpu-profile",
    "rhetsim-fdt",
    "rhetsim-pci",
    "rhetsim-virtio-api",
    "rhetsim-riscv-isa",
    "rhetsim-arm-intc-api",
}
# Shared support libraries allowed for class crates.
SUPPORT_LIBRARIES = {"rhetsim-disk-image"}

# Composite classes that still instantiate an embedded inner SoC directly keep
# an explicit, frozen sibling allowlist until step 6 replaces them with real
# child-domain units. Any addition/removal must update this table.
COMPOSITE_INNER_SOC_DEPS = {
    "rhetsim-accel-dpu": {
        "rhetsim-cpu-riscv",
        "rhetsim-intc-clint",
        "rhetsim-intc-plic",
        "rhetsim-io-uart",
        "rhetsim-mem-dram",
        "rhetsim-virtio",
        "rhetsim-virtio-net",
        "rhetsim-virtio-blk",
    },
}


def is_model_api(name):
    return name.endswith("-model-api")


def is_model(name):
    return name.startswith("rhetsim-perf-")


def classify(name, package):
    if name in SUPPORT_LIBRARIES:
        return "support"
    if is_model_api(name):
        return "model-api"
    if is_model(name):
        return "model"
    return "class"


def in_components(package):
    path = os.path.abspath(package["manifest_path"])
    try:
        return os.path.commonpath([components_dir, path]) == components_dir
    except ValueError:
        return False


if all_mode:
    targets = sorted(packages)
else:
    targets = sorted(
        name for name, package in packages.items() if in_components(package)
    )

errors = []
warnings = []
for name in targets:
    package = packages.get(name)
    if package is None:
        errors.append(f"component '{name}' is not in the workspace")
        continue
    role = classify(name, package)
    allowed = {"rhetsim-component"} | FOUNDATION_ALLOWLIST
    if role in ("class", "model"):
        allowed |= {dep for dep in packages if is_model_api(dep)}
        # Model API crates may live outside the workspace metadata (external
        # template); also accept the naming convention.
        allowed |= {dep["name"] for dep in package.get("dependencies", [])
                    if dep["name"].endswith("-model-api")}
    if role == "class":
        allowed |= SUPPORT_LIBRARIES
        allowed |= COMPOSITE_INNER_SOC_DEPS.get(name, set())
    if role == "support":
        allowed = {"rhetsim-component", "rhetsim-core"}

    used_composite = set()
    for dependency in package.get("dependencies", []):
        if dependency.get("kind") not in (None, "normal"):
            continue
        dep = dependency["name"]
        if role == "support":
            if dep.startswith("rhetsim-") and dep not in allowed:
                errors.append(
                    f"support library '{name}' depends on '{dep}'; support libraries must not depend on sibling components"
                )
            continue
        if dep == "linkme":
            errors.append(
                f"component '{name}' depends on 'linkme'; use register_component! from rhetsim-component"
            )
        elif dep.startswith("rhetsim-") and dep not in allowed:
            errors.append(
                f"component '{name}' ({role}) depends on '{dep}'; allowed: rhetsim-component + foundation allowlist"
                + (" + model API" if role in ("class", "model") else "")
                + (" + shared support" if role == "class" else "")
            )
        elif dep in COMPOSITE_INNER_SOC_DEPS.get(name, set()):
            used_composite.add(dep)
    if name in COMPOSITE_INNER_SOC_DEPS:
        stale = COMPOSITE_INNER_SOC_DEPS[name] - used_composite
        if stale:
            warnings.append(
                f"component '{name}' no longer uses frozen inner-SoC deps: {', '.join(sorted(stale))}"
            )
        if used_composite:
            warnings.append(
                f"component '{name}' still carries transitional inner-SoC deps (step 6): {', '.join(sorted(used_composite))}"
            )
    print(f"component-deps: {name} ({role}) ok")

for warning in warnings:
    print(f"component-deps: note: {warning}")
if errors:
    for error in errors:
        print(f"component-deps: {error}", file=sys.stderr)
    sys.exit(1)
print(f"component-deps: {len(targets)} crate(s) ok")
PY
