//! RHEX frame codec seam tests.

use rhetsim_core::error::RhetError;
use rhetsim_external::{
    decode_frame, decode_header, encode_frame, FrameType, HEADER_LEN, MAX_FRAME_PAYLOAD,
};

#[test]
fn frame_round_trip_is_big_endian_and_strict() {
    let frame = encode_frame(FrameType::Request, 7, br#"{"op":"hello"}"#).expect("encode");
    assert_eq!(&frame[0..4], b"RHEX");
    assert_eq!(frame[4], 1);
    assert_eq!(frame[5], 1);
    assert_eq!(&frame[6..8], &[0, 0]);
    assert_eq!(&frame[8..12], &[0, 0, 0, 7]);
    assert_eq!(&frame[12..16], &[0, 0, 0, 14]);
    let decoded = decode_frame(&frame).expect("decode");
    assert_eq!(decoded.header.frame_type, FrameType::Request);
    assert_eq!(decoded.header.request_id, 7);
    assert_eq!(decoded.payload, br#"{"op":"hello"}"#);
}

#[test]
fn rejects_bad_headers_before_allocating() {
    let mut frame = encode_frame(FrameType::Response, 1, b"{}").expect("encode");
    frame[0] = b'X';
    assert!(matches!(
        decode_frame(&frame),
        Err(RhetError::ProtocolError(_))
    ));

    let mut frame = encode_frame(FrameType::Response, 1, b"{}").expect("encode");
    frame[4] = 2;
    assert!(matches!(
        decode_frame(&frame),
        Err(RhetError::ProtocolError(_))
    ));

    let mut frame = encode_frame(FrameType::Response, 1, b"{}").expect("encode");
    frame[5] = 9;
    assert!(matches!(
        decode_frame(&frame),
        Err(RhetError::ProtocolError(_))
    ));

    let mut frame = encode_frame(FrameType::Response, 1, b"{}").expect("encode");
    frame[7] = 1;
    assert!(matches!(
        decode_frame(&frame),
        Err(RhetError::ProtocolError(_))
    ));

    let mut frame = encode_frame(FrameType::Response, 1, b"{}").expect("encode");
    let oversized = (MAX_FRAME_PAYLOAD as u32 + 1).to_be_bytes();
    frame[12..16].copy_from_slice(&oversized);
    assert!(matches!(
        decode_frame(&frame),
        Err(RhetError::ProtocolError(_))
    ));
}

#[test]
fn rejects_truncated_or_trailing_frames() {
    let frame = encode_frame(FrameType::Request, 1, b"{}").expect("encode");
    assert!(decode_frame(&frame[..HEADER_LEN]).is_err());
    let mut trailing = frame.clone();
    trailing.push(0);
    assert!(decode_frame(&trailing).is_err());
    let mut huge = Vec::new();
    huge.extend_from_slice(&frame[..8]);
    huge.extend_from_slice(&(MAX_FRAME_PAYLOAD as u32 + 1).to_be_bytes());
    assert!(decode_header(&huge).is_err());
    assert!(encode_frame(FrameType::Request, 1, &vec![0; MAX_FRAME_PAYLOAD + 1]).is_err());
}
