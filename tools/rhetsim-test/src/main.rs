//! `rhetsim-test` test/CI frontend entry point.
//!
//! Shares the `rhetsim_cli` frontend library and option table with the user
//! CLI; only the binary-scoped options and report/exit-code wrapper differ.

mod runner;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("test") {
        std::process::exit(runner::run(&args[2..]));
    }
    rhetsim_cli::run_test_cli();
}
