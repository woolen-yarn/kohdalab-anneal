//! CompoWay/F framing (OMRON H201, section 5).
//!
//! Frame: STX, node (2 digits), sub-address "00", SID "0", PDU, ETX, BCC.
//! BCC is the XOR of every byte after STX up to and including ETX.

use std::fmt;

pub const STX: u8 = 0x02;
pub const ETX: u8 = 0x03;

/// Largest frame this crate accepts from a controller.
pub const MAX_FRAME: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    Incomplete,
    BadStart,
    BadChecksum { expected: u8, received: u8 },
    Malformed(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete => write!(f, "incomplete CompoWay/F frame"),
            Self::BadStart => write!(f, "frame does not start with STX"),
            Self::BadChecksum { expected, received } => {
                write!(
                    f,
                    "BCC mismatch (expected {expected:02X}, received {received:02X})"
                )
            }
            Self::Malformed(detail) => write!(f, "malformed frame: {detail}"),
        }
    }
}

impl std::error::Error for FrameError {}

pub fn bcc(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |acc, byte| acc ^ byte)
}

/// Build a request frame for `node` carrying `pdu` (ASCII, e.g. "0101C000000000001").
pub fn frame(node: u8, pdu: &str) -> Vec<u8> {
    assert!(node <= 99, "CompoWay/F node must be 0-99");
    assert!(pdu.is_ascii(), "PDU must be ASCII");
    let mut out = Vec::with_capacity(pdu.len() + 8);
    out.push(STX);
    out.extend_from_slice(format!("{node:02}000").as_bytes());
    out.extend_from_slice(pdu.as_bytes());
    out.push(ETX);
    out.push(bcc(&out[1..]));
    out
}

/// Return the length of the first complete frame in `buffer` (which must start with STX).
pub fn complete_len(buffer: &[u8]) -> Option<usize> {
    if buffer.first() != Some(&STX) {
        return None;
    }
    let etx = buffer.iter().position(|&b| b == ETX)?;
    (buffer.len() > etx + 1).then_some(etx + 2)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub node: u8,
    /// Frame end code; "00" is normal completion.
    pub end_code: String,
    /// Echoed MRC+SRC, e.g. "0101".
    pub command: String,
    /// Response code; "0000" is normal completion.
    pub response_code: String,
    pub data: String,
}

impl Response {
    pub fn is_ok(&self) -> bool {
        self.end_code == "00" && self.response_code == "0000"
    }
}

pub fn parse(frame: &[u8]) -> Result<Response, FrameError> {
    if frame.first() != Some(&STX) {
        return Err(FrameError::BadStart);
    }
    let len = complete_len(frame).ok_or(FrameError::Incomplete)?;
    let expected = bcc(&frame[1..len - 1]);
    let received = frame[len - 1];
    if expected != received {
        return Err(FrameError::BadChecksum { expected, received });
    }
    let body = std::str::from_utf8(&frame[1..len - 2])
        .map_err(|_| FrameError::Malformed("non-ASCII body".into()))?;
    if body.len() < 6 || !body.is_ascii() {
        return Err(FrameError::Malformed(format!("short body {body:?}")));
    }
    let node = body[0..2]
        .parse::<u8>()
        .map_err(|_| FrameError::Malformed(format!("node {:?}", &body[0..2])))?;
    let end_code = body[4..6].to_string();
    // A non-normal end code carries no PDU.
    if end_code != "00" || body.len() < 14 {
        return Ok(Response {
            node,
            end_code,
            command: body.get(6..10).unwrap_or("").to_string(),
            response_code: body.get(10..14).unwrap_or("").to_string(),
            data: String::new(),
        });
    }
    Ok(Response {
        node,
        end_code,
        command: body[6..10].to_string(),
        response_code: body[10..14].to_string(),
        data: body[14..].to_string(),
    })
}

/// Meaning of a CompoWay/F frame end code (H201, Table 5-3).
pub fn end_code_text(code: &str) -> &'static str {
    match code {
        "00" => "normal completion",
        "0F" => "FINS command error",
        "10" => "parity error",
        "11" => "framing error",
        "12" => "overrun error",
        "13" => "BCC error",
        "14" => "format error",
        "16" => "sub-address error",
        "18" => "frame length error",
        _ => "unknown end code",
    }
}

/// Meaning of a FINS-mini response code.
pub fn response_code_text(code: &str) -> &'static str {
    match code {
        "0000" => "normal completion",
        "0401" => "unsupported command",
        "1001" => "command too long",
        "1002" => "command too short",
        "1101" => "area type error",
        "1103" => "start address out of range",
        "1104" => "end address out of range",
        "1003" => "element count/data mismatch",
        "110B" => "response too long",
        "1100" => "parameter error",
        "2203" => "operation error (writing not allowed in this state)",
        "3003" => "read-only data",
        _ => "controller error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_matches_known_pv_read() {
        // Request for C0:0000, one element, node 01.
        let f = frame(1, "0101C0000000000001");
        assert_eq!(&f[..1], &[STX]);
        assert_eq!(&f[1..f.len() - 2], b"010000101C0000000000001");
        assert_eq!(*f.last().unwrap(), bcc(&f[1..f.len() - 1]));
    }

    #[test]
    fn parse_roundtrip() {
        let mut raw = vec![STX];
        raw.extend_from_slice(b"0100000101000000000203");
        raw.push(ETX);
        raw.push(bcc(&raw[1..]));
        let r = parse(&raw).unwrap();
        assert!(r.is_ok());
        assert_eq!(r.node, 1);
        assert_eq!(r.command, "0101");
        assert_eq!(r.data, "00000203");
    }

    #[test]
    fn parse_rejects_bad_bcc() {
        let mut raw = frame(1, "0101");
        let n = raw.len();
        raw[n - 1] ^= 0xFF;
        assert!(matches!(parse(&raw), Err(FrameError::BadChecksum { .. })));
    }
}
