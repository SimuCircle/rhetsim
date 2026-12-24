//! `RHEX` framed wire encoding (EXT-FR1).
//!
//! Frame header (16 bytes, big endian):
//! magic `RHEX`, version, frame type, flags, request id, payload length.

use rhetsim_core::error::{RhetError, RhetResult};

/// Frame magic bytes.
pub const MAGIC: [u8; 4] = *b"RHEX";
/// Supported protocol version.
pub const PROTOCOL_VERSION: u8 = 1;
/// Fixed frame header size.
pub const HEADER_LEN: usize = 16;
/// Maximum JSON payload size.
pub const MAX_FRAME_PAYLOAD: usize = 1024 * 1024;

/// Frame type discriminant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    /// RhetSim -> adapter request.
    Request,
    /// Adapter -> RhetSim response.
    Response,
}

impl FrameType {
    /// Wire code for the frame type.
    pub const fn code(self) -> u8 {
        match self {
            Self::Request => 1,
            Self::Response => 2,
        }
    }

    /// Decode a frame type from its wire code.
    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Request),
            2 => Some(Self::Response),
            _ => None,
        }
    }
}

/// Decoded 16-byte frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    /// Protocol version (must be [`PROTOCOL_VERSION`]).
    pub version: u8,
    /// Request or response.
    pub frame_type: FrameType,
    /// Reserved flags (must be 0).
    pub flags: u16,
    /// Monotonic request id echoed by the response.
    pub request_id: u32,
    /// JSON payload length in bytes.
    pub payload_len: u32,
}

impl FrameHeader {
    /// Encode the header into its 16-byte wire form.
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut bytes = [0u8; HEADER_LEN];
        bytes[0..4].copy_from_slice(&MAGIC);
        bytes[4] = self.version;
        bytes[5] = self.frame_type.code();
        bytes[6..8].copy_from_slice(&self.flags.to_be_bytes());
        bytes[8..12].copy_from_slice(&self.request_id.to_be_bytes());
        bytes[12..16].copy_from_slice(&self.payload_len.to_be_bytes());
        bytes
    }

    /// Decode and validate a 16-byte header.
    pub fn decode(bytes: &[u8]) -> RhetResult<Self> {
        if bytes.len() < HEADER_LEN {
            return Err(protocol_error("truncated frame header"));
        }
        if bytes[0..4] != MAGIC {
            return Err(protocol_error("invalid frame magic"));
        }
        let version = bytes[4];
        if version != PROTOCOL_VERSION {
            return Err(protocol_error(format!(
                "unsupported frame version {version} (expected {PROTOCOL_VERSION})"
            )));
        }
        let frame_type = FrameType::from_code(bytes[5])
            .ok_or_else(|| protocol_error(format!("invalid frame type {}", bytes[5])))?;
        let flags = u16::from_be_bytes([bytes[6], bytes[7]]);
        if flags != 0 {
            return Err(protocol_error(format!(
                "non-zero reserved frame flags {flags}"
            )));
        }
        let request_id = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let payload_len = u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        if payload_len as usize > MAX_FRAME_PAYLOAD {
            return Err(protocol_error(format!(
                "frame payload length {payload_len} exceeds limit {MAX_FRAME_PAYLOAD}"
            )));
        }
        Ok(Self {
            version,
            frame_type,
            flags,
            request_id,
            payload_len,
        })
    }
}

/// Complete decoded frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Decoded header.
    pub header: FrameHeader,
    /// JSON payload bytes.
    pub payload: Vec<u8>,
}

/// Encode one complete frame with the supported version and zero flags.
pub fn encode_frame(frame_type: FrameType, request_id: u32, payload: &[u8]) -> RhetResult<Vec<u8>> {
    let payload_len =
        u32::try_from(payload.len()).map_err(|_| protocol_error("frame payload too large"))?;
    if payload.len() > MAX_FRAME_PAYLOAD {
        return Err(protocol_error(format!(
            "frame payload length {} exceeds limit {MAX_FRAME_PAYLOAD}",
            payload.len()
        )));
    }
    let header = FrameHeader {
        version: PROTOCOL_VERSION,
        frame_type,
        flags: 0,
        request_id,
        payload_len,
    };
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&header.encode());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Decode one complete frame, rejecting trailing or truncated bytes.
pub fn decode_frame(bytes: &[u8]) -> RhetResult<Frame> {
    let header = decode_header(bytes)?;
    let expected = HEADER_LEN + header.payload_len as usize;
    if bytes.len() != expected {
        return Err(protocol_error(format!(
            "frame length {} does not match header payload length {}",
            bytes.len(),
            header.payload_len
        )));
    }
    Ok(Frame {
        header,
        payload: bytes[HEADER_LEN..].to_vec(),
    })
}

/// Decode and validate only the frame header from the start of `bytes`.
pub fn decode_header(bytes: &[u8]) -> RhetResult<FrameHeader> {
    FrameHeader::decode(bytes)
}

fn protocol_error(message: impl Into<String>) -> RhetError {
    RhetError::ProtocolError(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
