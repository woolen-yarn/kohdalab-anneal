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
    about = "MILA-5000 / E5AR-T command line"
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
    let mut c = open(cli)?;
    let info = e5ar::read_info(&mut c).map_err(|e| e.to_string())?;
    let now = || {
        OffsetDateTime::now_utc()
            .to_offset(offset)
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    };
    match &cli.command {
        Command::Usb => unreachable!("handled before opening the link"),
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
