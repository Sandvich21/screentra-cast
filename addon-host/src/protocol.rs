//! Wire protocol between the server and the add-on host helper (`screentra-addon-host`).
//!
//! Dependency-free apart from `serde_json`, and `#[path]`-included by BOTH the helper and the
//! server crate so the two sides cannot drift.
//!
//! Frame: `[u32 big-endian payload length][u8 kind][payload]`.
//! * kind 1 = one JSON object (≤ [`MAX_JSON_FRAME`]),
//! * kind 2 = raw bytes (the WASM module, ≤ [`MAX_BIN_FRAME`]), only ever sent right after a `load`.
//!
//! Messages are JSON objects with a `"type"`:
//!
//! helper → server
//! * `hello`   `{protocol, pid, sandbox{…}}` sent once, after the OS limits are applied
//! * `loaded`  `{ok:true}` | `{ok:false, code, message}`
//! * `host`    `{id, call, op:"fetch"|"publish", request}` — the provider asked the host for something;
//!             the helper blocks until the matching `host_result`
//! * `log`     `{level, msg}`
//! * `result`  `{id, ok:true, response, fuel_used, memory_bytes}` (memory_bytes: Phase 4, linear memory after the call) | `{id, ok:false, code, message, fuel_used}`
//!
//! server → helper
//! * `load`        `{limits{memory_bytes, fuel, max_fetches, max_publishes, response_bytes, stack_bytes}}` + BIN frame
//! * `call`        `{id, request}`
//! * `host_result` `{id, response}`
//! * `shutdown`
#![allow(dead_code)]

use serde_json::Value;
use std::io::{self, Read, Write};

pub const PROTOCOL_VERSION: u64 = 1;
pub const ABI_VERSION: i32 = 1;
/// Module name of every import a provider may use.
pub const HOST_MODULE: &str = "screentra_host_v1";
pub const KIND_JSON: u8 = 1;
pub const KIND_BIN: u8 = 2;
/// Phase 4: 8 MiB, so a host answer carrying a raw upstream body (≤ 4 MiB as base64) fits in one frame.
pub const MAX_JSON_FRAME: usize = 8 * 1024 * 1024;
pub const MAX_BIN_FRAME: usize = 8 * 1024 * 1024;
pub const HEADER_LEN: usize = 5;

#[derive(Debug)]
pub enum ProtocolError {
    Io(io::Error),
    /// The peer sent something that is not valid protocol.
    Malformed(&'static str),
}

impl From<io::Error> for ProtocolError {
    fn from(e: io::Error) -> Self {
        ProtocolError::Io(e)
    }
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtocolError::Io(e) => write!(f, "io: {e}"),
            ProtocolError::Malformed(m) => write!(f, "malformed frame: {m}"),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Frame {
    Json(Value),
    Bin(Vec<u8>),
}

pub fn max_len_for(kind: u8) -> Option<usize> {
    match kind {
        KIND_JSON => Some(MAX_JSON_FRAME),
        KIND_BIN => Some(MAX_BIN_FRAME),
        _ => None,
    }
}

pub fn encode_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(kind);
    out.extend_from_slice(payload);
    out
}

pub fn encode_json(value: &Value) -> Vec<u8> {
    encode_frame(KIND_JSON, &serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec()))
}

/// Validate a frame header; returns `(kind, payload_len)`.  Rejects unknown kinds and
/// oversized lengths *before* any payload is read or allocated.
pub fn parse_header(header: &[u8; HEADER_LEN]) -> Result<(u8, usize), ProtocolError> {
    let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    let kind = header[4];
    let max = max_len_for(kind).ok_or(ProtocolError::Malformed("unknown frame kind"))?;
    if len > max {
        return Err(ProtocolError::Malformed("frame too large"));
    }
    Ok((kind, len))
}

pub fn decode_payload(kind: u8, payload: Vec<u8>) -> Result<Frame, ProtocolError> {
    match kind {
        KIND_JSON => {
            let value: Value = serde_json::from_slice(&payload).map_err(|_| ProtocolError::Malformed("invalid JSON"))?;
            if !value.is_object() {
                return Err(ProtocolError::Malformed("JSON frame is not an object"));
            }
            Ok(Frame::Json(value))
        }
        KIND_BIN => Ok(Frame::Bin(payload)),
        _ => Err(ProtocolError::Malformed("unknown frame kind")),
    }
}

/// Blocking read of one frame.  `Ok(None)` = clean EOF between frames.
pub fn read_frame<R: Read>(r: &mut R) -> Result<Option<Frame>, ProtocolError> {
    let mut header = [0u8; HEADER_LEN];
    let mut got = 0;
    while got < HEADER_LEN {
        let n = r.read(&mut header[got..])?;
        if n == 0 {
            return if got == 0 { Ok(None) } else { Err(ProtocolError::Malformed("truncated header")) };
        }
        got += n;
    }
    let (kind, len) = parse_header(&header)?;
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            ProtocolError::Malformed("truncated payload")
        } else {
            ProtocolError::Io(e)
        }
    })?;
    decode_payload(kind, payload).map(Some)
}

pub fn write_json<W: Write>(w: &mut W, value: &Value) -> io::Result<()> {
    w.write_all(&encode_json(value))?;
    w.flush()
}

pub fn write_bin<W: Write>(w: &mut W, bytes: &[u8]) -> io::Result<()> {
    w.write_all(&encode_frame(KIND_BIN, bytes))?;
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_round_trip() {
        let mut buf = Vec::new();
        write_json(&mut buf, &json!({"type": "call", "id": 1})).unwrap();
        write_bin(&mut buf, &[0, 1, 2, 255]).unwrap();
        let mut r = &buf[..];
        assert_eq!(read_frame(&mut r).unwrap(), Some(Frame::Json(json!({"type": "call", "id": 1}))));
        assert_eq!(read_frame(&mut r).unwrap(), Some(Frame::Bin(vec![0, 1, 2, 255])));
        assert_eq!(read_frame(&mut r).unwrap(), None);
    }

    #[test]
    fn hostile_frames_are_rejected_before_allocation() {
        let huge = [0xff, 0xff, 0xff, 0xff, KIND_JSON];
        assert!(matches!(parse_header(&huge), Err(ProtocolError::Malformed(_))));
        let mut over_bin = ((MAX_BIN_FRAME + 1) as u32).to_be_bytes().to_vec();
        over_bin.push(KIND_BIN);
        assert!(parse_header(over_bin[..5].try_into().unwrap()).is_err());
        assert!(parse_header(&[0, 0, 0, 1, 9]).is_err(), "unknown kind");
        for bad in [&b"[1]"[..], b"7", b"not json", b"\"s\"", b"null"] {
            assert!(decode_payload(KIND_JSON, bad.to_vec()).is_err(), "{bad:?}");
        }
        // truncated header / payload
        assert!(read_frame(&mut &[0u8, 0][..]).is_err());
        assert!(read_frame(&mut &[0u8, 0, 0, 9, KIND_JSON, b'{'][..]).is_err());
    }
}
