use rhetsim_cli::monitor::*;
use rhetsim_control::Session;

#[test]
fn marker_scanner_records_boot_marker_once_across_chunks() {
    let mut session = Session::with_builtins();
    let mut scanner = MarkerScanner::default();
    let markers = vec!["RHETSIM_READY".to_string()];
    scanner.feed(b"booting\nRHETSIM_", &markers, &mut session);
    scanner.feed(b"READY\nRHETSIM_READY\n", &markers, &mut session);
    scanner.flush(&markers, &mut session);
    let handle = session.timeline_handle();
    let timeline = handle.lock().unwrap();
    let events: Vec<_> = timeline
        .events()
        .iter()
        .filter(|event| event.kind == "boot.marker")
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].correlation_id.as_deref(), Some("boot"));
    assert_eq!(events[0].detail, "marker=RHETSIM_READY");
}

#[test]
fn marker_scanner_matches_exact_chunked_crlf_lines_and_flushes_tail() {
    let mut session = Session::with_builtins();
    let mut scanner = MarkerScanner::default();
    let markers = vec!["READY".to_string(), "DONE".to_string()];
    scanner.feed(b"prefix READY\r\nREADY extra\r\n", &markers, &mut session);
    let handle = session.timeline_handle();
    assert!(!handle
        .lock()
        .unwrap()
        .events()
        .iter()
        .any(|event| event.kind == "boot.marker"));

    scanner.feed(b"READY\r", &markers, &mut session);
    scanner.feed(b"\nDONE", &markers, &mut session);
    scanner.flush(&markers, &mut session);
    scanner.flush(&markers, &mut session);
    let timeline = handle.lock().unwrap();
    let markers_seen: Vec<&str> = timeline
        .events()
        .iter()
        .filter(|event| event.kind == "boot.marker")
        .map(|event| event.detail.as_str())
        .collect();
    assert_eq!(markers_seen, vec!["marker=READY", "marker=DONE"]);
}

fn boot_override_preparation(extra: &[&str]) -> rhetsim_cli::boot::platform::RunPreparation {
    use rhetsim_cli::boot::platform::{BootPreparationOptions, RunPreparation};
    use rhetsim_cli::cli::args::ParsedArgs;
    use rhetsim_cli::cli::logging::Options;

    let manifest = r#"
schema_version = 2
name = "override-digest"

[boot]
firmware = "missing.bin"

[[domains]]
id = "root"

[[domains.units]]
id = "dram0"
kind = "rhetsim-mem-dram"

[domains.units.config]
base = 2147483648
size = 1048576

[[domains.units]]
id = "clint0"
kind = "rhetsim-intc-clint"

[[domains.units]]
id = "plic0"
kind = "rhetsim-intc-plic"

[[domains.units]]
id = "uart0"
kind = "rhetsim-io-uart"

[[domains.units]]
id = "rv-core0"
kind = "rhetsim-cpu-riscv"
"#;
    let document = rhetsim_manifest::load_document_from_str(manifest)
        .expect("parse manifest")
        .document;
    let mut args = vec![
        "rhetsim".to_string(),
        "manifest.toml".to_string(),
        "--batch".to_string(),
    ];
    args.extend(extra.iter().map(|arg| arg.to_string()));
    let parsed = ParsedArgs::parse(&args).expect("parse args");
    let diag = Options {
        level: rhetsim_core::diag::LogLevel::Error,
        log_file: None,
        trace: Vec::new(),
        trace_file: None,
    };
    RunPreparation::new(
        &document,
        std::path::Path::new("."),
        &parsed,
        &diag,
        BootPreparationOptions::default(),
        None,
    )
    .expect("prepare manifest")
}

#[test]
fn effective_manifest_digest_tracks_cli_overrides_and_records_override_digest() {
    let base = boot_override_preparation(&[]);
    let base_digest = base.manifest_digest.clone().expect("base digest");
    assert!(base_digest.starts_with("sha256:"));
    assert_eq!(base.overrides_digest, None);

    let memory = boot_override_preparation(&["-m", "128M"]);
    assert_ne!(
        memory.manifest_digest.clone().expect("memory digest"),
        base_digest
    );
    let memory_override = memory
        .overrides_digest
        .clone()
        .expect("memory override digest");
    assert!(memory_override.starts_with("sha256:"));

    let append = boot_override_preparation(&["--append", "console=ttyS0"]);
    assert_ne!(
        append.manifest_digest.clone().expect("append digest"),
        base_digest
    );
    assert_ne!(
        append.manifest_digest.clone().expect("append digest"),
        memory.manifest_digest.clone().expect("memory digest")
    );
    assert_ne!(
        append
            .overrides_digest
            .clone()
            .expect("append override digest"),
        memory_override
    );

    let repeated = boot_override_preparation(&["-m", "128M"]);
    assert_eq!(repeated.manifest_digest, memory.manifest_digest);
    assert_eq!(repeated.overrides_digest, memory.overrides_digest);
}
