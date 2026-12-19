use rhetsim_control::run_dir::*;
use std::fs;

#[test]
fn session_ids_are_sanitized() {
    assert_eq!(sanitize("demo manifest"), "demo_manifest");
    assert_eq!(sanitize("../escape"), "_escape");
    assert_eq!(sanitize(""), "session");
    assert_eq!(sanitize(".."), "session");
}

#[test]
fn run_dir_layout_uses_top_level_bundle_paths() {
    let root = std::env::temp_dir().join(format!(
        "rhetsim-control-run-dir-{}-{}",
        std::process::id(),
        line!()
    ));
    let run_dir = RunDir::new(&root);
    run_dir.ensure().unwrap();
    assert!(run_dir.logs_dir().is_dir());
    assert_eq!(run_dir.evidence_path(), root.join("evidence.json"));
    assert_eq!(run_dir.timeline_path(), root.join("timeline.jsonl"));
    assert_eq!(run_dir.metrics_path(), root.join("metrics.json"));
    assert_eq!(run_dir.checker_path(), root.join("checker.json"));
    assert_eq!(run_dir.report_path(), root.join("report.md"));
    assert!(!run_dir.evidence_path().exists());
    assert!(!run_dir.timeline_dir().exists());
    assert!(!run_dir.evidence_dir().exists());
    fs::remove_dir_all(root).unwrap();
}
