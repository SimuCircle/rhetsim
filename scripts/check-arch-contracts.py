#!/usr/bin/env python3
"""Static architecture-contract gate for the CPU-as-unit P0 contracts.

Enforces that platform layers contain no concrete component kind literals,
concrete CPU/interrupt/console types, removed legacy symbols, type escapes or
architecture dispatch, and that foundation stays free of architecture profile
tables or architecture-exclusive dependencies.
"""

import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ARCH_EXCLUSIVE = {
    "rhetsim-riscv-isa",
    "rhetsim-arm-intc-api",
    "rhetsim-cpu-profile",
}

RULES = [
    {
        "id": "ARCH-001",
        "roots": ("simulator", "entry/rhetsim-cli"),
        "pattern": re.compile(
            r'"(?:rhetsim-(?:cpu|intc|misc|io|bus|x86|mem|accel|storage|net|char)-[a-z0-9-]+)"'
        ),
        "exclude": ("simulator/rhetsim-control/src/providers.rs",),
        "message": "concrete component kind literal in platform code",
    },
    {
        "id": "ARCH-002",
        "roots": ("simulator", "entry/rhetsim-cli"),
        "pattern": re.compile(
            r"\b(?:RiscvCpu|ArmCpu|X86Cpu|Clint|Plic|SiFiveTest|Gicv3|Uart|RiscvMttcgHart|ArmGic)\b"
        ),
        "message": "concrete CPU/interrupt/console type in platform code",
    },
    {
        "id": "ARCH-003",
        "roots": ("simulator", "entry/rhetsim-cli", "foundation"),
        "pattern": re.compile(
            r"\b(?:CpuArch|rhetsim_cpu_profile|rhetsim_arm_intc_api)\b|rhetsim-cpu-profile"
        ),
        "message": "architecture enum/contract crate reference",
    },
    {
        "id": "ARCH-004",
        "roots": ("simulator", "entry/rhetsim-cli", "foundation"),
        "pattern": re.compile(
            r"\b(?:BootRole|HartIrqLine|HartIrqProvider|default_behavior|boot_role_of|validate_riscv_root)\b"
        ),
        "message": "removed legacy contract symbol",
    },
    {
        "id": "ARCH-005",
        "roots": ("simulator", "entry/rhetsim-cli"),
        "pattern": re.compile(r"\.downcast::<|\.into_any\(|\.shared_handle\("),
        "message": "type escape/downcast in platform code",
    },
    {
        "id": "ARCH-006",
        "roots": ("simulator", "entry/rhetsim-cli"),
        "pattern": re.compile(r"CpuArch::|detect_root_arch|\bRiscvCpuType\b"),
        "message": "architecture dispatch in platform code",
    },
    {
        "id": "FOUND-001",
        "roots": ("foundation",),
        "pattern": re.compile(r"\b(?:CpuArch|RiscvCpuType|ArmCpuType)\b"),
        "message": "architecture profile table/enum in foundation",
    },
]

BASELINE_NAME = "arch-contracts-baseline.txt"


def strip_comments(text: str) -> str:
    """Remove Rust comments while keeping string literals intact."""
    out = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if ch == "/" and nxt == "/":
            while i < n and text[i] != "\n":
                i += 1
            continue
        if ch == "/" and nxt == "*":
            i += 2
            depth = 1
            while i < n and depth:
                if text[i] == "/" and i + 1 < n and text[i + 1] == "*":
                    depth += 1
                    i += 2
                elif text[i] == "*" and i + 1 < n and text[i + 1] == "/":
                    depth -= 1
                    i += 2
                else:
                    if text[i] == "\n":
                        out.append("\n")
                    i += 1
            continue
        if ch == "r" and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            j = i + 1
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                end = '"' + "#" * hashes
                k = text.find(end, j + 1)
                if k < 0:
                    out.append(text[i:])
                    break
                out.append(text[i : k + len(end)])
                i = k + len(end)
                continue
        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\":
                    j += 2
                    continue
                if text[j] == '"':
                    j += 1
                    break
                j += 1
            out.append(text[i:j])
            i = j
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def strip_tests(text: str) -> str:
    text = strip_comments(text)
    marker = "#[cfg(test)]"
    if marker in text:
        idx = text.find(marker)
        text = text[:idx]
    return text


def iter_sources(src: Path, root: str):
    base = src / root
    if not base.is_dir():
        return
    for path in sorted(base.rglob("*.rs")):
        rel = path.relative_to(src).as_posix()
        if "/tests/" in rel or rel.endswith("tests.rs"):
            continue
        yield path, rel


