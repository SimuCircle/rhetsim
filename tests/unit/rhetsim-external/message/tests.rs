//! External-adapter strict JSON message schema seam tests.

use rhetsim_external::{
    decode_hex, encode_hex, encode_json, encode_json_bounded, parse_hello_response,
    parse_mem_atomic_response, parse_mem_read_response, parse_request, parse_status_response,
    EventResult, ExternalHelloRequest, ExternalIrqDesc, ExternalSyncRequest, IrqKind, Request,
    ResponseStatus, WindowDesc, WindowSide, EXTERNAL_MAX_MEM_BYTES, MAX_ADAPTER_NAME_BYTES,
    MAX_DETAIL_BYTES, MAX_EVENTS_PER_RESPONSE, MAX_EVENT_RESULTS, MAX_HELLO_CAPABILITIES,
    MAX_HELLO_IRQS, MAX_HELLO_WINDOWS, MAX_IRQ_ID_BYTES,
};

#[test]
fn hello_request_round_trips_strictly() {
    let hello = ExternalHelloRequest {
        op: "hello".into(),
        time_ns: 0,
        protocol_version: 1,
        boundary_id: "ext0".into(),
        adapter: "test_double".into(),
        capabilities: vec!["sync".into()],
        windows: vec![WindowDesc {
            id: 0,
            side: WindowSide::A,
            base: 0x1000,
            size: 0x1000,
            target_base: 0,
        }],
        irqs: vec![ExternalIrqDesc {
            id: "irq0".into(),
            line: 5,
            kind: IrqKind::Level,
        }],
        epoch: 0,
        event_results: Vec::new(),
    };
    let payload = encode_json(&hello).expect("encode");
    let parsed = parse_request(&payload).expect("parse");
    assert_eq!(parsed, Request::Hello(hello));
}

