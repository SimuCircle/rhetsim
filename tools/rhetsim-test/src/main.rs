//! `rhetsim-test` test/CI frontend entry point.
//!
//! Shares the `rhetsim_cli` frontend library and option table with the user
//! CLI; only the binary-scoped options and report/exit-code wrapper differ.

fn main() {
    rhetsim_cli::run_test_cli();
}
