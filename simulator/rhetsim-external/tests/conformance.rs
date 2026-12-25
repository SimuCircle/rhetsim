//! External-adapter conformance suite tests (test double and stdio process).

use rhetsim_external::{
    connect_transport, run_conformance, ExternalConnectConfig, ExternalHelloRequest,
    ExternalIrqDesc, IrqKind, ResponseStatus, TestDoubleConfig, TestDoubleEvent,
    TestDoubleTransport, WindowDesc, WindowSide,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const CONFORMANCE_CHECKS: usize = 16;

fn event_config() -> TestDoubleConfig {
    let mut config = TestDoubleConfig::new();
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 150,
        irq_id: "irq0".into(),
        action: "raise".into(),
    });
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 200,
        irq_id: "irq0".into(),
        action: "lower".into(),
    });
    config
}

fn hello(adapter: &str) -> ExternalHelloRequest {
    ExternalHelloRequest {
        op: "hello".into(),
        time_ns: 0,
        protocol_version: 1,
        boundary_id: "ext0".into(),
        adapter: adapter.into(),
        capabilities: vec!["sync".into(), "address_window".into(), "irq_route".into()],
        windows: vec![
            WindowDesc {
                id: 0,
                side: WindowSide::A,
                base: 0x1000,
                size: 0x1000,
                target_base: 0x2000,
            },
            WindowDesc {
                id: 1,
                side: WindowSide::B,
                base: 0x3000,
                size: 0x1000,
                target_base: 0x8000_0000,
            },
        ],
        irqs: vec![ExternalIrqDesc {
            id: "irq0".into(),
            line: 5,
            kind: IrqKind::Level,
        }],
        epoch: 0,
        event_results: Vec::new(),
    }
}

fn mock_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("mock_adapter.py")
}

#[test]
fn test_double_passes_conformance_suite() {
    let report = run_conformance(
        || {
            Ok(Box::new(TestDoubleTransport::with_config(event_config()))
                as Box<dyn rhetsim_external::Transport>)
        },
        &hello("test_double"),
    );
    assert!(report.passed(), "{}", report.summary());
    assert_eq!(report.checks.len(), CONFORMANCE_CHECKS);
}

#[test]
fn faulty_test_double_fails_conformance_suite() {
    let mut config = TestDoubleConfig::new();
    config.fail_op("mem_read", ResponseStatus::PermissionDenied);
    let report = run_conformance(
        || {
            Ok(Box::new(TestDoubleTransport::with_config(config.clone()))
                as Box<dyn rhetsim_external::Transport>)
        },
        &hello("test_double"),
    );
    assert!(!report.passed(), "{}", report.summary());
    assert!(report
        .failed_checks()
        .iter()
        .any(|check| check.name == "memory_roundtrip"));
    assert_eq!(report.checks.len(), CONFORMANCE_CHECKS);
}

#[test]
fn disconnecting_adapter_fails_bad_frame_check() {
    let mut config = TestDoubleConfig::new();
    config.disconnect_on_request(1);
    let report = run_conformance(
        || {
            Ok(Box::new(TestDoubleTransport::with_config(config.clone()))
                as Box<dyn rhetsim_external::Transport>)
        },
        &hello("test_double"),
    );
    assert!(!report.passed(), "{}", report.summary());
    assert!(
        report
            .failed_checks()
            .iter()
            .any(|check| check.name == "bad_frame_rejected"),
        "{}",
        report.summary()
    );
}

#[test]
fn stdio_mock_process_passes_conformance_suite() {
    let script = mock_script();
    let report = run_conformance(
        || {
            let config = ExternalConnectConfig {
                adapter: "rtl".into(),
                endpoint: Some("stdio".into()),
                command: Some(vec![
                    "python3".into(),
                    "-u".into(),
                    script.to_string_lossy().into_owned(),
                ]),
                timeout: Duration::from_secs(5),
                test_double: Default::default(),
            };
            connect_transport(&config)
        },
        &hello("rtl"),
    );
    assert!(report.passed(), "{}", report.summary());
    assert_eq!(report.checks.len(), CONFORMANCE_CHECKS);
}

#[test]
fn unix_mock_process_passes_conformance_suite() {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let script = mock_script();
    let report = run_conformance(
        || {
            let index = NEXT.fetch_add(1, Ordering::Relaxed);
            let socket =
                std::env::temp_dir().join(format!("rhex-conf-{}-{index}.sock", std::process::id()));
            let path = socket.to_string_lossy().into_owned();
            let config = ExternalConnectConfig {
                adapter: "systemc".into(),
                endpoint: Some(format!("unix:{path}")),
                command: Some(vec![
                    "python3".into(),
                    "-u".into(),
                    script.to_string_lossy().into_owned(),
                    "unix".into(),
                    path,
                ]),
                timeout: Duration::from_secs(5),
                test_double: Default::default(),
            };
            connect_transport(&config)
        },
        &hello("systemc"),
    );
    assert!(report.passed(), "{}", report.summary());
    assert_eq!(report.checks.len(), CONFORMANCE_CHECKS);
}
