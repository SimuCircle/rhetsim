//! `rhetsim-test` test/CI frontend entry point.

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("test") {
        std::process::exit(rhetsim_test::runner::run(&args[2..]));
    }
    let raw_args: Vec<String> = args.iter().skip(1).cloned().collect();
    let error_json = rhetsim_cli::raw_args_request_error_json(&raw_args);
    if let Err(error) = rhetsim_test::frontend::run_args(&args) {
        rhetsim_cli::report_cli_error(&error, rhetsim_test::frontend::PROGRAM, error_json);
        std::process::exit(error.exit_code());
    }
}
