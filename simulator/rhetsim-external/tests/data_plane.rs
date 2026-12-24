//! External protocol data-plane tests against the in-process test double.

use rhetsim_core::error::RhetError;
use rhetsim_external::{
    EventResult, ExternalClient, ExternalHelloRequest, ExternalIrqDesc, IrqKind, ResponseStatus,
    TestDoubleConfig, TestDoubleEvent, TestDoubleLocalMemOp, TestDoubleTransport, WindowDesc,
    WindowSide, EXTERNAL_MAX_MEM_BYTES,
};

fn hello(max_window: u64) -> ExternalHelloRequest {
    ExternalHelloRequest {
        op: "hello".into(),
        time_ns: 0,
        protocol_version: 1,
        boundary_id: "ext0".into(),
        adapter: "test_double".into(),
        capabilities: vec!["sync".into(), "address_window".into(), "irq_route".into()],
        windows: vec![
            WindowDesc {
                id: 0,
                side: WindowSide::A,
                base: 0x1000,
                size: max_window,
                target_base: 0x200000,
            },
            WindowDesc {
                id: 1,
                side: WindowSide::B,
                base: 0x3000,
                size: 0x1000,
                target_base: 0x80000000,
            },
        ],
        irqs: vec![
            ExternalIrqDesc {
                id: "irq0".into(),
                line: 5,
                kind: IrqKind::Level,
            },
            ExternalIrqDesc {
                id: "irq1".into(),
                line: 7,
                kind: IrqKind::Edge,
            },
        ],
        epoch: 0,
        event_results: Vec::new(),
    }
}

fn result(event_id: u64) -> EventResult {
    EventResult {
        event_id,
        status: ResponseStatus::Ok,
        detail: None,
        data: None,
        old: None,
    }
}

#[test]
fn test_double_memory_atomic_and_two_phase_write() {
    let mut client = ExternalClient::new(Box::new(TestDoubleTransport::new()));
    let response = client.handshake(&hello(0x1000)).expect("handshake");
    assert_eq!(response.protocol_version, Some(1));

    let write = client
        .mem_write(1, 0, 0x10, &[0x00, 0x01, 0x02, 0x03, 0x04], Vec::new())
        .expect("mem_write");
    assert_eq!(write.status, ResponseStatus::Ok);
    let read = client
        .mem_read(2, 0, 0x10, 5, Vec::new())
        .expect("mem_read");
    assert_eq!(read.status, ResponseStatus::Ok);
    assert_eq!(read.data.as_deref(), Some("0001020304"));

    let init = 10u64.to_le_bytes();
    client
        .mem_write(3, 0, 0x20, &init, Vec::new())
        .expect("atomic init");
    let add = client
        .mem_atomic(4, 0, 0x20, 8, "add", Some(5), None, None, Vec::new())
        .expect("atomic add");
    assert_eq!(add.status, ResponseStatus::Ok);
    assert_eq!(add.old, Some(10));
    let cas = client
        .mem_atomic(5, 0, 0x20, 8, "cas", None, Some(15), Some(20), Vec::new())
        .expect("atomic cas");
    assert_eq!(cas.status, ResponseStatus::Ok);
    assert_eq!(cas.old, Some(15));
    let read = client
        .mem_read(6, 0, 0x20, 8, Vec::new())
        .expect("atomic read back");
    assert_eq!(
        read.data.as_deref(),
        Some(rhetsim_external::encode_hex(&20u64.to_le_bytes()).as_str())
    );

    // Aborted two-phase write leaves no partial data.
    client
        .mem_write_begin(7, 0, 0x100, 4, 9, Vec::new())
        .expect("begin");
    client
        .mem_write_chunk(8, 9, 0, &[0xaa, 0xbb], Vec::new())
        .expect("chunk");
    let abort = client.mem_write_abort(9, 9, Vec::new()).expect("abort");
    assert_eq!(abort.status, ResponseStatus::Ok);
    let read = client
        .mem_read(10, 0, 0x100, 4, Vec::new())
        .expect("read aborted");
    assert_eq!(read.data.as_deref(), Some("00000000"));

    // Committed two-phase write becomes visible atomically.
    client
        .mem_write_begin(11, 0, 0x100, 5, 10, Vec::new())
        .expect("begin");
    client
        .mem_write_chunk(12, 10, 0, &[1, 2], Vec::new())
        .expect("chunk 1");
    client
        .mem_write_chunk(13, 10, 2, &[3, 4, 5], Vec::new())
        .expect("chunk 2");
    let commit = client.mem_write_commit(14, 10, Vec::new()).expect("commit");
    assert_eq!(commit.status, ResponseStatus::Ok);
    let read = client
        .mem_read(15, 0, 0x100, 5, Vec::new())
        .expect("read committed");
    assert_eq!(read.data.as_deref(), Some("0102030405"));

    // Incomplete commit is rejected and does not write partial data.
    client
        .mem_write_begin(16, 0, 0x200, 4, 11, Vec::new())
        .expect("begin incomplete");
    client
        .mem_write_chunk(17, 11, 0, &[9, 9], Vec::new())
        .expect("partial chunk");
    let commit = client
        .mem_write_commit(18, 11, Vec::new())
        .expect("commit incomplete");
    assert_eq!(commit.status, ResponseStatus::ProtocolError);
    client
        .mem_write_abort(19, 11, Vec::new())
        .expect("abort incomplete");
    let read = client
        .mem_read(20, 0, 0x200, 4, Vec::new())
        .expect("read incomplete");
    assert_eq!(read.data.as_deref(), Some("00000000"));
}

