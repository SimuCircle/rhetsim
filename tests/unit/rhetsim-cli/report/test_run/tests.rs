use rhetsim_cli::report::test_run::*;

fn context() -> ReportContext {
    let mut context = ReportContext::new("demo");
    context.source = Some("scenario");
    context.route = Some("platform");
    context.checker = Some("off");
    context.executed = true;
    context.run_time_ns = Some(10000);
    context.quantum_ns = Some(1000000);
    context
}

#[test]
fn report_is_deterministic_and_digested() {
    let rendered = render(&context(), true, 0).expect("render report");
    let payload: serde_json::Value = serde_json::from_str(&rendered.json).expect("report JSON");
    assert_eq!(payload["report"], REPORT_KIND);
    assert_eq!(payload["status"], "passed");
    assert_eq!(payload["digest_alg"], "fnv1a64");
    let digest = payload["digest"].as_str().expect("digest");
    let mut unsigned = payload.clone();
    let object = unsigned.as_object_mut().expect("object");
    object.remove("digest");
    object.remove("digest_alg");
    let canonical = serde_json::to_string(&unsigned).expect("canonical JSON");
    assert_eq!(
        digest,
        format!("fnv1a64:{:016x}", fnv1a64(canonical.as_bytes()))
    );

    let again = render(&context(), true, 0).expect("render again");
    assert_eq!(rendered.json, again.json);
    assert_eq!(rendered.markdown, again.markdown);

    let failed = render(&context(), false, 1).expect("render failed");
    let failed_payload: serde_json::Value =
        serde_json::from_str(&failed.json).expect("failed report JSON");
    let failed_digest = failed_payload["digest"].as_str().expect("digest");
    assert_ne!(digest, failed_digest);
    assert!(failed.markdown.contains("status: **failed**"));
    assert!(failed.markdown.contains(failed_digest));
}
