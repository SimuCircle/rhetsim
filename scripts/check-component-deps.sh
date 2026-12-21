#!/usr/bin/env bash
# Enforce the Component Kit dependency rules for every component class/model
# crate in the workspace.
#
# Rules:
# - IP class crates depend only on the `rhetsim-kit` façade, allowlisted
#   foundation crates (architecture foundations and contract crates), model
#   API crates and the shared `rhetsim-disk-image` support library. They must
#   not depend on `rhetsim-core`, `linkme` or sibling component crates.
# - Model API crates depend only on the façade and foundation crates.
# - Model crates (`*-perf`, performance/independent model implementations)
#   depend only on the façade, foundation crates, model API crates and their
#   own stack.
# - `rhetsim-disk-image` is a shared support library: no sibling component
#   dependencies.
# - Dev dependencies are ignored (test fixtures may use sibling crates);
#   build dependencies are checked like normal dependencies.
#
# The default check covers every package under `components/`; pass --all to
# check every package in a (nested) workspace, which is what the
# external-author template does.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MANIFEST="$ROOT/Cargo.toml"
ALL=0
SELF_TEST=0
while [ $# -gt 0 ]; do
    case "$1" in
        --manifest-path) MANIFEST="$2"; shift 2 ;;
        --manifest-path=*) MANIFEST="${1#*=}"; shift ;;
        --self-test) SELF_TEST=1; shift ;;
        --migrated-file|--migrated-file=*)
            # Accepted for backwards compatibility; the gate now discovers
            # every class/model crate automatically.
            if [ "$1" = "--migrated-file" ]; then shift 2; else shift; fi
            ;;
        --all) ALL=1; shift ;;
        --help|-h)
            echo "usage: $0 [--manifest-path PATH] [--all] [--self-test]"
            exit 0
            ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

if [ "$SELF_TEST" -eq 1 ]; then
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    mkdir -p "$tmp/foundation/rhetsim-kit/src" \
        "$tmp/foundation/rhetsim-riscv-isa/src" \
        "$tmp/components/rhetsim-cpu-riscv/src" \
        "$tmp/components/rhetsim-generic/src" \
        "$tmp/components/rhetsim-demo-model-api/src" \
        "$tmp/components/rhetsim-demo-perf/src"
    cat > "$tmp/Cargo.toml" <<'TOML'
[workspace]
resolver = "2"
members = [
    "foundation/rhetsim-kit",
    "foundation/rhetsim-riscv-isa",
    "components/rhetsim-cpu-riscv",
    "components/rhetsim-generic",
    "components/rhetsim-demo-model-api",
    "components/rhetsim-demo-perf",
]
TOML
    for pkg in "foundation/rhetsim-kit:rhetsim-kit" "foundation/rhetsim-riscv-isa:rhetsim-riscv-isa"; do
        dir="${pkg%%:*}"; name="${pkg##*:}"
        cat > "$tmp/$dir/Cargo.toml" <<TOML
[package]
name = "$name"
version = "0.1.0"
edition = "2021"
TOML
        : > "$tmp/$dir/src/lib.rs"
    done
    cat > "$tmp/components/rhetsim-cpu-riscv/Cargo.toml" <<'TOML'
[package]
name = "rhetsim-cpu-riscv"
version = "0.1.0"
edition = "2021"
[dependencies]
rhetsim-kit = { path = "../../foundation/rhetsim-kit" }
rhetsim-riscv-isa = { path = "../../foundation/rhetsim-riscv-isa" }
TOML
    : > "$tmp/components/rhetsim-cpu-riscv/src/lib.rs"
    cat > "$tmp/components/rhetsim-generic/Cargo.toml" <<'TOML'
[package]
name = "rhetsim-generic"
version = "0.1.0"
edition = "2021"
[dependencies]
rhetsim-kit = { path = "../../foundation/rhetsim-kit" }
TOML
    : > "$tmp/components/rhetsim-generic/src/lib.rs"
    cat > "$tmp/components/rhetsim-demo-model-api/Cargo.toml" <<'TOML'
[package]
name = "rhetsim-demo-model-api"
version = "0.1.0"
edition = "2021"
[dependencies]
rhetsim-kit = { path = "../../foundation/rhetsim-kit" }
TOML
    : > "$tmp/components/rhetsim-demo-model-api/src/lib.rs"
    cat > "$tmp/components/rhetsim-demo-perf/Cargo.toml" <<'TOML'
