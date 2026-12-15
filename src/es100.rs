//! OMRON ES100 serial frames, read-only subset (MILA-3000 controller).
//!
//! From the ES100 Communications Guide (H072-E1-02), section 1-1 to 1-5:
//! command `@` + unit no. (2 decimal digits) + `FB0` + command + FCS +
//! `*` CR; response `@` + unit + `FB` + end code (2) + MRC SRC + response
//! code (4) + data + FCS + `*` CR. FCS: XOR of every character from `@`
//! through the last data character, as two upper-case hex digits. All text
//! is ASCII. Only reads and the echo-back test are built here: nothing in
//! this module can change the controller.

/// The read-only commands this module builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Query {
    /// 08 01: echo back the data (communication check; harmless).
    Echo,
    /// 06 01: run/reset and local status.
    Status,
    /// 01 01, type CB (control monitor data), 0000–0002: SP, PV, MV.
    Monitor,
    /// 01 01, type C9 (program data), 0000–000B: pattern, step, times.
    Program,
}

/// The MILA-3000 front port accepted this hex payload but rejected
/// "KOHDALAB" with end code 14. H072 also requires an even length.
pub const ECHO_DATA: &str = "1234ABCD";

impl Query {
    pub fn command(self) -> String {
        match self {
            Query::Echo => format!("0801{ECHO_DATA}"),
            Query::Status => "06010000".into(),
            // MRC SRC, variable type, start address, "00", element count.
            Query::Monitor => "0101CB0000000003".into(),
            Query::Program => "0101C9000000000C".into(),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Query::Echo => "echo",
            Query::Status => "status",
            Query::Monitor => "monitor",
            Query::Program => "program",
        }
    }
}

pub fn fcs(text: &str) -> String {
    format!("{:02X}", text.bytes().fold(0u8, |a, b| a ^ b))
}

/// The full command frame for `unit` (0–99).
pub fn frame(unit: u8, query: Query) -> Vec<u8> {
    let body = format!("@{unit:02}FB0{}", query.command());
    format!("{body}{}*\r", fcs(&body)).into_bytes()
}

/// A parsed response.
#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    pub unit: String,
    /// Communication end code: 00 normal; 10 parity, 11 framing, 12
    /// overrun, 13 FCS, 14 format error, 16 no such instruction.
    pub end_code: String,
    /// MRC SRC echoed (empty on an abnormal end).
    pub command: String,
    /// ES100 response code: 0000 normal end, 0401 undefined command …
    pub response_code: String,
    pub data: String,
}

pub fn end_code_text(code: &str) -> &'static str {
    match code {
        "00" => "normal end",
        "10" => "parity error",
        "11" => "framing error",
        "12" => "overrun error",
        "13" => "FCS error",
        "14" => "format error",
        "16" => "no such instruction",
        _ => "unknown end code",
    }
}

pub fn response_code_text(code: &str) -> &'static str {
    match code {
        "0000" => "normal end",
        "0401" => "undefined command",
        "1001" | "1002" => "command length error",
        "1004" => "format mismatch",
        "1101" => "no such type",
        "1103" => "start address out of range",
        "1104" => "address range overflow",
        "110B" => "response too long",
        "2005" => "program number error",
        _ => "see H072 section 1-4",
    }
}

/// Parse one response frame (trailing `*` CR optional). Checks the FCS.
pub fn parse(bytes: &[u8]) -> Result<Reply, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "reply is not ASCII".to_string())?;
    let text = text.trim_end_matches(['\r', '\n']);
    let text = text.strip_suffix('*').unwrap_or(text);
    let start = text.find('@').ok_or("no @ in the reply")?;
    let text = &text[start..];
    if text.len() < 9 || !text.is_char_boundary(text.len() - 2) {
        return Err("reply too short".into());
    }
    let (body, check) = text.split_at(text.len() - 2);
    if fcs(body) != check.to_ascii_uppercase() {
        return Err(format!("FCS mismatch: got {check}, expected {}", fcs(body)));
    }
    if &body[3..5] != "FB" {
        return Err("no FB header".into());
    }
    let unit = body[1..3].to_string();
    let end_code = body[5..7].to_string();
    let rest = &body[7..];
    let (command, response_code, data) = if rest.len() >= 8 {
        (
            rest[..4].to_string(),
            rest[4..8].to_string(),
            rest[8..].to_string(),
        )
    } else {
        (String::new(), String::new(), rest.to_string())
    };
    Ok(Reply {
        unit,
        end_code,
        command,
        response_code,
        data,
    })
}

