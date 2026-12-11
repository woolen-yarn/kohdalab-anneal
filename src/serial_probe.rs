//! Protocol-agnostic RS-232C diagnostics for bringing up a new controller
//! port (first use: the MILA-3000's OMRON ES100 front port through a
//! USB-serial adapter). It sends only the bytes the operator gives and
//! records everything that comes back; it knows no controller commands.

use std::fmt::Write as _;

/// Serial framing such as `8E2` or `7E2`: data bits, parity, stop bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub data_bits: u8,
    pub parity: char,
    pub stop_bits: u8,
}

impl Format {
    pub fn parse(text: &str) -> Result<Self, String> {
        let t: Vec<char> = text.trim().to_ascii_uppercase().chars().collect();
        let bad = || format!("format {text:?}: use data bits, parity N/E/O, stop bits, e.g. 8E2");
        if t.len() != 3 {
            return Err(bad());
        }
        let data_bits = t[0].to_digit(10).ok_or_else(bad)? as u8;
        let stop_bits = t[2].to_digit(10).ok_or_else(bad)? as u8;
        if !(5..=8).contains(&data_bits) || !matches!(t[1], 'N' | 'E' | 'O') {
            return Err(bad());
        }
        if !(1..=2).contains(&stop_bits) {
            return Err(bad());
        }
        Ok(Self {
            data_bits,
            parity: t[1],
            stop_bits,
        })
    }
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}{}", self.data_bits, self.parity, self.stop_bits)
    }
}

/// Turn a typed frame into bytes. Plain characters are sent as ASCII;
/// `<STX>`, `<ETX>`, `<CR>`, `<LF>`, `<ACK>`, `<NAK>`, `<ENQ>`, `<EOT>`
/// and `\xHH` give control bytes; `\\` and `\<` give a literal `\` or `<`.
pub fn parse_frame(text: &str) -> Result<Vec<u8>, String> {
    const NAMES: [(&str, u8); 8] = [
        ("STX", 0x02),
        ("ETX", 0x03),
        ("EOT", 0x04),
        ("ENQ", 0x05),
        ("ACK", 0x06),
        ("LF", 0x0A),
        ("CR", 0x0D),
        ("NAK", 0x15),
    ];
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            let end = rest
                .find('>')
                .ok_or_else(|| format!("unclosed <…> in {text:?}"))?;
            let name = rest[1..end].to_ascii_uppercase();
            let byte = NAMES
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, b)| *b)
                .ok_or_else(|| {
                    format!("unknown <{name}> (known: STX ETX EOT ENQ ACK LF CR NAK)")
                })?;
            out.push(byte);
            rest = &rest[end + 1..];
        } else if c == '\\' {
            let mut chars = rest[1..].chars();
            match chars.next() {
                Some('x') | Some('X') => {
                    let hex = rest
                        .get(2..4)
                        .ok_or_else(|| format!("\\x needs two hex digits in {text:?}"))?;
                    let b = u8::from_str_radix(hex, 16)
                        .map_err(|_| format!("bad hex \\x{hex} in {text:?}"))?;
                    out.push(b);
                    rest = &rest[4..];
                }
                Some(e @ ('\\' | '<')) => {
                    out.push(e as u8);
                    rest = &rest[2..];
                }
                Some('r') => {
                    out.push(0x0D);
                    rest = &rest[2..];
                }
                Some('n') => {
                    out.push(0x0A);
                    rest = &rest[2..];
                }
                _ => {
                    return Err(format!(
                        "unknown escape in {text:?} (use \\xHH, \\r, \\n, \\\\, \\<)"
                    ));
                }
            }
        } else {
            if !c.is_ascii() {
                return Err(format!("non-ASCII character {c:?} in {text:?}"));
            }
            out.push(c as u8);
            rest = &rest[1..];
        }
    }
    Ok(out)
}

/// XOR of the bytes after the first STX up to and including the first ETX
/// that follows it (the usual OMRON block check). None without STX…ETX.
pub fn xor_bcc(frame: &[u8]) -> Option<u8> {
    let stx = frame.iter().position(|&b| b == 0x02)?;
    let etx = stx + 1 + frame[stx + 1..].iter().position(|&b| b == 0x03)?;
    Some(frame[stx + 1..=etx].iter().fold(0, |a, b| a ^ b))
}

/// `02 30 31 03 | <STX>01<ETX>`: hex, then printable text with control
/// bytes named.
pub fn dump(bytes: &[u8]) -> String {
    let mut hex = String::new();
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            hex.push(' ');
        }
        let _ = write!(hex, "{b:02X}");
    }
    format!("{hex} | {}", readable(bytes))
}

fn readable(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in bytes {
        match b {
            0x02 => s.push_str("<STX>"),
            0x03 => s.push_str("<ETX>"),
            0x04 => s.push_str("<EOT>"),
            0x05 => s.push_str("<ENQ>"),
            0x06 => s.push_str("<ACK>"),
            0x0A => s.push_str("<LF>"),
            0x0D => s.push_str("<CR>"),
            0x15 => s.push_str("<NAK>"),
            0x20..=0x7E => s.push(b as char),
            _ => {
                let _ = write!(s, "\\x{b:02X}");
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        let f = Format::parse("8e2").unwrap();
        assert_eq!((f.data_bits, f.parity, f.stop_bits), (8, 'E', 2));
        assert_eq!(f.to_string(), "8E2");
        assert!(Format::parse("9N1").is_err());
        assert!(Format::parse("8X1").is_err());
        assert!(Format::parse("8N3").is_err());
    }

    #[test]
    fn frames_and_escapes() {
        assert_eq!(parse_frame("<STX>01<ETX>").unwrap(), b"\x0201\x03");
        assert_eq!(parse_frame("A\\x41\\r").unwrap(), b"AA\r");
        assert_eq!(parse_frame("\\<x>\\\\").unwrap(), b"<x>\\");
        assert!(parse_frame("<BAD>").is_err());
        assert!(parse_frame("<STX").is_err());
        assert!(parse_frame("\\xZZ").is_err());
    }

    #[test]
    fn bcc_covers_after_stx_through_etx() {
        let frame = parse_frame("<STX>01<ETX>").unwrap();
        assert_eq!(xor_bcc(&frame), Some(b'0' ^ b'1' ^ 0x03));
        assert_eq!(xor_bcc(b"no frame"), None);
    }

    #[test]
    fn dump_names_control_bytes() {
        assert_eq!(dump(b"\x02A\x03\xFF"), "02 41 03 FF | <STX>A<ETX>\\xFF");
    }
}