[package]
name = "rhetsim-demo-perf"
version = "0.1.0"
edition = "2021"
[dependencies]
rhetsim-kit = { path = "../../foundation/rhetsim-kit" }
rhetsim-demo-model-api = { path = "../rhetsim-demo-model-api" }
TOML
    : > "$tmp/components/rhetsim-demo-perf/src/lib.rs"
    "$0" --manifest-path "$tmp/Cargo.toml" >/dev/null
    printf '%s\n' 'rhetsim-riscv-isa = { path = "../../foundation/rhetsim-riscv-isa" }'         >> "$tmp/components/rhetsim-generic/Cargo.toml"
    if "$0" --manifest-path "$tmp/Cargo.toml" >"$tmp/out" 2>"$tmp/err"; then
        echo "component-deps self-test: architecture-exclusive dependency was accepted" >&2
        exit 1
    fi
    if ! grep -Fq "architecture-exclusive" "$tmp/err"; then
        echo "component-deps self-test: missing diagnostic" >&2
        cat "$tmp/err" >&2
        exit 1
    fi
    cat > "$tmp/components/rhetsim-generic/Cargo.toml" <<'TOML'
[package]
name = "rhetsim-generic"
version = "0.1.0"
edition = "2021"
[dependencies]
rhetsim-kit = { path = "../../foundation/rhetsim-kit" }
[build-dependencies]
rhetsim-cpu-riscv = { path = "../rhetsim-cpu-riscv" }
TOML
    if "$0" --manifest-path "$tmp/Cargo.toml" >"$tmp/out" 2>"$tmp/err"; then
        echo "component-deps self-test: build dependency was accepted" >&2
        exit 1
    fi
    if ! grep -Fq "component 'rhetsim-generic' (class) depends on 'rhetsim-cpu-riscv'" "$tmp/err"; then
        echo "component-deps self-test: missing build-dependency diagnostic" >&2
        cat "$tmp/err" >&2
        exit 1
    fi
    # A `*-perf` model crate must be classified as model and cannot depend on
    # sibling component class crates.
    cat > "$tmp/components/rhetsim-generic/Cargo.toml" <<'TOML'
[package]
name = "rhetsim-generic"
version = "0.1.0"
edition = "2021"
[dependencies]
rhetsim-kit = { path = "../../foundation/rhetsim-kit" }
TOML
    printf '%s\n' 'rhetsim-cpu-riscv = { path = "../rhetsim-cpu-riscv" }' \
        >> "$tmp/components/rhetsim-demo-perf/Cargo.toml"
    if "$0" --manifest-path "$tmp/Cargo.toml" >"$tmp/out" 2>"$tmp/err"; then
        echo "component-deps self-test: model crate sibling dependency was accepted" >&2
        exit 1
    fi
    if ! grep -Fq "component 'rhetsim-demo-perf' (model) depends on 'rhetsim-cpu-riscv'" "$tmp/err"; then
        echo "component-deps self-test: missing model-role diagnostic" >&2
        cat "$tmp/err" >&2
        exit 1
    fi
    echo "component-deps self-test: ok"
    exit 0
fi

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
    "rhetsim-fdt",
    "rhetsim-acpi",
    "rhetsim-pci",
    "rhetsim-virtio-api",
}
# Architecture-specific foundation crates allowed only for the component
# whitelist below.
ARCH_FOUNDATION_CRATES = {
    "rhetsim-riscv-isa",
}
# CPU components plus explicitly approved architecture-coupled accelerators.
# The GPGPU SIMT engine executes an RV64I subset and shares the foundation
# decoder; it must not depend on the sibling CPU component.
ARCH_DEP_ALLOWLIST = {
    "rhetsim-cpu-riscv": {"rhetsim-riscv-isa"},
    "rhetsim-gpgpu-hetero": {"rhetsim-riscv-isa"},
}
# Shared support libraries allowed for class crates.
SUPPORT_LIBRARIES = {"rhetsim-disk-image"}

def is_model_api(name):
    return name.endswith("-model-api")


def is_model(name):
    return name.startswith("rhetsim-perf-") or name.endswith("-perf")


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
    allowed = {"rhetsim-kit"} | FOUNDATION_ALLOWLIST
    arch_allowed = ARCH_DEP_ALLOWLIST.get(name, set())
    if role in ("class", "model"):
        allowed |= {dep for dep in packages if is_model_api(dep)}
        # Model API crates may live outside the workspace metadata (external
        # template); also accept the naming convention.
        allowed |= {dep["name"] for dep in package.get("dependencies", [])
                    if dep["name"].endswith("-model-api")}
    if role == "class":
        allowed |= SUPPORT_LIBRARIES
    if role == "support":
        allowed = {"rhetsim-kit", "rhetsim-core"}

    for dependency in package.get("dependencies", []):
        if dependency.get("kind") not in (None, "normal", "build"):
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
                f"component '{name}' depends on 'linkme'; use register_component! from rhetsim-kit"
            )
        elif dep in ARCH_FOUNDATION_CRATES and dep not in arch_allowed:
            errors.append(
                f"component '{name}' ({role}) depends on architecture-exclusive crate '{dep}'; "
                f"only whitelisted components may depend on it"
            )
        elif dep.startswith("rhetsim-") and dep not in allowed and dep not in arch_allowed:
            errors.append(
                f"component '{name}' ({role}) depends on '{dep}'; allowed: rhetsim-kit + foundation allowlist"
                + (" + model API" if role in ("class", "model") else "")
                + (" + shared support" if role == "class" else "")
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
