//! Command-line access to the MILA-5000 controller (scripting and diagnostics).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand};
use kohdalab_anneal::client::Client;
use kohdalab_anneal::e5ar::{self, RunCommand, SafetyLimits};
use kohdalab_anneal::logger::{CsvLogger, HEADER};
use kohdalab_anneal::monitor;
use kohdalab_anneal::recipe_file;
use kohdalab_anneal::safety;
use kohdalab_anneal::sim::SimLink;
use kohdalab_anneal::transport::Link;
use time::{OffsetDateTime, UtcOffset};

#[derive(Parser)]
#[command(
    name = "kohdalab-anneal-cli",
    version,
    about = "MILA-5000 control and MILA-3000 serial diagnostics"
)]
struct Cli {
    /// Use the built-in simulator instead of the USB bridge.
    #[arg(long, global = true)]
    sim: bool,
    /// E5AR-T unit number.
    #[arg(long, global = true, default_value_t = 1)]
    node: u8,
    /// USB port of the bridge (as `usb` lists it, e.g. 3-2.1, or COM3 on
    /// Windows); needed when several furnaces are connected.
    #[arg(long, global = true)]
    port: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List MILA-5000 USB bridges and their drivers; opens nothing.
    Usb,
    /// Show model, configuration and current state.
    Info,
    /// Print live values as CSV (optionally also to a file).
    Read {
        #[arg(long, default_value_t = 1)]
        repeat: u64,
        #[arg(long, default_value_t = 1.0)]
        interval: f64,
        #[arg(long)]
        csv: Option<PathBuf>,
        /// Watch safety while reading: stop (Reset) a running program on an
        /// over-temperature alarm, an input error, PV above the program's
        /// highest SP + 30 or this SP limit + 20, or PV rising with output at
        /// 0 %. Also warns when heating does not respond.
        #[arg(long, value_name = "SP_LIMIT")]
        guard: Option<f64>,
        /// Stop once a program that was seen running is no longer running.
        #[arg(long)]
        until_idle: bool,
    },
    /// Read a program from the controller (prints JSON or saves a recipe file).
    Load {
        program: u8,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Write a recipe file into a program, then verify by reading it back.
    Write {
        program: u8,
        file: PathBuf,
        /// Highest SP the app will write.
        #[arg(long, default_value_t = 1000.0)]
        max_sp: f64,
        /// Required: confirms you intend to change the controller.
        #[arg(long)]
        yes: bool,
    },
    /// Select the program that Run starts (Reset only).
    Select {
        program: u8,
        #[arg(long)]
        yes: bool,
    },
    /// Run, reset, hold, release or advance the program.
    Control {
        /// comm-write-off turns communications writing off again (for example
        /// after an interrupted session left it on).
        #[arg(value_parser = ["run", "stop", "reset", "hold", "release", "advance", "comm-write-off"])]
        action: String,
        #[arg(long)]
        yes: bool,
    },
    /// RS-232C diagnostics for a new controller port (the MILA-3000 front
    /// port through a USB-serial adapter): list ports, check the adapter,
    /// send a typed frame and record the reply. Sends only what you type;
    /// it knows no controller commands. Give the port with --port.
    Serial {
        #[command(subcommand)]
        action: SerialAction,
    },
}

#[derive(Subcommand)]
enum SerialAction {
    /// List serial ports (USB adapters with vendor:product).
    List,
    /// Adapter check, nothing connected: short TXD and RXD (D-sub 9 pins 2
    /// and 3) and see the text come back.
    Loopback {
        #[command(flatten)]
        line: LineArgs,
    },
    /// Send one frame and record the reply, e.g. "<STX>…<ETX>" --bcc.
    /// <STX> <ETX> <CR> <LF> <ACK> <NAK> <ENQ> <EOT> and \xHH give control bytes.
    Send {
        frame: String,
        /// Append the XOR block check of the bytes after STX through ETX.
        #[arg(long)]
        bcc: bool,
        /// Seconds to wait for the reply.
        #[arg(long, default_value_t = 1.0)]
        wait: f64,
        /// Send the frame this many times (1 s apart).
        #[arg(long, default_value_t = 1)]
        repeat: u32,
        #[command(flatten)]
        line: LineArgs,
    },
    /// MILA-3000 (OMRON ES100) read-only queries: echo test, status,
    /// monitor (SP, PV, MV) or program progress. Builds only these frames
    /// (H072 command format); nothing here writes to the controller.
    Es100 {
        #[arg(value_parser = ["echo", "status", "monitor", "program"])]
        query: String,
        /// ES100 unit number (0–99).
        #[arg(long, default_value_t = 0)]
        unit: u8,
        #[arg(long, default_value_t = 1.0)]
        wait: f64,
        /// Ask this many times (1 s apart).
        #[arg(long, default_value_t = 1)]
        repeat: u32,
        #[command(flatten)]
        line: LineArgs,
    },
    /// Find the ES100's line settings: the echo test at each baud rate
    /// (9600, 19200, 4800, 2400, 1200), format (7E2, 8E2, 7O2, 8O2, 7N2,
    /// 8N2) and unit number. Read-only.
    Es100Scan {
        /// Unit numbers to try, comma separated.
        #[arg(long, default_value = "0,1")]
        units: String,
        /// Assert RTS and DTR.
        #[arg(long)]
        rts_dtr: bool,
        #[arg(long)]
        log: Option<PathBuf>,
    },
    /// Only listen, recording whatever arrives.
    Listen {
        #[arg(long, default_value_t = 10.0)]
        seconds: f64,
        #[command(flatten)]
        line: LineArgs,
    },
}

#[derive(clap::Args)]
struct LineArgs {
    #[arg(long, default_value_t = 9600)]
    baud: u32,
    /// Data bits, parity (N/E/O), stop bits.
    #[arg(long, default_value = "8E2")]
    format: String,
    /// Assert RTS and DTR (off by default; some cables need them).
    #[arg(long)]
    rts_dtr: bool,
    /// Also append every line to this file.
    #[arg(long)]
    log: Option<PathBuf>,
}

fn open(cli: &Cli) -> Result<Client, String> {
    let link: Box<dyn Link> = if cli.sim {
        Box::new(SimLink::new(1.0))
    } else {
        open_usb(cli.port.as_deref())?
    };
    Ok(Client::new(link, cli.node))
}

fn open_usb(port: Option<&str>) -> Result<Box<dyn Link>, String> {
    kohdalab_anneal::transport::open_rear_usb_at(port).map_err(|e| e.to_string())
}

fn require_yes(yes: bool, what: &str) -> Result<(), String> {
    if yes {
        Ok(())
    } else {
        Err(format!(
            "{what} changes the controller; add --yes to proceed"
        ))
    }
}

fn main() {
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let cli = Cli::parse();
    if let Err(e) = run(&cli, offset) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn list_usb() -> Result<(), String> {
    use kohdalab_anneal::transport::{WINDOWS_DRIVER_HINT, list_bridges, omron_com_ports};
    let com_ports = if cfg!(windows) {
        omron_com_ports()
    } else {
        Vec::new()
    };
    for port in &com_ports {
        println!("0590:001C  {port}  OMRON K3SC driver (virtual COM port)  ready");
    }
    let bridges = list_bridges().map_err(|e| e.to_string())?;
    for b in &bridges {
        let state = if b.driver_usable() {
            "ready".to_owned()
        } else if !com_ports.is_empty() {
            "used through the COM port".to_owned()
        } else {
            format!("not usable: {WINDOWS_DRIVER_HINT}")
        };
        println!(
            "0590:001C  port {}  ({})  {}  serial {}  driver {}  {state}",
            b.port,
            b.location,
            b.product.as_deref().unwrap_or("-"),
            b.serial.as_deref().unwrap_or("-"),
            b.driver.as_deref().unwrap_or("-"),
        );
    }
    if com_ports.is_empty() && bridges.is_empty() {
        if cfg!(windows) {
            println!(
                "no USB-RS485 bridge (0590:001C) found; check the cable and the furnace power. \
If Device Manager lists it without a driver: {WINDOWS_DRIVER_HINT}"
            );
        } else {
            println!(
                "no USB-RS485 bridge (0590:001C) found; check the cable and the furnace power"
            );
        }
    }
    Ok(())
}

fn run(cli: &Cli, offset: UtcOffset) -> Result<(), String> {
    if matches!(cli.command, Command::Usb) {
        return list_usb();
    }
    if let Command::Serial { action } = &cli.command {
        return serial_tool(action, cli.port.as_deref(), offset);
    }
    let mut c = open(cli)?;
    let info = e5ar::read_info(&mut c).map_err(|e| e.to_string())?;
    let now = || {
        OffsetDateTime::now_utc()
            .to_offset(offset)
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    };
    match &cli.command {
        Command::Usb | Command::Serial { .. } => {
            unreachable!("handled before opening the link")
        }
        Command::Info => {
            let s = monitor::poll(&mut c, &info, 0.0, now()).map_err(|e| e.to_string())?;
            println!("link       {}", c.describe());
            println!(
                "model      {} (version {:X})",
                info.model.trim(),
                info.version
            );
            println!(
                "input      type {} · {} · {} decimal(s)",
                info.input_type,
                info.unit_label(),
                info.decimals
            );
            println!(
                "programs   {} × {} segments · time {} · {}",
                info.program_count,
                info.segments_per_program,
                info.time_unit.label(),
                if info.rate_mode {
                    "rate of rise"
                } else {
                    "time"
                }
            );
            println!(
                "state      {} · program {:?} · segment {:?}",
                s.run_state, s.program, s.segment
            );
            println!("PV         {:?} {}", s.pv, info.unit_label());
            println!("SP         {:?} {}", s.sp, info.unit_label());
            println!("MV         {:?} %", s.mv);
            println!(
                "status     {:08X} · program status {:08X}",
                s.status, s.program_status
            );
            match e5ar::read_alarms(&mut c, &info) {
                Ok(alarms) => {
                    for (i, a) in alarms.iter().enumerate() {
                        println!(
                            "alarm {}    {} · {}{} · {}",
                            i + 1,
                            a.kind_label(),
                            a.condition(&info),
                            if a.is_over_temperature() {
                                " · over-temperature"
                            } else {
                                ""
                            },
                            if s.alarm(i + 1) { "ON" } else { "off" }
                        );
                    }
                }
                Err(e) => println!("alarms     could not read: {e}"),
            }
        }
        Command::Read {
            repeat,
            interval,
            csv,
            guard,
            until_idle,
        } => {
            let alarms = match guard {
                Some(limit) => {
                    let alarms = e5ar::read_alarms(&mut c, &info).ok();
                    eprintln!(
                        "guard: SP limit {limit} + {} margin; over-temperature alarm: {}",
                        safety::OVERSHOOT_MARGIN,
                        alarms
                            .and_then(|a| a.into_iter().find(e5ar::Alarm::is_over_temperature))
                            .map(|a| a.condition(&info))
                            .unwrap_or("none".into())
                    );
                    alarms
                }
                None => None,
            };
            let mut stall = safety::StallDetector::default();
            let mut peak = safety::PeakGuard::default();
            let mut runaway = safety::RunawayDetector::default();
            let mut runaway_on = false;
            let mut stalled = false;
            let mut seen_running = false;
            let mut logger = match csv {
                Some(p) => Some(CsvLogger::create(p).map_err(|e| format!("{}: {e}", p.display()))?),
                None => None,
            };
            println!("{HEADER}");
            let start = Instant::now();
            for i in 0..*repeat {
                if i > 0 {
                    std::thread::sleep(Duration::from_secs_f64(interval.max(0.2)));
                }
                let s = monitor::poll(&mut c, &info, start.elapsed().as_secs_f64(), now())
                    .map_err(|e| e.to_string())?;
                println!(
                    "{},{:.3},{},{},{},{},{},{},{},{},{}",
                    s.timestamp,
                    s.t,
                    s.pv.map(|v| v.to_string()).unwrap_or_default(),
                    s.sp.map(|v| v.to_string()).unwrap_or_default(),
                    s.mv.map(|v| v.to_string()).unwrap_or_default(),
                    s.program.unwrap_or_default(),
                    s.segment.unwrap_or_default(),
                    s.segment_remaining_s
                        .map(|v| v.to_string())
                        .unwrap_or_default(),
                    s.run_state.label(),
                    if s.simulated {
                        "simulation"
                    } else {
                        "controller"
                    },
                    s.alarms_text()
                );
                if let Some(l) = logger.as_mut() {
                    l.append(&s).map_err(|e| e.to_string())?;
                }
                if let Some(limit) = guard {
                    let warn = stall.push(&s);
                    if warn.is_some() != stalled {
                        eprintln!("{}", warn.as_deref().unwrap_or("heating responds again"));
                        stalled = warn.is_some();
                    }
                    let run_away = runaway.push(&s);
                    if run_away.is_some() != runaway_on {
                        eprintln!(
                            "{}",
                            run_away.as_deref().unwrap_or("runaway condition cleared")
                        );
                        runaway_on = run_away.is_some();
                    }
                    let reason = safety::trip_reason(&s, alarms.as_ref(), *limit)
                        .or(peak.push(&s))
                        .or(run_away.filter(|_| s.run_state.is_controlling()));
                    if let Some(reason) = reason {
                        eprintln!("AUTOMATIC STOP: {reason}");
                        e5ar::run_command(&mut c, RunCommand::Reset).map_err(|e| {
                            format!(
                                "automatic stop FAILED ({e}); stop the program on the front panel"
                            )
                        })?;
                        eprintln!("stop (Reset) sent");
                    }
                }
                if s.run_state.is_operating() {
                    seen_running = true;
                } else if *until_idle && seen_running {
                    eprintln!("program no longer running: {}", s.run_state.label());
                    break;
                }
            }
        }
        Command::Load { program, out } => {
            let recipe = e5ar::read_program(&mut c, &info, *program, &mut |d, t, m| {
                eprintln!("{m} ({d}/{t})")
            })
            .map_err(|e| e.to_string())?;
            match out {
                Some(path) => {
                    recipe_file::save(path, &recipe, info.unit_label())?;
                    eprintln!("saved {}", path.display());
                }
                None => println!("{}", serde_json::to_string_pretty(&recipe).unwrap()),
            }
        }
        Command::Write {
            program,
            file,
            max_sp,
            yes,
        } => {
            let recipe = recipe_file::load(file, info.unit_label())?;
            let limits = SafetyLimits {
                max_sp: *max_sp,
                ..SafetyLimits::default()
            };
            let issues = recipe.validate(&info, &limits);
            if !issues.is_empty() {
                let list: Vec<String> = issues.iter().map(|i| i.to_string()).collect();
                return Err(format!("recipe is not valid:\n  {}", list.join("\n  ")));
            }
            require_yes(*yes, "write")?;
            e5ar::write_program(&mut c, &info, *program, &recipe, &limits, &mut |d, t, m| {
                eprintln!("{m} ({d}/{t})")
            })
            .map_err(|e| e.to_string())?;
            eprintln!("program {program} written and verified");
        }
        Command::Select { program, yes } => {
            require_yes(*yes, "select")?;
            e5ar::select_program(&mut c, &info, *program).map_err(|e| e.to_string())?;
            eprintln!("program {program} selected");
        }
        Command::Control { action, yes } if action == "comm-write-off" => {
            require_yes(*yes, "Communications writing off")?;
            c.set_comm_write(false).map_err(|e| e.to_string())?;
            eprintln!("Communications writing off");
        }
        Command::Control { action, yes } => {
            let cmd = match action.as_str() {
                "run" => RunCommand::Run,
                "stop" | "reset" => RunCommand::Reset,
                "hold" => RunCommand::Hold,
                "release" => RunCommand::ReleaseHold,
                _ => RunCommand::Advance,
            };
            require_yes(*yes, cmd.label())?;
            e5ar::run_command(&mut c, cmd).map_err(|e| e.to_string())?;
            eprintln!("{} sent", cmd.label());
        }
    }
    Ok(())
}

/// Timestamped TX/RX lines to stdout and, with --log, to a file.
struct SerialLog {
    file: Option<std::fs::File>,
    offset: UtcOffset,
}

impl SerialLog {
    fn new(path: Option<&PathBuf>, offset: UtcOffset) -> Result<Self, String> {
        let file = match path {
            Some(p) => Some(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(p)
                    .map_err(|e| format!("{}: {e}", p.display()))?,
            ),
            None => None,
        };
        Ok(Self { file, offset })
    }

    fn line(&mut self, kind: &str, text: &str) {
        use std::io::Write;
        let now = OffsetDateTime::now_utc().to_offset(self.offset);
        let stamp = format!(
            "{:02}:{:02}:{:02}.{:03}",
            now.hour(),
            now.minute(),
            now.second(),
            now.millisecond()
        );
        let line = format!("{stamp} {kind} {text}");
        println!("{line}");
        if let Some(f) = self.file.as_mut() {
            let date = now.date();
            let _ = writeln!(f, "{date} {line}");
        }
    }
}

fn open_serial(
    port: Option<&str>,
    line: &LineArgs,
) -> Result<(Box<dyn serialport::SerialPort>, String), String> {
    use kohdalab_anneal::serial_probe::Format;
    use serialport::{DataBits, FlowControl, Parity, StopBits};
    let name = port.ok_or("give the serial port with --port (see `serial list`)")?;
    let f = Format::parse(&line.format)?;
    let data_bits = match f.data_bits {
        5 => DataBits::Five,
        6 => DataBits::Six,
        7 => DataBits::Seven,
        _ => DataBits::Eight,
    };
    let parity = match f.parity {
        'E' => Parity::Even,
        'O' => Parity::Odd,
        _ => Parity::None,
    };
    let stop_bits = if f.stop_bits == 2 {
        StopBits::Two
    } else {
        StopBits::One
    };
    let mut p = serialport::new(name, line.baud)
        .data_bits(data_bits)
        .parity(parity)
        .stop_bits(stop_bits)
        .flow_control(FlowControl::None)
        .timeout(Duration::from_millis(20))
        .open()
        .map_err(|e| {
            let hint = if cfg!(target_os = "linux") {
                " (permission denied: add the user to the dialout group, then log in again)"
            } else {
                ""
            };
            format!("{name}: {e}{hint}")
        })?;
    // Real adapters accept this; some virtual ports do not.
    if let Err(e) = p
        .write_request_to_send(line.rts_dtr)
        .and_then(|_| p.write_data_terminal_ready(line.rts_dtr))
    {
        eprintln!("warning: {name}: could not set RTS/DTR: {e}");
    }
    let desc = format!(
        "{name} {} {f} RTS/DTR {}",
        line.baud,
        if line.rts_dtr { "on" } else { "off" }
    );
    Ok((p, desc))
}

/// Read for up to `wait`, ending early 200 ms after the last byte.
fn read_reply(p: &mut dyn serialport::SerialPort, wait: Duration) -> Vec<u8> {
    let start = Instant::now();
    let mut last = None;
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    while start.elapsed() < wait {
        if last.is_some_and(|t: Instant| t.elapsed() > Duration::from_millis(200)) {
            break;
        }
        match p.read(&mut buf) {
            Ok(n) if n > 0 => {
                out.extend_from_slice(&buf[..n]);
                last = Some(Instant::now());
            }
            _ => {}
        }
    }
    out
}

fn serial_tool(action: &SerialAction, port: Option<&str>, offset: UtcOffset) -> Result<(), String> {
    use kohdalab_anneal::serial_probe::{dump, parse_frame, xor_bcc};
    use std::io::Write;
    match action {
        SerialAction::List => {
            let ports = serialport::available_ports().map_err(|e| e.to_string())?;
            for p in &ports {
                let kind = match &p.port_type {
                    serialport::SerialPortType::UsbPort(u) => format!(
                        "USB {:04X}:{:04X} {} {}",
                        u.vid,
                        u.pid,
                        u.manufacturer.as_deref().unwrap_or(""),
                        u.product.as_deref().unwrap_or("")
                    ),
                    serialport::SerialPortType::PciPort => "PCI".into(),
                    serialport::SerialPortType::BluetoothPort => "Bluetooth".into(),
                    serialport::SerialPortType::Unknown => String::new(),
                };
                println!("{}  {}", p.port_name, kind.trim());
            }
            if cfg!(target_os = "linux") {
                // Without udev the list can miss USB adapters; show the nodes.
                let mut nodes: Vec<String> = std::fs::read_dir("/dev")
                    .map(|d| {
                        d.filter_map(|e| e.ok())
                            .map(|e| e.file_name().to_string_lossy().into_owned())
                            .filter(|n| n.starts_with("ttyUSB") || n.starts_with("ttyACM"))
                            .map(|n| format!("/dev/{n}"))
                            .filter(|n| !ports.iter().any(|p| &p.port_name == n))
                            .collect()
                    })
                    .unwrap_or_default();
                nodes.sort();
                for n in nodes {
                    println!("{n}");
                }
            }
            if ports.is_empty() {
                println!("no serial ports found; plug in the USB-serial adapter");
            }
            Ok(())
        }
        SerialAction::Loopback { line } => {
            let (mut p, desc) = open_serial(port, line)?;
            let mut log = SerialLog::new(line.log.as_ref(), offset)?;
            log.line("--", &format!("loopback on {desc}"));
            let probe = b"KohdaLab loopback 0123456789\r";
            p.clear(serialport::ClearBuffer::All)
                .map_err(|e| e.to_string())?;
            p.write_all(probe).map_err(|e| e.to_string())?;
            p.flush().map_err(|e| e.to_string())?;
            log.line("TX", &dump(probe));
            let reply = read_reply(p.as_mut(), Duration::from_millis(800));
            log.line("RX", &dump(&reply));
            let verdict = if reply == probe {
                "OK: the adapter sends and receives at these settings"
            } else if reply.is_empty() {
                "NO ECHO: check the TXD-RXD short (pins 2 and 3) and the port"
            } else {
                "MISMATCH: bytes came back changed; check the settings and the adapter"
            };
            log.line("--", verdict);
            Ok(())
        }
        SerialAction::Send {
            frame,
            bcc,
            wait,
            repeat,
            line,
        } => {
            let mut bytes = parse_frame(frame)?;
            if *bcc {
                let b = xor_bcc(&bytes).ok_or("--bcc needs <STX> … <ETX> in the frame")?;
                bytes.push(b);
            }
            let (mut p, desc) = open_serial(port, line)?;
            let mut log = SerialLog::new(line.log.as_ref(), offset)?;
            log.line("--", &format!("send on {desc}"));
            for i in 0..(*repeat).max(1) {
                if i > 0 {
                    std::thread::sleep(Duration::from_secs(1));
                }
                p.clear(serialport::ClearBuffer::Input)
                    .map_err(|e| e.to_string())?;
                p.write_all(&bytes).map_err(|e| e.to_string())?;
                p.flush().map_err(|e| e.to_string())?;
                log.line("TX", &dump(&bytes));
                let reply = read_reply(p.as_mut(), Duration::from_secs_f64(wait.max(0.05)));
                if reply.is_empty() {
                    log.line("RX", "(nothing)");
                } else {
                    log.line("RX", &dump(&reply));
                }
            }
            Ok(())
        }
        SerialAction::Es100 {
            query,
            unit,
            wait,
            repeat,
            line,
        } => {
            use kohdalab_anneal::es100;
            let q = match query.as_str() {
                "echo" => es100::Query::Echo,
                "status" => es100::Query::Status,
                "monitor" => es100::Query::Monitor,
                _ => es100::Query::Program,
            };
            if *unit > 99 {
                return Err("unit number is 0–99".into());
            }
            let (mut p, desc) = open_serial(port, line)?;
            let mut log = SerialLog::new(line.log.as_ref(), offset)?;
            log.line(
                "--",
                &format!("ES100 {} unit {unit:02} on {desc}", q.name()),
            );
            let bytes = es100::frame(*unit, q);
            for i in 0..(*repeat).max(1) {
                if i > 0 {
                    std::thread::sleep(Duration::from_secs(1));
                }
                p.clear(serialport::ClearBuffer::Input)
                    .map_err(|e| e.to_string())?;
                p.write_all(&bytes).map_err(|e| e.to_string())?;
                p.flush().map_err(|e| e.to_string())?;
                log.line("TX", &dump(&bytes));
                let reply = read_reply(p.as_mut(), Duration::from_secs_f64(wait.max(0.05)));
                if reply.is_empty() {
                    log.line("RX", "(nothing)");
                    continue;
                }
                log.line("RX", &dump(&reply));
                log.line("==", &es100_verdict(q, &reply));
            }
            Ok(())
        }
        SerialAction::Es100Scan {
            units,
            rts_dtr,
            log,
        } => {
            use kohdalab_anneal::es100;
            let units: Vec<u8> = units
                .split(',')
                .map(|u| u.trim().parse::<u8>().ok().filter(|u| *u <= 99))
                .collect::<Option<_>>()
                .ok_or("--units: numbers 0–99, comma separated")?;
            let mut out = SerialLog::new(log.as_ref(), offset)?;
            let mut found = Vec::new();
            for baud in [9600u32, 19200, 4800, 2400, 1200] {
                for format in ["7E2", "8E2", "7O2", "8O2", "7N2", "8N2"] {
                    let line = LineArgs {
                        baud,
                        format: format.into(),
                        rts_dtr: *rts_dtr,
                        log: None,
                    };
                    let (mut p, desc) = open_serial(port, &line)?;
                    for &unit in &units {
                        let bytes = es100::frame(unit, es100::Query::Echo);
                        p.clear(serialport::ClearBuffer::All)
                            .map_err(|e| e.to_string())?;
                        p.write_all(&bytes).map_err(|e| e.to_string())?;
                        p.flush().map_err(|e| e.to_string())?;
                        let reply = read_reply(p.as_mut(), Duration::from_millis(700));
                        let result = if reply.is_empty() {
                            "(nothing)".to_string()
                        } else {
                            let verdict = es100_verdict(es100::Query::Echo, &reply);
                            if verdict.starts_with("OK") {
                                found.push(format!("{desc} unit {unit:02}"));
                            }
                            format!("{} → {verdict}", dump(&reply))
                        };
                        out.line("--", &format!("{desc} unit {unit:02}: {result}"));
                    }
                    drop(p);
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            if found.is_empty() {
                out.line("==", "no setting answered the echo test");
            } else {
                for f in &found {
                    out.line("==", &format!("answered: {f}"));
                }
            }
            Ok(())
        }
        SerialAction::Listen { seconds, line } => {
            let (mut p, desc) = open_serial(port, line)?;
            let mut log = SerialLog::new(line.log.as_ref(), offset)?;
            log.line("--", &format!("listen {seconds} s on {desc}"));
            let reply = read_reply(p.as_mut(), Duration::from_secs_f64(seconds.max(0.1)));
            if reply.is_empty() {
                log.line("RX", "(nothing)");
            } else {
                log.line("RX", &dump(&reply));
            }
            Ok(())
        }
    }
}

/// "OK: …" for a normal ES100 reply, otherwise what went wrong.
fn es100_verdict(q: kohdalab_anneal::es100::Query, reply: &[u8]) -> String {
    use kohdalab_anneal::es100::{describe, end_code_text, parse, response_code_text};
    match parse(reply) {
        Err(e) => format!("not an ES100 reply: {e}"),
        Ok(r) if r.end_code != "00" => format!(
            "unit {} end code {} ({})",
            r.unit,
            r.end_code,
            end_code_text(&r.end_code)
        ),
        Ok(r) if r.response_code != "0000" => format!(
            "unit {} response {} ({})",
            r.unit,
            r.response_code,
            response_code_text(&r.response_code)
        ),
        Ok(r) => format!("OK unit {}: {}", r.unit, describe(q, &r.data)),
    }
}
