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

#[test]
fn evidence_env_records_switches_without_host_paths() {
    let vars = rhetsim_core::diag::env::evidence_vars_from(|name| match name {
        "RHETSIM_VIRTIO_DEBUG" => Some("1".to_string()),
        "RHETSIM_RVV_CENSUS" => Some("/tmp/secret/census.txt".to_string()),
        "RHETSIM_MTTCG_SLICE" => Some("2048".to_string()),
        _ => None,
    });
    assert_eq!(
        vars.get("RHETSIM_VIRTIO_DEBUG").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        vars.get("RHETSIM_RVV_CENSUS").map(String::as_str),
        Some("set")
    );
    assert_eq!(
        vars.get("RHETSIM_MTTCG_SLICE").map(String::as_str),
        Some("2048")
    );
    assert!(!vars.contains_key("RHETSIM_X86_DEBUG"));
}

#[test]
fn env_registry_lists_are_unique_and_consistent() {
    let mut names = rhetsim_core::diag::env::EVIDENCE_VARIABLES.to_vec();
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count);
    for flag in rhetsim_core::diag::env::DEBUG_VARIABLES {
        assert!(rhetsim_core::diag::env::EVIDENCE_VARIABLES.contains(flag));
    }
}
