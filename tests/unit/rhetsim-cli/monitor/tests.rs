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
