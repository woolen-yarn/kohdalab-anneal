//! Byte transports that carry CompoWay/F frames to the controller.
//!
//! The MILA-5000 rear USB-B port is an OMRON K3SC-class USB-RS485 bridge
//! (VID 0590, PID 001C). It has no CDC/serial class driver on Linux, so we
//! drive it directly: interrupt OUT 0x06 carries request bytes; vendor
//! control-IN request 0x81 (wIndex 4) reports how many bytes are waiting;
//! interrupt IN 0x85 returns them. This sequence was recorded from the
//! OMRON driver under Windows and reproduced on Linux on 2026-12-10.

use std::fmt;
use std::time::{Duration, Instant};

use crate::compoway::{self, MAX_FRAME, STX};

pub const K3SC_VENDOR: u16 = 0x0590;
pub const K3SC_PRODUCT: u16 = 0x001C;

#[derive(Debug)]
pub enum LinkError {
    NotFound,
    Ambiguous(usize),
    Usb(String),
    Serial(String),
    Timeout,
    Frame(compoway::FrameError),
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "MILA-5000 USB bridge (0590:001C) not found"),
            Self::Ambiguous(n) => write!(
                f,
                "{n} USB bridges found; choose one by its USB port (see `kohdalab-anneal-cli usb`)"
            ),
            Self::Usb(e) => write!(f, "USB error: {e}"),
            Self::Serial(e) => write!(f, "serial port error: {e}"),
            Self::Timeout => write!(f, "controller did not answer in time"),
            Self::Frame(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for LinkError {}

impl From<compoway::FrameError> for LinkError {
    fn from(e: compoway::FrameError) -> Self {
        Self::Frame(e)
    }
}

/// A half-duplex request/response link.
pub trait Link: Send {
    /// Send one complete request frame and return one complete response frame.
    fn transact(&mut self, request: &[u8], timeout: Duration) -> Result<Vec<u8>, LinkError>;
    fn describe(&self) -> String;
    fn is_simulated(&self) -> bool {
        false
    }
}

/// Collect bytes from `next_chunk` until a complete frame (through BCC) arrives.
pub fn assemble_frame(
    mut next_chunk: impl FnMut() -> Result<Vec<u8>, LinkError>,
    timeout: Duration,
) -> Result<Vec<u8>, LinkError> {
    let deadline = Instant::now() + timeout;
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        buffer.extend(next_chunk()?);
        match buffer.iter().position(|&b| b == STX) {
            None => buffer.clear(),
            Some(start) => {
                buffer.drain(..start);
                if let Some(len) = compoway::complete_len(&buffer) {
                    buffer.truncate(len);
                    return Ok(buffer);
                }
                if buffer.len() > MAX_FRAME {
                    return Err(LinkError::Usb("response exceeds 512 bytes".into()));
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(LinkError::Timeout);
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

pub use k3sc::{BridgeInfo, K3scLink, list_bridges};
pub use serial::{SerialLink, omron_com_ports};

/// On Windows the bridge needs a driver: OMRON's (a virtual COM port) or WinUSB.
pub const WINDOWS_DRIVER_HINT: &str = "install the OMRON K3SC USB driver (k3scusb.inf, \
shipped with CX-One), or assign WinUSB to the USB-RS485 Converter (0590:001C); see README, Windows";

/// Open the MILA-5000 rear USB bridge.
///
/// On Windows a bridge bound to the OMRON K3SC driver appears as a virtual
/// COM port and is used through it; otherwise the bridge is driven directly
/// over USB (Linux and macOS need no driver, Windows needs WinUSB).
pub fn open_rear_usb() -> Result<Box<dyn Link>, LinkError> {
    open_rear_usb_at(None)
}

/// Open the bridge on one USB port (`port` as `kohdalab-anneal-cli usb`
/// prints it, e.g. `3-2.1`, or a COM port name on Windows). With `None` the
/// only bridge is opened; several bridges then need a port.
pub fn open_rear_usb_at(port: Option<&str>) -> Result<Box<dyn Link>, LinkError> {
    if cfg!(windows) {
        let ports = omron_com_ports();
        match (port, ports.len()) {
            (Some(p), _) if ports.iter().any(|c| c.eq_ignore_ascii_case(p)) => {
                return Ok(Box::new(SerialLink::open(p)?));
            }
            (Some(_), _) | (None, 0) => {}
            (None, 1) => return Ok(Box::new(SerialLink::open(&ports[0])?)),
            (None, n) => return Err(LinkError::Ambiguous(n)),
        }
    }
    Ok(Box::new(K3scLink::open_at(port)?))
}

mod serial {
    use super::*;
    use serialport::{DataBits, Parity, SerialPortType, StopBits};
    use std::io::{ErrorKind, Read, Write};

    /// E5AR-T communication settings on the MILA-5000 (9600 bit/s, 7E2).
    const BAUD: u32 = 9600;
    const READ_TIMEOUT: Duration = Duration::from_millis(50);

    /// The bridge through the OMRON K3SC virtual COM port driver.
    pub struct SerialLink {
        port: Box<dyn serialport::SerialPort>,
        label: String,
    }

    fn serial<E: fmt::Display>(e: E) -> LinkError {
        LinkError::Serial(e.to_string())
    }

    /// COM ports provided by the OMRON driver for a 0590:001C bridge.
    pub fn omron_com_ports() -> Vec<String> {
        let mut ports: Vec<String> = serialport::available_ports()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| {
                matches!(&p.port_type, SerialPortType::UsbPort(u)
                    if u.vid == K3SC_VENDOR && u.pid == K3SC_PRODUCT)
            })
            .map(|p| p.port_name)
            .collect();
        ports.sort();
        ports.dedup();
        ports
    }

    impl SerialLink {
        pub fn open(name: &str) -> Result<Self, LinkError> {
            let port = serialport::new(name, BAUD)
                .data_bits(DataBits::Seven)
                .parity(Parity::Even)
                .stop_bits(StopBits::Two)
                .flow_control(serialport::FlowControl::None)
                .timeout(READ_TIMEOUT)
                .open()
                .map_err(|e| LinkError::Serial(format!("{name}: {e}")))?;
            Ok(Self {
                port,
                label: format!("{name} · OMRON K3SC driver · 9600 7E2"),
            })
        }

        fn read_chunk(&mut self) -> Result<Vec<u8>, LinkError> {
            let mut buf = [0u8; 256];
            match self.port.read(&mut buf) {
                Ok(n) => Ok(buf[..n].to_vec()),
                Err(e) if e.kind() == ErrorKind::TimedOut => Ok(Vec::new()),
                Err(e) => Err(serial(e)),
            }
        }
    }

    impl Link for SerialLink {
        fn transact(&mut self, request: &[u8], timeout: Duration) -> Result<Vec<u8>, LinkError> {
            self.port
                .clear(serialport::ClearBuffer::Input)
                .map_err(serial)?;
            self.port.write_all(request).map_err(serial)?;
            self.port.flush().map_err(serial)?;
            assemble_frame(|| self.read_chunk(), timeout)
        }

        fn describe(&self) -> String {
            self.label.clone()
        }
    }
}

mod k3sc {
    use super::*;
    use nusb::MaybeFuture;
    use nusb::transfer::{ControlIn, ControlType, In, Interrupt, Out, Recipient};

    const EP_OUT: u8 = 0x06;
    const EP_IN: u8 = 0x85;
    const REQ_RECEIVE_COUNT: u8 = 0x81;
    const REQ_IDENTIFY: u8 = 0x82;
    const RECEIVE_COUNT_INDEX: u16 = 4;
    const USB_TIMEOUT: Duration = Duration::from_millis(250);

    pub struct K3scLink {
        // Unused on Windows, where control transfers use the interface.
        #[cfg_attr(windows, allow(dead_code))]
        device: nusb::Device,
        out_ep: nusb::Endpoint<Interrupt, Out>,
        in_ep: nusb::Endpoint<Interrupt, In>,
        _interface: nusb::Interface,
        label: String,
    }

    fn usb<E: fmt::Display>(e: E) -> LinkError {
        LinkError::Usb(e.to_string())
    }

    /// A MILA-5000 bridge seen on the bus, for diagnostics (`kohdalab-anneal-cli usb`).
    #[derive(Debug, Clone)]
    pub struct BridgeInfo {
        /// Physical USB port, stable across replugging: `bus-port.port…`.
        pub port: String,
        pub location: String,
        pub product: Option<String>,
        pub serial: Option<String>,
        /// The driver bound to the whole device (Windows only).
        pub driver: Option<String>,
    }

    impl BridgeInfo {
        fn from(info: &nusb::DeviceInfo) -> Self {
            #[cfg(windows)]
            let driver = info.driver().map(str::to_owned);
            #[cfg(not(windows))]
            let driver = None;
            let chain: Vec<String> = info.port_chain().iter().map(u8::to_string).collect();
            Self {
                port: format!("{}-{}", info.bus_id(), chain.join(".")),
                location: format!("bus {} addr {:03}", info.bus_id(), info.device_address()),
                product: info.product_string().map(str::to_owned),
                serial: info.serial_number().map(str::to_owned),
                driver,
            }
        }

        /// Whether nusb can open the device with this driver.
        pub fn driver_usable(&self) -> bool {
            !cfg!(windows)
                || self
                    .driver
                    .as_deref()
                    .is_some_and(|d| d.eq_ignore_ascii_case("winusb"))
        }
    }

    /// Every connected 0590:001C bridge.
    pub fn list_bridges() -> Result<Vec<BridgeInfo>, LinkError> {
        Ok(nusb::list_devices()
            .wait()
            .map_err(usb)?
            .filter(|d| d.vendor_id() == K3SC_VENDOR && d.product_id() == K3SC_PRODUCT)
            .map(|d| BridgeInfo::from(&d))
            .collect())
    }

    impl K3scLink {
        pub fn open() -> Result<Self, LinkError> {
            Self::open_at(None)
        }

        /// Open the bridge on `port` (see [`BridgeInfo::port`]), or the only one.
        pub fn open_at(port: Option<&str>) -> Result<Self, LinkError> {
            let found: Vec<_> = nusb::list_devices()
                .wait()
                .map_err(usb)?
                .filter(|d| d.vendor_id() == K3SC_VENDOR && d.product_id() == K3SC_PRODUCT)
                .filter(|d| port.is_none_or(|p| BridgeInfo::from(d).port == p))
                .collect();
            let info = match (found.len(), port) {
                (0, Some(p)) => {
                    return Err(LinkError::Usb(format!("no bridge on USB port {p}")));
                }
                (0, None) => return Err(LinkError::NotFound),
                (1, _) => &found[0],
                (n, _) => return Err(LinkError::Ambiguous(n)),
            };
            let bridge = BridgeInfo::from(info);
            if !bridge.driver_usable() {
                return Err(LinkError::Usb(format!(
                    "the bridge uses the {} driver; {WINDOWS_DRIVER_HINT}",
                    bridge.driver.as_deref().unwrap_or("(no)")
                )));
            }
            let label = format!(
                "USB port {} · {}",
                bridge.port,
                bridge.product.as_deref().unwrap_or("USB-RS485 Converter")
            );
            let windows_hint = |e: nusb::Error| {
                if cfg!(windows) {
                    LinkError::Usb(format!("{e}; {WINDOWS_DRIVER_HINT}"))
                } else {
                    usb(e)
                }
            };
            let device = info.open().wait().map_err(|e| {
                if e.kind() == nusb::ErrorKind::PermissionDenied && cfg!(target_os = "linux") {
                    LinkError::Usb(
                        "permission denied; install packaging/99-kohdalab-anneal.rules".into(),
                    )
                } else {
                    windows_hint(e)
                }
            })?;
            let interface = device
                .detach_and_claim_interface(0)
                .wait()
                .map_err(windows_hint)?;
            let out_ep = interface.endpoint::<Interrupt, Out>(EP_OUT).map_err(usb)?;
            let in_ep = interface.endpoint::<Interrupt, In>(EP_IN).map_err(usb)?;
            let mut link = Self {
                device,
                out_ep,
                in_ep,
                _interface: interface,
                label,
            };
            let identity = link.control(REQ_IDENTIFY, 0)?;
            if identity.len() != 4 {
                return Err(LinkError::Usb("bridge identification failed".into()));
            }
            link.drain();
            Ok(link)
        }

        fn control(&self, request: u8, index: u16) -> Result<Vec<u8>, LinkError> {
            let setup = ControlIn {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request,
                value: 0,
                index,
                length: 4,
            };
            // WinUSB has no device-level handle: control transfers go through
            // the claimed interface. Linux and macOS keep the tested device path.
            #[cfg(windows)]
            let reply = self._interface.control_in(setup, USB_TIMEOUT).wait();
            #[cfg(not(windows))]
            let reply = self.device.control_in(setup, USB_TIMEOUT).wait();
            reply.map_err(usb)
        }

        fn read_chunk(&mut self) -> Result<Vec<u8>, LinkError> {
            let count = self.control(REQ_RECEIVE_COUNT, RECEIVE_COUNT_INDEX)?;
            if count.len() != 4 {
                return Err(LinkError::Usb("short receive-count reply".into()));
            }
            if u32::from_le_bytes([count[0], count[1], count[2], count[3]]) == 0 {
                return Ok(Vec::new());
            }
            let buf = self.in_ep.allocate(64);
            let done = self.in_ep.transfer_blocking(buf, USB_TIMEOUT);
            done.status.map_err(usb)?;
            Ok(done.buffer[..done.actual_len].to_vec())
        }

        /// Discard input left over at open. Stops early once two polls in a
        /// row find nothing, and never takes longer than 100 ms.
        fn drain(&mut self) {
            let until = Instant::now() + Duration::from_millis(100);
            let mut empty = 0;
            while Instant::now() < until && empty < 2 {
                match self.read_chunk() {
                    Ok(chunk) if chunk.is_empty() => empty += 1,
                    Ok(_) => empty = 0,
                    Err(_) => break,
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        }

        /// Before a request, throw away a late reply to an earlier request that
        /// timed out, so it cannot be taken as this request's answer. Bounded:
        /// at most `STALE_READS` chunks (a frame is far shorter).
        fn discard_stale(&mut self) -> Result<usize, LinkError> {
            const STALE_READS: usize = 8;
            let mut discarded = 0;
            for _ in 0..STALE_READS {
                let chunk = self.read_chunk()?;
                if chunk.is_empty() {
                    break;
                }
                discarded += chunk.len();
            }
            Ok(discarded)
        }
    }

    impl Link for K3scLink {
        fn transact(&mut self, request: &[u8], timeout: Duration) -> Result<Vec<u8>, LinkError> {
            self.discard_stale()?;
            std::thread::sleep(Duration::from_millis(5));
            let mut buf = self.out_ep.allocate(request.len());
            buf.extend_from_slice(request);
            let done = self.out_ep.transfer_blocking(buf, USB_TIMEOUT);
            done.status.map_err(usb)?;
            if done.actual_len != request.len() {
                return Err(LinkError::Usb("incomplete USB send".into()));
            }
            assemble_frame(|| self.read_chunk(), timeout)
        }

        fn describe(&self) -> String {
            self.label.clone()
        }
    }
}