def path_violations(src: Path):
    failures = []
    if (src / "foundation" / "rhetsim-cpu-profile").exists():
        failures.append(("FOUND-001", "foundation/rhetsim-cpu-profile", "architecture profile crate remains"))
    for pattern in ("riscv.rs", "arm.rs", "aarch64.rs"):
        for path in sorted((src / "foundation").rglob(pattern)) if (src / "foundation").is_dir() else []:
            failures.append(("FOUND-001", path.relative_to(src).as_posix(), "architecture-specific foundation file remains"))
    return failures


def text_violations(src: Path):
    violations = []
    for rule in RULES:
        for root in rule["roots"]:
            for path, rel in iter_sources(src, root):
                if rel in rule.get("exclude", ()):
                    continue
                flow = strip_tests(path.read_text(encoding="utf-8"))
                for lineno, line in enumerate(flow.splitlines(), 1):
                    if rule["pattern"].search(line):
                        violations.append(
                            {
                                "rule": rule["id"],
                                "path": rel,
                                "line": lineno,
                                "fragment": line.strip(),
                                "message": rule["message"],
                            }
                        )
    for rule_id, rel, message in path_violations(src):
        violations.append(
            {"rule": rule_id, "path": rel, "line": 1, "fragment": message, "message": message}
        )
    return violations


def foundation_dependency_violations(src: Path):
    manifest = src / "Cargo.toml"
    if not manifest.is_file():
        return []
    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--no-deps",
                "--format-version",
                "1",
                "--manifest-path",
                str(manifest),
            ],
            text=True,
        )
    )
    packages = metadata.get("packages", [])
    failures = []
    for package in packages:
        manifest_path = package.get("manifest_path", "")
        if not manifest_path:
            continue
        try:
            rel = Path(manifest_path).resolve().relative_to(src.resolve()).as_posix()
        except ValueError:
            continue
        layer = rel.split("/", 1)[0]
        if layer not in ("foundation", "simulator", "entry"):
            continue
        name = package.get("name", "")
        deps = [
            dep
            for dep in package.get("dependencies", [])
            if dep.get("kind") in (None, "normal")
        ]
        for dep in deps:
            dep_name = dep.get("name", "")
            if dep_name not in ARCH_EXCLUSIVE:
                continue
            if layer == "foundation" and name in ARCH_EXCLUSIVE:
                continue
            if layer == "entry" and rel.startswith("entry/rhetsim-builtin/"):
                continue
            failures.append(
                {
                    "rule": "FOUND-002",
                    "path": rel,
                    "line": 1,
                    "fragment": dep_name,
                    "message": f"platform/foundation crate depends on architecture-exclusive crate '{dep_name}'",
                }
            )
    return failures


def load_baseline(path: Path):
    entries = {}
    if not path.is_file():
        return entries
    for lineno, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = [part.strip() for part in raw.split("|", 2)]
        if len(parts) != 3:
            raise ValueError(f"{path}:{lineno}: invalid baseline entry")
        entries[f"{parts[0]} | {parts[1]} | {parts[2]}"] = lineno
    return entries


def violation_key(v):
    return f"{v['rule']} | {v['path']} | {' '.join(v['fragment'].split())}"


def baseline_key_from_line(v):
    return violation_key(v)


def check_tree(src: Path, baseline_path: Path | None = None):
    violations = text_violations(src) + foundation_dependency_violations(src)
    baseline = load_baseline(baseline_path) if baseline_path else {}
    failures = []
    matched_baseline = set()
    for v in violations:
        key = violation_key(v)
        if key in baseline:
            matched_baseline.add(key)
            continue
        failures.append(
            f"{v['path']}:{v['line']}: {v['rule']}: {v['message']}: {v['fragment']}"
        )
    for key, lineno in baseline.items():
        if key not in matched_baseline:
            failures.append(
                f"{BASELINE_NAME}:{lineno}: BASELINE-STALE: {key}"
            )
    return failures


