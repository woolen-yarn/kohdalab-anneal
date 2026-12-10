//! FINS-mini commands over CompoWay/F for a single controller node.

use std::fmt;
use std::time::Duration;

use crate::compoway::{self, Response};
use crate::transport::{Link, LinkError};

/// Elements per read request (keeps responses well under the 512-byte limit).
pub const MAX_READ_ELEMENTS: usize = 24;
/// Elements per write request. Five 4-byte values keep the request within one
/// 64-byte USB packet, which is the only size verified on the K3SC bridge.
pub const MAX_WRITE_ELEMENTS: usize = 5;

const TIMEOUT: Duration = Duration::from_millis(800);

#[derive(Debug)]
pub enum ClientError {
    Link(LinkError),
    EndCode(String),
    Response { command: String, code: String },
    Data(String),
    WriteLocked,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link(e) => write!(f, "{e}"),
            Self::EndCode(code) => {
                write!(f, "frame error {code} ({})", compoway::end_code_text(code))
            }
            Self::Response { command, code } => write!(
                f,
                "command {command} returned {code} ({})",
                compoway::response_code_text(code)
            ),
            Self::Data(detail) => write!(f, "unexpected response data: {detail}"),
            Self::WriteLocked => write!(f, "writing is not unlocked"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<LinkError> for ClientError {
    fn from(e: LinkError) -> Self {
        Self::Link(e)
    }
}

pub type Result<T> = std::result::Result<T, ClientError>;

/// A 4-byte variable area address, e.g. `Var::new(0xC0, 0x0000)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Var {
    pub area: u8,
    pub address: u16,
}

impl Var {
    pub const fn new(area: u8, address: u16) -> Self {
        Self { area, address }
    }
    pub fn offset(self, n: u16) -> Self {
        Self {
            area: self.area,
            address: self.address + n,
        }
    }
}

impl fmt::Display for Var {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02X}:{:04X}", self.area, self.address)
    }
}

/// Raw request/response trace for the log pane.
#[derive(Debug, Clone)]
pub struct Trace {
    pub request: String,
    pub response: String,
}

pub struct Client {
    link: Box<dyn Link>,
    pub node: u8,
    write_unlocked: bool,
    pub trace: Vec<Trace>,
}

fn printable(frame: &[u8]) -> String {
    frame
        .iter()
        .map(|&b| match b {
            0x02 => "<STX>".to_string(),
            0x03 => "<ETX>".to_string(),
            0x20..=0x7E => (b as char).to_string(),
            _ => format!("<{b:02X}>"),
        })
        .collect()
}

impl Client {
    pub fn new(link: Box<dyn Link>, node: u8) -> Self {
        Self {
            link,
            node,
            write_unlocked: false,
            trace: Vec::new(),
        }
    }

    pub fn describe(&self) -> String {
        self.link.describe()
    }

    pub fn is_simulated(&self) -> bool {
        self.link.is_simulated()
    }

    fn command(&mut self, pdu: &str) -> Result<Response> {
        let request = compoway::frame(self.node, pdu);
        let raw = self.link.transact(&request, TIMEOUT)?;
        let response = compoway::parse(&raw).map_err(LinkError::from)?;
        if self.trace.len() > 400 {
            self.trace.drain(..200);
        }
        self.trace.push(Trace {
            request: printable(&request),
            response: printable(&raw),
        });
        if response.node != self.node {
            return Err(ClientError::Data(format!(
                "reply from node {:02}",
                response.node
            )));
        }
        if response.end_code != "00" {
            return Err(ClientError::EndCode(response.end_code));
        }
        if response.response_code != "0000" {
            return Err(ClientError::Response {
                command: response.command,
                code: response.response_code,
            });
        }
        if response.command != pdu[..4] {
            return Err(ClientError::Data(format!(
                "echo {} for {}",
                response.command,
                &pdu[..4]
            )));
        }
        Ok(response)
    }

    /// Read `count` consecutive 4-byte values (signed).
    pub fn read(&mut self, start: Var, count: usize) -> Result<Vec<i32>> {
        let mut out = Vec::with_capacity(count);
        let mut done = 0;
        while done < count {
            let n = (count - done).min(MAX_READ_ELEMENTS);
            let var = start.offset(done as u16);
            let pdu = format!("0101{:02X}{:04X}00{:04X}", var.area, var.address, n);
            let data = self.command(&pdu)?.data;
            if data.len() != n * 8 {
                return Err(ClientError::Data(format!(
                    "{} chars for {n} values",
                    data.len()
                )));
            }
            for chunk in data.as_bytes().chunks(8) {
                let text = std::str::from_utf8(chunk).unwrap_or("");
                let value = u32::from_str_radix(text, 16)
                    .map_err(|_| ClientError::Data(format!("{text:?} is not hex")))?;
                out.push(value as i32);
            }
            done += n;
        }
        Ok(out)
    }

    pub fn read_one(&mut self, var: Var) -> Result<i32> {
        Ok(self.read(var, 1)?[0])
    }

    /// Model name (command 0503).
    pub fn read_model(&mut self) -> Result<String> {
        let data = self.command("0503")?.data;
        Ok(data.trim_end().to_string())
    }

    /// Controller status (command 0601): operating status byte and related status word.
    pub fn read_status(&mut self) -> Result<(u8, u32)> {
        let data = self.command("0601")?.data;
        if data.len() < 6 {
            return Err(ClientError::Data(format!("status {data:?}")));
        }
        let op =
            u8::from_str_radix(&data[0..2], 16).map_err(|_| ClientError::Data(data.clone()))?;
        let related =
            u32::from_str_radix(&data[2..], 16).map_err(|_| ClientError::Data(data.clone()))?;
        Ok((op, related))
    }

    pub fn write_unlocked(&self) -> bool {
        self.write_unlocked
    }

    /// Record that the controller already has communications writing on (for
    /// example left on by an interrupted session) without sending a command.
    pub fn sync_write_unlocked(&mut self, unlocked: bool) {
        self.write_unlocked = unlocked;
    }

    /// Operation command 3005 with instruction code and related information.
    pub fn operation(&mut self, code: u8, info: u8) -> Result<()> {
        if !self.write_unlocked && code != 0x00 {
            return Err(ClientError::WriteLocked);
        }
        self.command(&format!("3005{code:02X}{info:02X}"))?;
        Ok(())
    }

    /// Enable or disable writing over communications (operation code 00).
    pub fn set_comm_write(&mut self, enabled: bool) -> Result<()> {
        self.command(&format!("300500{:02X}", u8::from(enabled)))?;
        self.write_unlocked = enabled;
        Ok(())
    }

    /// Write consecutive 4-byte values.
    pub fn write(&mut self, start: Var, values: &[i32]) -> Result<()> {
        if !self.write_unlocked {
            return Err(ClientError::WriteLocked);
        }
        let mut done = 0;
        while done < values.len() {
            let n = (values.len() - done).min(MAX_WRITE_ELEMENTS);
            let var = start.offset(done as u16);
            let mut pdu = format!("0102{:02X}{:04X}00{:04X}", var.area, var.address, n);
            for value in &values[done..done + n] {
                pdu.push_str(&format!("{:08X}", *value as u32));
            }
            self.command(&pdu)?;
            done += n;
        }
        Ok(())
    }
}