/// One 8-character numeric value: sign (`0` +, `F` −) and seven digits,
/// 10^3 … 10^-3. The guide gives the range −1999.000 to 9999.000.
pub fn numeric(field: &str) -> Option<f64> {
    if field.len() != 8 {
        return None;
    }
    let sign = match &field[..1] {
        "0" => 1.0,
        "F" | "f" => -1.0,
        _ => return None,
    };
    let digits: u64 = field[1..].parse().ok()?;
    Some(sign * digits as f64 / 1000.0)
}

/// Human-readable data for a normal reply to `query`.
pub fn describe(query: Query, data: &str) -> String {
    let values = |names: &[&str]| -> String {
        names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let field = data.get(i * 8..i * 8 + 8).unwrap_or("");
                match numeric(field) {
                    Some(v) => format!("{name} {v}"),
                    None => format!("{name} ?{field}"),
                }
            })
            .collect::<Vec<_>>()
            .join(" · ")
    };
    match query {
        Query::Echo if data == ECHO_DATA => "echo matches".into(),
        Query::Echo => format!("echo differs: {data}"),
        Query::Monitor => values(&["SP", "PV", "MV %"]),
        Query::Program => values(&[
            "pattern",
            "step",
            "PID set",
            "step elapsed",
            "step left",
            "pattern elapsed",
            "pattern at run",
            "repeats",
            "pattern total",
            "step %",
            "pattern %",
            "wait elapsed",
        ]),
        Query::Status => {
            let control = match data.get(..2) {
                Some("00") => "Reset (stop)",
                Some("01") => "Run",
                _ => "?",
            };
            let field = |i: usize| data.get(2 + i * 2..4 + i * 2).unwrap_or("?");
            format!(
                "control {control} · hold {} · manual {} · SP mode {} · setting mode {} · pattern {} · AT {} · PID set {} · wait {} · operating mode {}",
                field(0),
                field(1),
                field(2),
                field(3),
                field(4),
                field(5),
                field(6),
                field(7),
                field(8)
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_examples_check() {
        // H072 1-5 examples: read PV (type CA) and its response.
        assert_eq!(fcs("@00FB000101000000032457"), "43");
        assert_eq!(fcs("@00FB0030050000"), "42");
        let r = parse(b"@00FB000101000000032457 43*\r".as_slice()).err();
        assert!(r.is_some(), "a space breaks the FCS");
        let r = parse(b"@00FB00010100000003245743*\r").unwrap();
        assert_eq!(r.end_code, "00");
        assert_eq!(r.command, "0101");
        assert_eq!(r.response_code, "0000");
        assert_eq!(numeric(&r.data), Some(32.457));
    }

    #[test]
    fn mila_3000_front_port_echo() {
        assert_eq!(frame(0, Query::Echo), b"@00FB008011234ABCD7D*\r");
        let reply = parse(b"@00FB00080100001234ABCD4D*\r").unwrap();
        assert_eq!(reply.end_code, "00");
        assert_eq!(reply.command, "0801");
        assert_eq!(reply.response_code, "0000");
        assert_eq!(reply.data, ECHO_DATA);
    }

    #[test]
    fn frames_are_read_only_and_well_formed() {
        for q in [Query::Echo, Query::Status, Query::Monitor, Query::Program] {
            let f = String::from_utf8(frame(1, q)).unwrap();
            assert!(f.starts_with("@01FB0"));
            assert!(f.ends_with("*\r"));
            let cmd = q.command();
            // Reads and echo only: MRC 01/SRC 01, 06 01, 08 01.
            assert!(["0101", "0601", "0801"].contains(&&cmd[..4]), "{cmd}");
            // The guide rejects odd command lengths.
            assert_eq!(cmd.len() % 2, 0);
            let body = &f[..f.len() - 4];
            assert_eq!(&f[f.len() - 4..f.len() - 2], fcs(body));
        }
    }

    #[test]
    fn abnormal_end_and_numbers() {
        let body = "@00FB13";
        let r = parse(format!("{body}{}*\r", fcs(body)).as_bytes()).unwrap();
        assert_eq!(r.end_code, "13");
        assert_eq!(end_code_text(&r.end_code), "FCS error");
        assert_eq!(numeric("F0012500"), Some(-12.5));
        assert_eq!(numeric("0001"), None);
        assert!(parse(b"@00FB0001XX*").is_err());
    }

    #[test]
    fn describes_monitor_and_status() {
        assert_eq!(
            describe(Query::Monitor, "000250000002450000050000"),
            "SP 25 · PV 24.5 · MV % 50"
        );
        assert!(describe(Query::Status, "01000000000300000000").starts_with("control Run"));
        assert_eq!(describe(Query::Echo, ECHO_DATA), "echo matches");
    }
}
