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

#[test]
fn prepare_cleans_stale_bundle_outputs_and_logs() {
    let root = std::env::temp_dir().join(format!(
        "rhetsim-control-run-dir-prepare-{}-{}",
        std::process::id(),
        line!()
    ));
    let run_dir = RunDir::new(&root);
    run_dir.ensure().unwrap();
    for (name, contents) in [
        ("evidence.json", "stale evidence"),
        ("timeline.jsonl", "stale timeline"),
        ("metrics.json", "stale metrics"),
        ("checker.json", "stale checker"),
        ("report.md", "stale report"),
        ("report.md.tmp", "stale tmp"),
        ("unrelated.txt", "keep me"),
    ] {
        fs::write(root.join(name), contents).unwrap();
    }
    fs::write(run_dir.logs_dir().join("old.log"), "stale log").unwrap();
    fs::create_dir_all(run_dir.evidence_dir()).unwrap();
    fs::write(run_dir.evidence_dir().join("old.json"), "{}").unwrap();

    run_dir.prepare().unwrap();
    assert!(run_dir.logs_dir().is_dir());
    for name in [
        "evidence.json",
        "timeline.jsonl",
        "metrics.json",
        "checker.json",
        "report.md",
        "report.md.tmp",
    ] {
        assert!(!root.join(name).exists(), "{name} should be removed");
    }
    assert!(!run_dir.logs_dir().join("old.log").exists());
    assert!(!run_dir.evidence_dir().exists());
    assert_eq!(
        fs::read_to_string(root.join("unrelated.txt")).unwrap(),
        "keep me"
    );
    fs::remove_dir_all(root).unwrap();
}