def self_test() -> int:
    tmp = Path(tempfile.mkdtemp(prefix="rhetsim-arch-gate-"))
    try:
        dirs = [
            "foundation/rhetsim-kit/src",
            "foundation/rhetsim-riscv-isa/src",
            "simulator/rhetsim-test/src",
            "entry/rhetsim-cli/src",
        ]
        for rel in dirs:
            (tmp / rel).mkdir(parents=True, exist_ok=True)
        (tmp / "Cargo.toml").write_text(
            '[workspace]\nresolver = "2"\nmembers = [\n'
            '  "foundation/rhetsim-kit",\n'
            '  "foundation/rhetsim-riscv-isa",\n'
            '  "simulator/rhetsim-test",\n'
            '  "entry/rhetsim-cli",\n'
            "]\n",
            encoding="utf-8",
        )
        (tmp / "foundation/rhetsim-kit/Cargo.toml").write_text(
            '[package]\nname = "rhetsim-kit"\nversion = "0.1.0"\nedition = "2021"\n',
            encoding="utf-8",
        )
        (tmp / "foundation/rhetsim-kit/src/lib.rs").write_text("pub fn ok() {}\n", encoding="utf-8")
        (tmp / "foundation/rhetsim-riscv-isa/Cargo.toml").write_text(
            '[package]\nname = "rhetsim-riscv-isa"\nversion = "0.1.0"\nedition = "2021"\n',
            encoding="utf-8",
        )
        (tmp / "foundation/rhetsim-riscv-isa/src/lib.rs").write_text("pub fn isa() {}\n", encoding="utf-8")
        (tmp / "simulator/rhetsim-test/Cargo.toml").write_text(
            '[package]\nname = "rhetsim-test"\nversion = "0.1.0"\nedition = "2021"\n'
            "[dependencies]\nrhetsim-kit = { path = \"../../foundation/rhetsim-kit\" }\n",
            encoding="utf-8",
        )
        (tmp / "simulator/rhetsim-test/src/lib.rs").write_text("pub fn clean() {}\n", encoding="utf-8")
        (tmp / "entry/rhetsim-cli/Cargo.toml").write_text(
            '[package]\nname = "rhetsim-cli"\nversion = "0.1.0"\nedition = "2021"\n'
            "[dependencies]\nrhetsim-kit = { path = \"../../foundation/rhetsim-kit\" }\n",
            encoding="utf-8",
        )
        (tmp / "entry/rhetsim-cli/src/lib.rs").write_text("pub fn clean() {}\n", encoding="utf-8")

        clean = check_tree(tmp)
        if clean:
            print("arch-contracts self-test: clean fixture failed:", file=sys.stderr)
            for line in clean:
                print(f"  {line}", file=sys.stderr)
            return 1

        (tmp / "simulator/rhetsim-test/src/lib.rs").write_text(
            'const K: &str = "rhetsim-cpu-riscv";\n'
            "fn f(u: &dyn Unit) { let _ = u.into_any(); }\n"
            "fn g() { let _ = BootRole::Root; let _ = CpuArch::Riscv; }\n",
            encoding="utf-8",
        )
        (tmp / "entry/rhetsim-cli/src/lib.rs").write_text(
            "fn f(cpu: RiscvCpu) { let _ = cpu.downcast::<Clint>(); }\n",
            encoding="utf-8",
        )
        (tmp / "foundation/rhetsim-kit/src/lib.rs").write_text(
            "pub enum CpuArch { Riscv }\n", encoding="utf-8"
        )
        (tmp / "foundation/rhetsim-kit/Cargo.toml").write_text(
            '[package]\nname = "rhetsim-kit"\nversion = "0.1.0"\nedition = "2021"\n'
            "[dependencies]\nrhetsim-riscv-isa = { path = \"../rhetsim-riscv-isa\" }\n",
            encoding="utf-8",
        )
        found = check_tree(tmp)
        joined = "\n".join(found)
        expected = [
            "ARCH-001",
            "ARCH-002",
            "ARCH-003",
            "ARCH-004",
            "ARCH-005",
            "ARCH-006",
            "FOUND-001",
            "FOUND-002",
        ]
        missing = [rule for rule in expected if rule not in joined]
        if missing:
            print(
                f"arch-contracts self-test: missing diagnostics {missing}",
                file=sys.stderr,
            )
            print(joined, file=sys.stderr)
            return 1

        baseline = tmp / "baseline.txt"
        baseline.write_text(
            "\n".join(key_for(v) for v in text_violations(tmp) + foundation_dependency_violations(tmp))
            + "\n",
            encoding="utf-8",
        )
        ratcheted = check_tree(tmp, baseline)
        if ratcheted:
            print("arch-contracts self-test: baseline failed to allow violations", file=sys.stderr)
            for line in ratcheted:
                print(f"  {line}", file=sys.stderr)
            return 1
        baseline.write_text("ARCH-001 | missing.rs | stale\n", encoding="utf-8")
        stale = check_tree(tmp, baseline)
        if not any("BASELINE-STALE" in line for line in stale):
            print("arch-contracts self-test: stale baseline was not rejected", file=sys.stderr)
            return 1
        print("arch-contracts self-test: ok")
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def key_for(v):
    return f"{v['rule']} | {v['path']} | {' '.join(v['fragment'].split())}"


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
    baseline_path = Path(__file__).resolve().parent / BASELINE_NAME
    failures = check_tree(src, baseline_path if baseline_path.is_file() else None)
    if failures:
        for line in failures:
            print(line)
        return 1
    print("architecture contracts OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
