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
    "rhetsim-cpu-profile",
    "rhetsim-arm-intc-api",
}

RULES = [
    {
        "id": "ARCH-001",
        "roots": ("simulator", "entry/rhetsim-cli", "entry/rhetsim-builtin", "tools"),
        "pattern": re.compile(
            r'"(?:rhetsim-(?:cpu|intc|misc|io|bus|x86|mem|accel|storage|net|char|'
            r'virtio|kpu|npu|dpu|gpgpu|k230)-[a-z0-9-]+)"'
        ),
        # Quick preset templates are declarative data in rhetsim-manifest.
        "exclude": (),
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
            r"\b(?:CpuArch|rhetsim_cpu_profile|rhetsim_arm_intc_api)\b|rhetsim-cpu-profile|rhetsim-arm-intc-api"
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
        "roots": ("simulator", "entry/rhetsim-cli", "entry/rhetsim-builtin"),
        "pattern": re.compile(r"\.downcast::<|\.into_any\(|\.shared_handle\("),
        "message": "type escape/downcast in platform code",
    },
    {
        "id": "ARCH-006",
        "roots": ("simulator", "entry/rhetsim-cli"),
        "pattern": re.compile(
            r"CpuArch::|detect_root_arch|\b(?:RiscvCpuType|ArmCpuType|ArmProfileFamily)\b"
        ),
        "message": "architecture dispatch in platform code",
    },
    {
        "id": "FOUND-001",
        "roots": ("foundation",),
        "pattern": re.compile(r"\b(?:CpuArch|RiscvCpuType|ArmCpuType)\b"),
        "message": "architecture profile table/enum in foundation",
    },
]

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
    for rel in ("foundation/rhetsim-cpu-profile", "foundation/rhetsim-arm-intc-api"):
        if (src / rel).exists():
            failures.append(("FOUND-001", rel, "architecture-specific foundation crate remains"))
    for pattern in ("riscv.rs", "arm.rs", "aarch64.rs"):
        for path in sorted((src / "foundation").rglob(pattern)) if (src / "foundation").is_dir() else []:
            failures.append(("FOUND-001", path.relative_to(src).as_posix(), "architecture-specific foundation file remains"))
    return failures


UNIT_TRAIT_BASELINE = (
    "id",
    "kind",
    "realize",
    "unrealize",
    "reset",
    "quiesce",
    "reset_on_domain_lifecycle",
    "set_power",
    "shutdown",
)


def unit_trait_violations(src: Path):
    """Ratchet: the Unit trait stays identity + lifecycle only."""
    path = src / "foundation/rhetsim-core/src/unit.rs"
    if not path.is_file():
        return []
    rel = path.relative_to(src).as_posix()
    text = strip_comments(path.read_text(encoding="utf-8"))
    match = re.search(r"\bpub\s+trait\s+Unit\b[^{]*\{", text)
    if not match:
        return [("UNIT-001", rel, "core Unit trait declaration not found")]
    depth = 1
    index = match.end()
    while index < len(text) and depth:
        if text[index] == "{":
            depth += 1
        elif text[index] == "}":
            depth -= 1
        index += 1
    if depth:
        return [("UNIT-001", rel, "unterminated Unit trait declaration")]
    body = text[match.end() : index - 1]
    methods = re.findall(
        r"(?m)^\s*fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*(?:<[^>]*>)?\s*\(",
        body,
    )
    violations = []
    if len(methods) > len(UNIT_TRAIT_BASELINE):
        violations.append(
            (
                "UNIT-001",
                rel,
                f"Unit trait method count grew to {len(methods)} "
                f"(baseline {len(UNIT_TRAIT_BASELINE)}): {', '.join(methods)}",
            )
        )
    extras = [name for name in methods if name not in UNIT_TRAIT_BASELINE]
    if extras:
        violations.append(
            (
                "UNIT-001",
                rel,
                "Unit trait method outside lifecycle baseline "
                f"(register a capability instead): {', '.join(extras)}",
            )
        )
    return violations


