use rhetsim_cli::cli::logging::*;
use rhetsim_core::diag::LogLevel;
use rhetsim_core::diag::TraceCategory;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn parses_defaults() {
    let opts = parse(&args(&["platform.toml"])).unwrap();
    assert_eq!(opts.level, LogLevel::Info);
    assert!(opts.trace.is_empty());
    assert!(opts.log_file.is_none());
    assert!(opts.trace_file.is_none());
}

#[test]
fn parses_diagnostic_flags() {
    let opts = parse(&args(&[
        "platform.toml",
        "--log-level",
        "debug",
        "--trace",
        "exec,cpu",
        "--trace-file",
        "trace.log",
    ]))
    .unwrap();
    assert_eq!(opts.level, LogLevel::Debug);
    assert_eq!(opts.trace, vec![TraceCategory::Exec, TraceCategory::Cpu]);
    assert_eq!(opts.trace_file.as_deref(), Some("trace.log"));
}

#[test]
fn parses_inline_diagnostic_flags() {
    let opts = parse(&args(&[
        "platform.toml",
        "--log-level=debug",
        "--trace=exec,cpu",
        "--log-file=out=put.log",
        "--trace-file=trace.log",
    ]))
    .unwrap();
    assert_eq!(opts.level, LogLevel::Debug);
    assert_eq!(opts.trace, vec![TraceCategory::Exec, TraceCategory::Cpu]);
    assert_eq!(opts.log_file.as_deref(), Some("out=put.log"));
    assert_eq!(opts.trace_file.as_deref(), Some("trace.log"));
    assert!(parse(&args(&["platform.toml", "--log-level=loud"])).is_err());
    assert!(parse(&args(&["platform.toml", "--log-level="])).is_err());
}

#[test]
fn rejects_missing_or_bad_values() {
    assert!(parse(&args(&["platform.toml", "--trace"])).is_err());
    assert!(parse(&args(&["platform.toml", "--log-level", "loud"])).is_err());
    assert!(parse(&args(&["platform.toml", "--trace", "nope"])).is_err());
    assert!(parse(&args(&[
        "platform.toml",
        "--log-file",
        "same.log",
        "--trace-file",
        "same.log",
    ]))
    .is_err());
}

#[test]
fn legacy_debug_env_maps_to_tracing_targets() {
    let targets = legacy_debug_targets_from(|name| {
        matches!(name, "RHETSIM_VIRTIO_DEBUG" | "RHETSIM_JIT_STATS")
    });
    assert!(targets.contains(&"rhetsim::virtio::net"));
    assert!(targets.contains(&"rhetsim::virtio::mmio"));
    assert!(targets.contains(&"rhetsim::jit"));
    assert!(!targets.contains(&"rhetsim::x86"));
    assert!(legacy_debug_targets_from(|_| false).is_empty());
}
