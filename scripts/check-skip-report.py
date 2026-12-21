#!/usr/bin/env python3
"""Validate the unified test skip report against an explicit allowlist.

`tests/support/mod.rs` appends `<label>\\t<reason>` records when
`RHETSIM_SKIP_REPORT` is set. CI jobs pass that file here with an explicit
`--allow` list (possibly empty) so a new or unexpected skip fails the job
instead of turning a missing asset or runner capability into a silent pass.
A missing report file means no test skipped and is accepted.
"""

import argparse
import os
import sys
import tempfile
from collections import Counter
from pathlib import Path


def parse_report(path: Path) -> list[tuple[str, str]]:
    records = []
    for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line:
            continue
        label, sep, reason = line.partition("\t")
        if not sep or not label.strip() or not reason.strip():
            raise ValueError(f"{path}:{lineno}: malformed skip record {line!r}")
        records.append((label, reason))
    return records


def check_report(path: Path, allow: list[str]) -> list[str]:
    if not path.exists():
        return []
    errors = []
    try:
        records = parse_report(path)
    except (OSError, ValueError) as error:
        return [str(error)]
    allowed = set(allow)
    for label, reason in records:
        if label not in allowed:
            errors.append(
                f"unexpected skip label '{label}' (reason: {reason}); "
                f"allowed: {', '.join(sorted(allowed)) or '<none>'}"
            )
    return errors


def summarize(path: Path) -> str:
    if not path.exists():
        return "skip-report: 0 skips"
    counts = Counter(label for label, _ in parse_report(path))
    details = ", ".join(f"{label} x{count}" for label, count in sorted(counts.items()))
    return f"skip-report: {sum(counts.values())} skip(s): {details}"


def self_test() -> int:
    with tempfile.TemporaryDirectory(prefix="rhetsim-skip-report-") as tmp_name:
        tmp = Path(tmp_name)
        report = tmp / "skip.tsv"
        # Missing or empty report is zero skips, even with an empty allowlist.
        if check_report(report, []):
            print("skip-report self-test: missing report rejected", file=sys.stderr)
            return 1
        report.write_text("", encoding="utf-8")
        if check_report(report, []):
            print("skip-report self-test: empty report rejected", file=sys.stderr)
            return 1

        report.write_text(
            "kvm test\t/dev/kvm is unavailable\n"
            "external asset\tasset directory is missing\n",
            encoding="utf-8",
        )
        errors = check_report(report, ["kvm test"])
        if any("'kvm test'" in error for error in errors):
            print("skip-report self-test: allowed label rejected", file=sys.stderr)
            return 1
        if not any("external asset" in error for error in errors):
            print("skip-report self-test: unexpected label accepted", file=sys.stderr)
            return 1
        if not check_report(report, []):
            print("skip-report self-test: empty allowlist accepted a skip", file=sys.stderr)
            return 1

        report.write_text("malformed-without-tab\n", encoding="utf-8")
        if not check_report(report, ["anything"]):
            print("skip-report self-test: malformed line accepted", file=sys.stderr)
            return 1
        print("skip-report self-test: ok")
        return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", nargs="?", help="path to the skip report TSV")
    parser.add_argument(
        "--allow",
        default=os.environ.get("RHETSIM_SKIP_ALLOW"),
        help="comma-separated allowed skip labels (default: RHETSIM_SKIP_ALLOW)",
    )
    parser.add_argument(
        "--nothing-allowed",
        action="store_true",
        help="reject every skip record (overrides --allow)",
    )
    parser.add_argument("--self-test", action="store_true")
    args = parser.parse_args()

    if args.self_test:
        return self_test()
    if not args.report:
        parser.error("REPORT is required unless --self-test is used")
    allow = [] if args.nothing_allowed or args.allow is None else [
        label.strip() for label in args.allow.split(",") if label.strip()
    ]
    report = Path(args.report)
    try:
        summary = summarize(report)
    except (OSError, ValueError) as error:
        print(f"skip-report: {error}", file=sys.stderr)
        return 1
    errors = check_report(report, allow)
    if errors:
        for error in errors:
            print(f"skip-report: {error}", file=sys.stderr)
        return 1
    print(summary)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