def unit_impl_violations(src: Path):
    """Ratchet: legacy capability accessors cannot return inside impl Unit."""
    violations = []
    pattern = re.compile(
        r"\bimpl(?:\s*<[^>]*>)?\s+(?:[A-Za-z0-9_]+::)*Unit\s+for\s+[^{]+\{"
    )
    legacy = re.compile(r"\bfn\s+(caps|as_[A-Za-z0-9_]*)\s*\(")
    roots = ("components", "simulator", "entry", "foundation", "tests", "templates")
    for root in roots:
        base = src / root
        if not base.is_dir():
            continue
        for path in sorted(base.rglob("*.rs")):
            rel = path.relative_to(src).as_posix()
            if "/target/" in rel:
                continue
            text = strip_comments(path.read_text(encoding="utf-8"))
            for match in pattern.finditer(text):
                brace = match.end() - 1
                depth = 1
                index = brace + 1
                while index < len(text) and depth:
                    if text[index] == "{":
                        depth += 1
                    elif text[index] == "}":
                        depth -= 1
                    index += 1
                if depth:
                    continue
                body = text[brace + 1 : index - 1]
                for legacy_match in legacy.finditer(body):
                    lineno = text.count("\n", 0, brace + 1 + legacy_match.start()) + 1
                    violations.append(
                        (
                            "UNIT-002",
                            rel,
                            f"legacy capability method `fn {legacy_match.group(1)}` in impl Unit; "
                            "register it with unit_capabilities!",
                        )
                    )
    return violations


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
    for rule_id, rel, message in (
        path_violations(src)
        + unit_trait_violations(src)
        + unit_impl_violations(src)
        + source_budget_violations(src)
    ):
        violations.append(
            {"rule": rule_id, "path": rel, "line": 1, "fragment": message, "message": message}
        )
    return violations


# Current post-extraction production line baselines for the entry composition
# root. These are ratchets: new lifecycle/driver/policy logic belongs in
# control or realizer, not in the CLI.
ENTRY_CLI_SOURCE_LINE_BUDGET = 13126
ENTRY_CLI_BOOT_LINE_BUDGET = 3773
# Ratchets for platform extension seams: machine topology/preset data lives in
# rhetsim-manifest, and profile composition stays thin glue.
CONTROL_PRESETS_LINE_BUDGET = 866
BUILTIN_PROFILE_LINE_BUDGET = 4