#[test]
fn rejects_unknown_fields_bad_types_and_limits() {
    let missing_op = br#"{"time_ns":0}"#;
    assert!(parse_request(missing_op).is_err());

    let unknown_field = br#"{"op":"quiesce","time_ns":0,"extra":1}"#;
    assert!(parse_request(unknown_field).is_err());

    let unknown_op = br#"{"op":"bogus","time_ns":0}"#;
    assert!(parse_request(unknown_op).is_err());

    let non_object = br#"[1,2,3]"#;
    assert!(parse_request(non_object).is_err());

    let float_time = br#"{"op":"quiesce","time_ns":1.5}"#;
    assert!(parse_request(float_time).is_err());

    let too_many_results = {
        let results: Vec<String> = (0..=MAX_EVENT_RESULTS)
            .map(|id| format!(r#"{{"event_id":{id},"status":"ok"}}"#))
            .collect();
        format!(
            r#"{{"op":"quiesce","time_ns":0,"event_results":[{}]}}"#,
            results.join(",")
        )
    };
    assert!(parse_request(too_many_results.as_bytes()).is_err());

    let oversized_read = format!(
        r#"{{"op":"mem_read","time_ns":0,"window":0,"offset":0,"len":{}}}"#,
        EXTERNAL_MAX_MEM_BYTES + 1
    );
    assert!(parse_request(oversized_read.as_bytes()).is_err());

    let bad_hex = br#"{"op":"mem_write","time_ns":0,"window":0,"offset":0,"len":1,"data":"zz"}"#;
    assert!(parse_request(bad_hex).is_err());

    let uppercase_hex =
        br#"{"op":"mem_write","time_ns":0,"window":0,"offset":0,"len":1,"data":"AA"}"#;
    assert!(parse_request(uppercase_hex).is_err());

    let length_mismatch =
        br#"{"op":"mem_write","time_ns":0,"window":0,"offset":0,"len":2,"data":"aa"}"#;
    assert!(parse_request(length_mismatch).is_err());

    let bad_atomic =
        br#"{"op":"mem_atomic","time_ns":0,"window":0,"offset":0,"access_size":3,"atomic_op":"add","src":1}"#;
    assert!(parse_request(bad_atomic).is_err());
    let missing_cas = br#"{"op":"mem_atomic","time_ns":0,"window":0,"offset":0,"access_size":8,"atomic_op":"cas","src":1}"#;
    assert!(parse_request(missing_cas).is_err());
}

#[test]
fn rejects_bad_responses_and_event_ordering() {
    let unknown = br#"{"status":"ok","adapter_name":"x","adapter_version":"1","bogus":1}"#;
    assert!(parse_hello_response(unknown).is_err());

    let bad_status = br#"{"status":"weird"}"#;
    assert!(parse_status_response(bad_status).is_err());

    let missing_data = br#"{"status":"ok"}"#;
    assert!(parse_mem_read_response(missing_data).is_err());

    let missing_old = br#"{"status":"ok"}"#;
    assert!(parse_mem_atomic_response(missing_old).is_err());

    let unordered = br#"{"status":"ok","events":[{"kind":"irq","id":1,"time_ns":5,"seq":0,"irq_id":"a","action":"pulse"},{"kind":"irq","id":2,"time_ns":4,"seq":1,"irq_id":"a","action":"pulse"}]}"#;
    assert!(parse_status_response(unordered).is_err());

    let too_many_events = {
        let events: Vec<String> = (0..=MAX_EVENTS_PER_RESPONSE)
            .map(|seq| {
                format!(
                    r#"{{"kind":"irq","id":{seq},"time_ns":0,"seq":{seq},"irq_id":"a","action":"pulse"}}"#
                )
            })
            .collect();
        format!(r#"{{"status":"ok","events":[{}]}}"#, events.join(","))
    };
    assert!(parse_status_response(too_many_events.as_bytes()).is_err());
}

#[test]
fn hex_helpers_are_lowercase_and_strict() {
    assert_eq!(encode_hex(&[0, 0xab, 0xff]), "00abff");
    assert_eq!(decode_hex("00abff").expect("decode"), vec![0, 0xab, 0xff]);
    assert!(decode_hex("0").is_err());
    assert!(decode_hex("0A").is_err());
    assert!(decode_hex("gg").is_err());
}

fn read_result(data_hex_bytes: usize) -> EventResult {
    EventResult {
        event_id: 1,
        status: ResponseStatus::Ok,
        detail: None,
        data: Some("00".repeat(data_hex_bytes)),
        old: None,
    }
}

#[test]
fn event_results_wire_budget_is_enforced() {
    // A single 256 KiB read result (512 KiB hex) exceeds the queue budget.
    let oversized = ExternalSyncRequest {
        op: "sync".into(),
        time_ns: 0,
        event_results: vec![read_result(EXTERNAL_MAX_MEM_BYTES)],
    };
    let payload = encode_json(&oversized).expect("encode oversized");
    let error = parse_request(&payload).expect_err("oversized result must fail");
    assert!(
        error.to_string().contains("event_results serialized size"),
        "{error}"
    );

    // One mid-sized result fits; two of them exceed the cumulative budget.
    let one = ExternalSyncRequest {
        op: "sync".into(),
        time_ns: 0,
        event_results: vec![read_result(140 * 1024)],
    };
    let payload = encode_json(&one).expect("encode one");
    assert!(parse_request(&payload).is_ok());

    let two = ExternalSyncRequest {
        op: "sync".into(),
        time_ns: 0,
        event_results: vec![read_result(140 * 1024), read_result(140 * 1024)],
    };
    let payload = encode_json(&two).expect("encode two");
    let error = parse_request(&payload).expect_err("cumulative budget must fail");
    assert!(
        error.to_string().contains("event_results serialized size"),
        "{error}"
    );
}

#[test]
fn encode_json_bounded_rejects_before_allocation() {
    let limit = 1024 * 1024;
    let small = "x".repeat(64);
    assert!(encode_json_bounded(&small, limit).is_ok());
    let large = "x".repeat(limit + 1);
    let error = encode_json_bounded(&large, limit).expect_err("oversized payload");
    assert!(error.to_string().contains("exceeds limit"), "{error}");
}

fn hello_request() -> ExternalHelloRequest {
    ExternalHelloRequest {
        op: "hello".into(),
        time_ns: 0,
        protocol_version: 1,
        boundary_id: "ext0".into(),
        adapter: "test_double".into(),
        capabilities: vec!["sync".into()],
        windows: Vec::new(),
        irqs: Vec::new(),
        epoch: 0,
        event_results: Vec::new(),
    }
}

#[test]
fn duplicate_json_keys_are_rejected_at_every_depth() {
    let request = br#"{"op":"sync","op":"quiesce","time_ns":0}"#;
    let error = parse_request(request).expect_err("duplicate request key");
    assert!(error.to_string().contains("duplicate key"), "{error}");

    let response = br#"{"status":"ok","status":"internal_error"}"#;
    let error = parse_status_response(response).expect_err("duplicate response key");
    assert!(error.to_string().contains("duplicate key"), "{error}");

    let nested = br#"{"op":"hello","time_ns":0,"protocol_version":1,"boundary_id":"ext0","adapter":"test_double","capabilities":[],"windows":[{"id":0,"id":1,"side":"a","base":0,"size":0,"target_base":0}],"irqs":[],"epoch":0}"#;
    let error = parse_request(nested).expect_err("duplicate nested key");
    assert!(error.to_string().contains("duplicate key"), "{error}");

    let nested_response = br#"{"status":"ok","events":[{"kind":"irq","id":1,"time_ns":0,"seq":0,"irq_id":"irq0","action":"pulse","action":"raise"}]}"#;
    let error = parse_status_response(nested_response).expect_err("duplicate event key");
    assert!(error.to_string().contains("duplicate key"), "{error}");
}

#[test]
fn protocol_string_and_array_limits_are_enforced() {
    let long_detail = "d".repeat(MAX_DETAIL_BYTES + 1);
    let request = ExternalSyncRequest {
        op: "sync".into(),
        time_ns: 0,
        event_results: vec![EventResult {
            event_id: 1,
            status: ResponseStatus::Ok,
            detail: Some(long_detail.clone()),
            data: None,
            old: None,
        }],
    };
    let error =
        parse_request(&encode_json(&request).expect("encode")).expect_err("oversized event detail");
    assert!(
        error.to_string().contains("event_results.detail"),
        "{error}"
    );

    let response = serde_json::json!({"status": "protocol_error", "detail": long_detail});
    let error = parse_status_response(&encode_json(&response).expect("encode"))
        .expect_err("oversized response detail");
    assert!(error.to_string().contains("response.detail"), "{error}");

    let hello_response = serde_json::json!({
        "status": "ok",
        "protocol_version": 1,
        "adapter_name": "a".repeat(MAX_ADAPTER_NAME_BYTES + 1),
        "adapter_version": "1.0",
    });
    let error = parse_hello_response(&encode_json(&hello_response).expect("encode"))
        .expect_err("oversized adapter_name");
    assert!(
        error.to_string().contains("hello response.adapter_name"),
        "{error}"
    );

    let irq_event = serde_json::json!({
        "status": "ok",
        "events": [{
            "kind": "irq",
            "id": 1,
            "time_ns": 0,
            "seq": 0,
            "irq_id": "i".repeat(MAX_IRQ_ID_BYTES + 1),
            "action": "pulse",
        }],
    });
    let error = parse_status_response(&encode_json(&irq_event).expect("encode"))
        .expect_err("oversized irq_id");
    assert!(error.to_string().contains("irq event.irq_id"), "{error}");

    let mut hello = hello_request();
    hello.capabilities = vec!["sync".into(); MAX_HELLO_CAPABILITIES + 1];
    let error =
        parse_request(&encode_json(&hello).expect("encode")).expect_err("too many capabilities");
    assert!(error.to_string().contains("hello.capabilities"), "{error}");

    let mut hello = hello_request();
    hello.windows = (0..=MAX_HELLO_WINDOWS as u32)
        .map(|id| WindowDesc {
            id,
            side: WindowSide::A,
            base: 0,
            size: 0,
            target_base: 0,
        })
        .collect();
    let error = parse_request(&encode_json(&hello).expect("encode")).expect_err("too many windows");
    assert!(error.to_string().contains("hello.windows"), "{error}");

    let mut hello = hello_request();
    hello.irqs = (0..=MAX_HELLO_IRQS)
        .map(|index| ExternalIrqDesc {
            id: format!("irq{index}"),
            line: 0,
            kind: IrqKind::Level,
        })
        .collect();
    let error = parse_request(&encode_json(&hello).expect("encode")).expect_err("too many irqs");
    assert!(error.to_string().contains("hello.irqs"), "{error}");

    let mut hello = hello_request();
    hello.irqs = vec![ExternalIrqDesc {
        id: "i".repeat(MAX_IRQ_ID_BYTES + 1),
        line: 0,
        kind: IrqKind::Level,
    }];
    let error =
        parse_request(&encode_json(&hello).expect("encode")).expect_err("oversized hello irq id");
    assert!(error.to_string().contains("hello.irqs[0].id"), "{error}");
}
