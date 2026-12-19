use rhetsim_core::diag::*;

#[test]
fn parse_trace_list() {
    assert_eq!(
        TraceCategory::parse_list("exec, cpu ,int").expect("valid trace list"),
        vec![TraceCategory::Exec, TraceCategory::Cpu, TraceCategory::Int]
    );
}

#[test]
fn parse_all_expands_once() {
    let all = TraceCategory::parse_list("all,exec").expect("valid trace list");
    assert_eq!(all.len(), TraceCategory::ALL.len());
}

#[test]
fn parse_rejects_unknown_category() {
    assert!(TraceCategory::parse_list("exec,nope").is_err());
    assert!(TraceCategory::parse_list(" , ").is_err());
}

#[test]
fn targets_are_unique() {
    let mut targets: Vec<_> = TraceCategory::ALL.iter().map(|c| c.target()).collect();
    targets.sort_unstable();
    targets.dedup();
    assert_eq!(targets.len(), TraceCategory::ALL.len());
}

#[test]
fn parse_log_level() {
    assert_eq!(LogLevel::parse("DEBUG"), Some(LogLevel::Debug));
    assert_eq!(LogLevel::parse("warning"), Some(LogLevel::Warn));
    assert_eq!(LogLevel::parse("loud"), None);
}
