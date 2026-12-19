use std::process::ExitCode;

fn usage() {
    eprintln!("rhetsim-dbg: interactive debugger");
    eprintln!("Usage: attach to a running simulation via QMP, or use as a library");
    eprintln!("Available commands: step, continue, break <addr>, delete <addr>, info regs, x/<n> <addr>, quit");
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || (args.len() == 1 && matches!(args[0].as_str(), "--help" | "-h")) {
        usage();
        return ExitCode::SUCCESS;
    }
    eprintln!("rhetsim-dbg: unsupported argument(s): {}", args.join(" "));
    usage();
    ExitCode::from(2)
}
