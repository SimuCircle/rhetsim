# Tests

All workspace test bodies live under this package (`rhetsim-tests`) and
reference the source crates through their public API. Seam-contract tests for
`rhetsim-tcg`, `rhetsim-cpu-riscv` and `rhetsim-cpu-arm` also live here.
Workspace crates do not keep crate-local `tests/` directories or inline
`#[cfg(test)]` test modules; production builds must not enable test modules or
expose test hooks. Standalone author templates under `templates/` keep their
own self-tests.

```text
tests/
├── Cargo.toml          # rhetsim-tests；autotests = false，显式 [[test]]
├── unit/               # unit/seam-contract tests moved out of crates (<package>/<module>/<tests>.rs)
├── support/            # shared helpers (repo root, CLI/test binary locator)
├── fixtures/           # mock CPU, hotplug and plugin-timer fixtures
├── manifest/           # manifest/expander/validator/realizer/domain/boundary tests
├── runtime/            # platform/runtime/boot/CPU/device tests
├── fdt/                # device-tree tests
├── cli/                # CLI/control-plane/hotplug/IP end-to-end tests
├── components/         # component/ISA/conformance/seam-contract tests
├── ip/                 # IP package/library/session tests
└── plugin/             # plugin ABI/loader/static-dynamic parity tests
```

Unit test targets are named `unit-<package>-<module>-<tests>` (for example
`unit-rhetsim-core-time-tests`); integration targets keep the relative path
naming (`cli-domains`, `manifest-boot_plan`, ...).

## Run

All tests are launched through the test frontend (`rhetsim-test`):

```bash
rhetsim-test test                                   # whole workspace test suite
rhetsim-test test --suite unit                      # unit-* targets only
rhetsim-test test --suite integration               # integration targets only
rhetsim-test test --suite unit-rhetsim-core         # target prefix selection
rhetsim-test test --filter cells_roundtrip          # libtest name filter
rhetsim-test test --list                            # list matching targets/tests
rhetsim-test test --report-json report.json --report-md report.md
```

The runner builds the test binaries with cargo and executes them directly,
aggregating deterministic JSON/Markdown reports and exit codes
(0 pass, 1 test failure, 2 usage).

## Notes

- `tests/support::cli_bin()` locates the `rhetsim` binary (`RHETSIM_CLI_BIN`,
  or a fresh `cargo build -p rhetsim-cli`); `test_bin()` does the same for
  `rhetsim-test`.
- Test-only CLI options (for example `--report-json`, `--dump-mem`) are
  defined in `tools/rhetsim-test/src/test_options.rs`; the user CLI option
  table (`entry/rhetsim-cli/options.toml`) contains only user CLI options.
- Platform wrappers still map `./run.sh test <suite>` to `scripts/tests/<suite>.sh`;
  `./run.sh test sim` runs `rhetsim-test test` in the instance worktree.
- Test code may use the `CARGO_MANIFEST_DIR` of the `tests` package; resolve
  repository-relative paths from there (`../platforms/cpu`, ...).
- Skipped suites must go through `support::skip(label, reason)` (or the
  `require_kvm` / `skip_missing_arm64_asset` helpers). It prints
  `RHETSIM_SKIP <label>: <reason>` and appends `<label>\t<reason>` to the file
  named by `RHETSIM_SKIP_REPORT`. When `RHETSIM_SKIP_ALLOW` is set, only the
  comma-separated labels in that whitelist may skip; any other label panics
  (an explicitly empty value forbids every skip). A configured
  `RHETSIM_SKIP_REPORT` also requires `RHETSIM_SKIP_ALLOW` to fail closed, and
  `RHETSIM_REQUIRE_ALL=1` turns every skip into a test failure for mandatory
  local/controlled-host gates (in addition to `RHETSIM_REQUIRE_KVM=1` and
  `RHETSIM_REQUIRE_ARM64=1`). Validate reports with
  `scripts/check-skip-report.py --self-test` and
  `scripts/check-skip-report.py --policy tests/skip_policy.json --allow ... <report>`.
  `tests/skip_policy.json` records every hosted-CI allowed skip label's owner
  and mandatory local/controlled-host gate.