#[test]
fn test_double_status_errors_and_bounds_are_reported() {
    let mut config = TestDoubleConfig::new();
    config.fail_op_with_detail(
        "mem_read",
        ResponseStatus::PermissionDenied,
        Some("denied by policy".into()),
    );
    let mut client = ExternalClient::new(Box::new(TestDoubleTransport::with_config(config)));
    client.handshake(&hello(0x1000)).expect("handshake");
    let denied = client
        .mem_read(1, 0, 0, 4, Vec::new())
        .expect("denied response");
    assert_eq!(denied.status, ResponseStatus::PermissionDenied);
    assert_eq!(denied.detail.as_deref(), Some("denied by policy"));

    let mut bounds_client = ExternalClient::new(Box::new(TestDoubleTransport::with_config(
        TestDoubleConfig::new(),
    )));
    bounds_client.handshake(&hello(0x1000)).expect("handshake");
    let unmapped = bounds_client
        .mem_write(2, 0, 0x2000, &[1], Vec::new())
        .expect("out of range response");
    assert_eq!(unmapped.status, ResponseStatus::Unmapped);
    let missing_window = bounds_client
        .mem_read(3, 99, 0, 1, Vec::new())
        .expect("missing window response");
    assert_eq!(missing_window.status, ResponseStatus::Unmapped);
    let side_b = bounds_client
        .mem_write(4, 1, 0, &[1], Vec::new())
        .expect("side-b host write response");
    assert_eq!(side_b.status, ResponseStatus::Unmapped);
}

#[test]
fn test_double_events_next_event_and_event_results_delivery() {
    let (mut config, observer) = TestDoubleConfig::new().with_observer();
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 10,
        irq_id: "irq0".into(),
        action: "raise".into(),
    });
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 20,
        window: 1,
        offset: 4,
        op: TestDoubleLocalMemOp::Read { len: 4 },
    });
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 30,
        window: 1,
        offset: 0,
        op: TestDoubleLocalMemOp::Write {
            data: vec![0xaa, 0xbb],
        },
    });
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 40,
        irq_id: "irq1".into(),
        action: "pulse".into(),
    });
    config.schedule_event(TestDoubleEvent::LocalMem {
        time_ns: 50,
        window: 1,
        offset: 8,
        op: TestDoubleLocalMemOp::Atomic {
            access_size: 4,
            atomic_op: "add".into(),
            src: Some(3),
            expected: None,
            new_value: None,
        },
    });
    let mut client = ExternalClient::new(Box::new(TestDoubleTransport::with_config(config)));
    let response = client.handshake(&hello(0x1000)).expect("handshake");
    assert_eq!(response.next_event_ns, Some(10));
    assert!(response.events.is_empty());

    let response = client
        .mem_write(10, 0, 0, &[0x55], vec![result(99)])
        .expect("mem_write at 10");
    assert_eq!(response.events.len(), 1);
    assert_eq!(response.events[0].time_ns(), 10);
    assert_eq!(response.next_event_ns, Some(20));
    {
        let obs = observer.lock().unwrap();
        let last = obs.requests.last().expect("observed request");
        assert_eq!(last.0, "mem_write");
        assert_eq!(last.1.len(), 1);
        assert_eq!(last.1[0].event_id, 99);
    }

    let response = client
        .mem_read(20, 0, 0, 1, Vec::new())
        .expect("mem_read at 20");
    assert_eq!(response.events.len(), 1);
    assert_eq!(response.events[0].time_ns(), 20);
    assert_eq!(response.next_event_ns, Some(30));

    let response = client.sync(30, vec![result(1)]).expect("sync at 30");
    assert_eq!(response.events.len(), 1);
    assert_eq!(response.events[0].time_ns(), 30);
    assert_eq!(response.next_event_ns, Some(40));
    {
        let obs = observer.lock().unwrap();
        let last = obs.requests.last().expect("observed sync");
        assert_eq!(last.0, "sync");
        assert_eq!(last.1[0].event_id, 1);
    }

    let response = client.sync(40, vec![result(2)]).expect("sync at 40");
    assert_eq!(response.events.len(), 1);
    assert_eq!(response.events[0].time_ns(), 40);
    assert_eq!(response.next_event_ns, Some(50));

    let response = client.sync(50, vec![result(3)]).expect("sync at 50");
    assert_eq!(response.events.len(), 1);
    assert_eq!(response.next_event_ns, None);

    // Repeated sync at the same time is idempotent.
    let response = client.sync(50, Vec::new()).expect("repeat sync");
    assert!(response.events.is_empty());
    assert_eq!(response.next_event_ns, None);

    let obs = observer.lock().unwrap();
    let delivered: Vec<&Vec<EventResult>> = obs
        .requests
        .iter()
        .filter(|(_, results)| !results.is_empty())
        .map(|(_, results)| results)
        .collect();
    assert_eq!(delivered.len(), 4);
    assert_eq!(
        delivered
            .iter()
            .map(|results| results[0].event_id)
            .collect::<Vec<_>>(),
        vec![99, 1, 2, 3]
    );
}