def source_budget_violations(src: Path):
    """Ratchet: platform extension seams stay thin (production lines, tests excluded)."""
    total = 0
    boot = 0
    for path, rel in iter_sources(src, "entry/rhetsim-cli/src"):
        count = len(strip_tests(path.read_text(encoding="utf-8")).splitlines())
        total += count
        if rel.startswith("entry/rhetsim-cli/src/boot/"):
            boot += count
    violations = []
    if total > ENTRY_CLI_SOURCE_LINE_BUDGET:
        violations.append(
            (
                "SIZE-001",
                "entry/rhetsim-cli/src",
                f"entry CLI production lines grew to {total} "
                f"(budget {ENTRY_CLI_SOURCE_LINE_BUDGET}); move logic to control/realizer",
            )
        )
    if boot > ENTRY_CLI_BOOT_LINE_BUDGET:
        violations.append(
            (
                "SIZE-001",
                "entry/rhetsim-cli/src/boot",
                f"CLI boot production lines grew to {boot} "
                f"(budget {ENTRY_CLI_BOOT_LINE_BUDGET}); move logic to control/realizer",
            )
        )
    for rel, budget, hint in (
        (
            "simulator/rhetsim-control/src/builtin_presets.rs",
            CONTROL_PRESETS_LINE_BUDGET,
            "move machine topology/option data to rhetsim-manifest or a provider",
        ),
        (
            "entry/rhetsim-builtin/src/profile.rs",
            BUILTIN_PROFILE_LINE_BUDGET,
            "move profile composition/report logic into the owning component",
        ),
    ):
        path = src / rel
        if not path.is_file():
            continue
        text = strip_tests(path.read_text(encoding="utf-8"))
        lines = len(text.splitlines())
        if lines > budget:
            violations.append(
                (
                    "SIZE-002",
                    rel,
                    f"{rel} production lines grew to {lines} (budget {budget}); {hint}",
                )
            )
        if rel.endswith("builtin_presets.rs") and (
            "include_str!" in text or "include_bytes!" in text
        ):
            violations.append(
                (
                    "SIZE-002",
                    rel,
                    "embedded machine layer data belongs in rhetsim-manifest::embedded_platforms, not control code",
                )
            )
        if rel.endswith("entry/rhetsim-builtin/src/profile.rs") and (
            "downcast" in text
            or "rhetsim_kpu_k230_perf" in text
            or "rhetsim_ai2d_k230_perf" in text
        ):
            violations.append(
                (
                    "SIZE-002",
                    rel,
                    "profile composition belongs in the component-side composer crate, not builtin glue",
                )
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


def check_tree(src: Path):
    violations = text_violations(src) + foundation_dependency_violations(src)
    return [
        f"{v['path']}:{v['line']}: {v['rule']}: {v['message']}: {v['fragment']}"
        for v in violations
    ]


def self_test() -> int:
    tmp = Path(tempfile.mkdtemp(prefix="rhetsim-arch-gate-"))
    try:
        dirs = [
            "foundation/rhetsim-kit/src",
            "foundation/rhetsim-riscv-isa/src",
            "simulator/rhetsim-test/src",
            "simulator/rhetsim-control/src",
            "entry/rhetsim-cli/src",
            "entry/rhetsim-builtin/src",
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
        (tmp / "foundation/rhetsim-core/src").mkdir(parents=True, exist_ok=True)
        clean_unit_trait = (
            "pub trait Unit: Send + Sync {\n"
            "    fn id(&self);\n"
            "    fn kind(&self);\n"
            "    fn realize(&mut self) {}\n"
            "    fn unrealize(&mut self) {}\n"
            "    fn reset(&mut self) {}\n"
            "    fn quiesce(&mut self) {}\n"
            "    fn reset_on_domain_lifecycle(&self) -> bool { true }\n"
            "    fn set_power(&mut self) {}\n"
            "    fn shutdown(&mut self) {}\n"
            "}\n"
        )
        (tmp / "foundation/rhetsim-core/src/unit.rs").write_text(
            clean_unit_trait, encoding="utf-8"
        )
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
            'const NEW_KINDS: &[&str] = &[\n'
            '    "rhetsim-virtio-net",\n'
            '    "rhetsim-kpu-k230",\n'
            '    "rhetsim-npu-selfdef",\n'
            '    "rhetsim-dpu-sapphire",\n'
            '    "rhetsim-gpgpu-sagora",\n'
            '    "rhetsim-k230-ai2d",\n'
            "];\n"
            "fn f(u: &dyn Unit) { let _ = u.into_any(); }\n"
            "fn g() { let _ = BootRole::Root; let _ = CpuArch::Riscv; let _ = RiscvCpuType::default(); let _ = ArmCpuType::default(); }\n"
            "impl Unit for BadUnit { fn caps(&self) {} }\n",
            encoding="utf-8",
        )
        (tmp / "entry/rhetsim-cli/src/lib.rs").write_text(
            "fn f(cpu: RiscvCpu) { let _ = cpu.downcast::<Clint>(); }\n",
            encoding="utf-8",
        )
        (tmp / "foundation/rhetsim-kit/src/lib.rs").write_text(
            'pub const LEGACY: &str = "rhetsim-arm-intc-api";\npub enum CpuArch { Riscv }\n',
            encoding="utf-8",
        )
        (tmp / "foundation/rhetsim-core/src/unit.rs").write_text(
            clean_unit_trait.replace(
                "    fn shutdown(&mut self) {}\n",
                "    fn shutdown(&mut self) {}\n    fn timeout_hint(&self) -> Option<u64> { None }\n"
            ),
            encoding="utf-8",
        )
        (tmp / "entry/rhetsim-cli/src/boot").mkdir(parents=True, exist_ok=True)
        (tmp / "entry/rhetsim-cli/src/boot/too_big.rs").write_text(
            "pub fn filler() {}\n" * (ENTRY_CLI_BOOT_LINE_BUDGET + 1),
            encoding="utf-8",
        )
        (tmp / "simulator/rhetsim-control/src/builtin_presets.rs").write_text(
            "pub fn filler() {}\n" * (CONTROL_PRESETS_LINE_BUDGET + 1),
            encoding="utf-8",
        )
        (tmp / "entry/rhetsim-builtin/src/profile.rs").write_text(
            "pub fn filler() {}\n" * (BUILTIN_PROFILE_LINE_BUDGET + 1),
            encoding="utf-8",
        )
        (tmp / "foundation/rhetsim-arm-intc-api").mkdir(parents=True, exist_ok=True)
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
            "UNIT-001",
            "UNIT-002",
            "SIZE-001",
            "SIZE-002",
        ]
        missing = [rule for rule in expected if rule not in joined]
        if missing:
            print(
                f"arch-contracts self-test: missing diagnostics {missing}",
                file=sys.stderr,
            )
            print(joined, file=sys.stderr)
            return 1

        for needle in (
            "rhetsim-arm-intc-api",
            "ArmCpuType",
            "foundation/rhetsim-arm-intc-api",
            "timeout_hint",
            "fn caps",
            "rhetsim-virtio-net",
            "rhetsim-kpu-k230",
            "rhetsim-npu-selfdef",
            "rhetsim-dpu-sapphire",
            "rhetsim-gpgpu-sagora",
            "rhetsim-k230-ai2d",
            "budget",
        ):
            if needle not in joined:
                print(
                    f"arch-contracts self-test: missing specific diagnostic for {needle}",
                    file=sys.stderr,
                )
                print(joined, file=sys.stderr)
                return 1
        print("arch-contracts self-test: ok")
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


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
    print("architecture contracts OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
