# Tests

All Rust test code lives under this package (`rhetsim-tests`). Production
source crates contain no test modules, `#[cfg(test)]` blocks or test hooks;
tests reference the crates through their public API instead.

```text
tests/
├── Cargo.toml          # rhetsim-tests；autotests = false，显式 [[test]]
├── unit/               # unit tests moved out of crates (<package>/<module>/<tests>.rs)
├── support/            # shared helpers (repo root, CLI/test binary locator)
├── fixtures/           # mock CPU, hotplug and plugin-timer fixtures
├── manifest/           # manifest/expander/validator/realizer/domain/boundary tests
├── runtime/            # platform/runtime/boot/CPU/device tests
├── fdt/                # device-tree tests
├── cli/                # CLI/control-plane/hotplug/IP end-to-end tests
├── components/         # component/ISA/conformance tests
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
  repository-relative paths from there (`../platforms/reference`, ...).