#[test]
fn test_double_rejects_invalid_scheduled_event_response() {
    let mut config = TestDoubleConfig::new();
    config.schedule_event(TestDoubleEvent::Irq {
        time_ns: 5,
        irq_id: "irq0".into(),
        action: "bogus".into(),
    });
    let mut client = ExternalClient::new(Box::new(TestDoubleTransport::with_config(config)));
    client.handshake(&hello(0x1000)).expect("handshake");
    let error = client.sync(5, Vec::new()).expect_err("invalid event");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
}

#[test]
fn test_double_disconnect_and_large_chunked_write() {
    // 300 KiB write exercises the two-phase chunk path (>256 KiB).
    let mut config = TestDoubleConfig::new();
    let hello = hello(0x80000);
    let mut client =
        ExternalClient::new(Box::new(TestDoubleTransport::with_config(config.clone())));
    client.handshake(&hello).expect("handshake");
    let data: Vec<u8> = (0..(EXTERNAL_MAX_MEM_BYTES + 1024))
        .map(|index| (index % 251) as u8)
        .collect();
    client
        .mem_write_begin(1, 0, 0x1000, data.len() as u64, 1, Vec::new())
        .expect("begin");
    let first = &data[..EXTERNAL_MAX_MEM_BYTES];
    let second = &data[EXTERNAL_MAX_MEM_BYTES..];
    client
        .mem_write_chunk(2, 1, 0, first, Vec::new())
        .expect("chunk 1");
    client
        .mem_write_chunk(3, 1, EXTERNAL_MAX_MEM_BYTES as u64, second, Vec::new())
        .expect("chunk 2");
    client.mem_write_commit(4, 1, Vec::new()).expect("commit");
    let first = client
        .mem_read(5, 0, 0x1000, EXTERNAL_MAX_MEM_BYTES as u32, Vec::new())
        .expect("read first");
    let second = client
        .mem_read(
            6,
            0,
            0x1000 + EXTERNAL_MAX_MEM_BYTES as u64,
            (data.len() - EXTERNAL_MAX_MEM_BYTES) as u32,
            Vec::new(),
        )
        .expect("read second");
    let mut decoded = rhetsim_external::decode_hex(first.data.as_deref().unwrap()).unwrap();
    decoded.extend(rhetsim_external::decode_hex(second.data.as_deref().unwrap()).unwrap());
    assert_eq!(decoded, data);

    // A transport failure surfaces as a protocol error from the client.
    config.disconnect_on_request(2);
    let mut client = ExternalClient::new(Box::new(TestDoubleTransport::with_config(config)));
    client.handshake(&hello).expect("handshake");
    let error = client
        .mem_read(1, 0, 0, 4, Vec::new())
        .expect_err("disconnect");
    assert!(matches!(error, RhetError::ProtocolError(_)), "{error}");
}
