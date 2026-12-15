//! Device worker thread. It alone owns the link; the GUI and CLI talk to it
//! through requests and events, so a slow USB call never blocks the UI.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use time::{OffsetDateTime, UtcOffset};

use crate::client::Client;
use crate::e5ar::{self, Alarm, ControllerInfo, Recipe, RunCommand, SafetyLimits};
use crate::logger::CsvLogger;
use crate::monitor::{self, Snapshot};
use crate::safety::{self, PeakGuard, RunawayDetector, StallDetector};
use crate::sim::SimLink;
use crate::transport::Link;

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Es100 {
        port: String,
        simulation: Option<f64>,
    },
    /// Rear USB bridge; `port` picks one when several are connected.
    Usb {
        port: Option<String>,
    },
    Simulation {
        speed: f64,
    },
}

#[derive(Debug, Clone)]
pub enum Request {
    Connect {
        source: Source,
        node: u8,
    },
    Disconnect,
    SetInterval(Duration),
    StartLog(PathBuf),
    StopLog,
    ReadProgram(u8),
    WriteProgram {
        create: bool,
        number: u8,
        recipe: Recipe,
        limits: SafetyLimits,
        /// Select the program for Run after a verified write (never after a failure).
        select_after: bool,
    },
    SelectProgram(u8),
    /// Automatic Reset on over-temperature alarm, input error or PV far above
    /// `sp_limit` (see `safety::trip_reason`).
    SetGuard {
        auto_reset: bool,
        sp_limit: f64,
    },
    Run(RunCommand),
    RunReviewed {
        number: u8,
        recipe: Recipe,
        limit: f64,
        require_log: bool,
    },
    /// Handle the inner request, then emit `Event::Done` with this tag and
    /// the first error reported while handling it (GUI control API jobs).
    Tagged(u64, Box<Request>),
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub enum Event {
    Directory {
        programs: Vec<(u8, u8)>,
        selected: u8,
    },
    VerificationLost,
    Connected {
        usb_port: Option<String>,
        label: String,
        info: ControllerInfo,
        simulated: bool,
        /// Alarm 1–4 settings; None if they could not be read.
        alarms: Option<[Alarm; 4]>,
        /// Automatic reconnection after lost contact (history continues).
        reconnected: bool,
    },
    /// Heating with output at 0 % started (Some) or ended (None).
    Runaway(Option<String>),
    /// Contact was lost and the worker is reconnecting (Some), or stopped
    /// trying (None).
    Reconnecting(Option<String>),
    /// The worker stopped the program (Reset) by itself; the reason is included.
    Tripped(String),
    /// Heating-not-responding warning started (Some) or cleared (None).
    Stall(Option<String>),
    Disconnected {
        reason: Option<String>,
    },
    Sample(Snapshot),
    Busy(Option<String>),
    Progress {
        done: usize,
        total: usize,
        message: String,
    },
    ProgramRead {
        number: u8,
        recipe: Recipe,
    },
    ProgramWritten {
        number: u8,
        recipe: Recipe,
    },
    LogStarted(PathBuf),
    LogStopped {
        path: PathBuf,
        rows: u64,
        error: Option<String>,
    },
    Message(Level, String),
    /// A `Request::Tagged` finished; `error` is None on success.
    Done {
        tag: u64,
        error: Option<String>,
    },
}

pub struct WorkerHandle {
    tx: Sender<Request>,
    pub rx: Receiver<Event>,
    /// Set when Reset is requested so a program read in progress stops at the
    /// next segment and the Reset behind it is sent at once.
    abort_read: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl WorkerHandle {
    pub fn send(&self, request: Request) {
        let inner = match &request {
            Request::Tagged(_, inner) => inner.as_ref(),
            other => other,
        };
        if matches!(inner, Request::Run(RunCommand::Reset)) {
            self.abort_read.store(true, Ordering::Relaxed);
        }
        let _ = self.tx.send(request);
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.abort_read.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Request::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Start the worker. `offset` is the local UTC offset, read before threads start.
pub fn spawn(offset: UtcOffset, notify: impl Fn() + Send + Sync + 'static) -> WorkerHandle {
    let (tx, requests) = mpsc::channel();
    let (events, rx) = mpsc::channel();
    let abort_read = Arc::new(AtomicBool::new(false));
    let abort = Arc::clone(&abort_read);
    let thread = std::thread::Builder::new()
        .name("anneal-device".into())
        .spawn(move || Worker::new(events, offset, Arc::new(notify), abort).run(requests))
        .expect("spawn device worker");
    WorkerHandle {
        tx,
        rx,
        abort_read,
        thread: Some(thread),
    }
}

enum Device {
    E5(Client),
    Es(crate::es100_control::Controller),
}
impl Device {
    fn select(&mut self, info: &ControllerInfo, n: u8) -> Result<(), String> {
        match self {
            Self::E5(c) => e5ar::select_program(c, info, n).map_err(|e| e.to_string()),
            Self::Es(c) => c.select(n),
        }
    }
    fn command(&mut self, cmd: RunCommand) -> Result<(), String> {
        match self {
            Self::E5(c) => e5ar::run_command(c, cmd).map_err(|e| e.to_string()),
            Self::Es(c) => c.command(cmd),
        }
    }
}

struct Connection {
    source: Source,
    node: u8,
    client: Device,
    info: ControllerInfo,
    alarms: Option<[Alarm; 4]>,
    /// Simulated seconds per real second (1 for hardware), so plots use program time.
    time_scale: f64,
}

struct Worker {
    /// First error reported while handling a tagged request.
    last_error: std::cell::RefCell<Option<String>>,
    events: Sender<Event>,
    notify: Arc<dyn Fn() + Send + Sync>,
    abort_read: Arc<AtomicBool>,
    offset: UtcOffset,
    conn: Option<Connection>,
    logger: Option<CsvLogger>,
    interval: Duration,
    started: Instant,
    failures: u32,
    auto_reset: bool,
    sp_limit: f64,
    stall: StallDetector,
    stall_msg: Option<String>,
    peak: PeakGuard,
    runaway: RunawayDetector,
    runaway_msg: Option<String>,
    reconnect: Option<Reconnect>,
}

/// Retry schedule after lost contact.
struct Reconnect {
    source: Source,
    node: u8,
    next: Instant,
    attempts: u32,
}

const RECONNECT_EVERY: Duration = Duration::from_secs(3);

const MAX_FAILURES: u32 = 3;

impl Worker {
    fn new(
        events: Sender<Event>,
        offset: UtcOffset,
        notify: Arc<dyn Fn() + Send + Sync>,
        abort_read: Arc<AtomicBool>,
    ) -> Self {
        Self {
            events,
            notify,
            abort_read,
            offset,
            conn: None,
            logger: None,
            interval: Duration::from_secs(1),
            started: Instant::now(),
            failures: 0,
            auto_reset: true,
            sp_limit: SafetyLimits::default().max_sp,
            stall: StallDetector::default(),
            stall_msg: None,
            peak: PeakGuard::default(),
            runaway: RunawayDetector::default(),
            runaway_msg: None,
            reconnect: None,
            last_error: Default::default(),
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
        (self.notify)();
    }

    fn info(&self, text: impl Into<String>) {
        self.emit(Event::Message(Level::Info, text.into()));
    }

    fn error(&self, text: impl Into<String>) {
        let text = text.into();
        self.last_error
            .borrow_mut()
            .get_or_insert_with(|| text.clone());
        self.emit(Event::Message(Level::Error, text));
    }

    fn now(&self) -> String {
        OffsetDateTime::now_utc()
            .to_offset(self.offset)
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    }

    fn run(mut self, requests: Receiver<Request>) {
        let mut next_poll = Instant::now();
        loop {
            let wait = next_poll.saturating_duration_since(Instant::now());
            match requests.recv_timeout(wait) {
                Ok(Request::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(request) => self.handle(request),
                Err(RecvTimeoutError::Timeout) => {
                    next_poll = Instant::now() + self.interval;
                    if self.conn.is_none()
                        && self
                            .reconnect
                            .as_ref()
                            .is_some_and(|r| Instant::now() >= r.next)
                    {
                        self.try_reconnect();
                    } else {
                        self.poll();
                    }
                }
            }
        }
        self.stop_log(None);
        if let Some(conn) = self.conn.take() {
            drop(conn);
        }
    }

    fn handle(&mut self, request: Request) {
        match request {
            Request::Connect { source, node } => {
                self.cancel_reconnect();
                self.connect(source, node)
            }
            Request::Disconnect => {
                self.disconnect(None);
                self.cancel_reconnect();
            }
            Request::SetInterval(d) => {
                self.interval = d.max(Duration::from_millis(200));
                self.info(format!(
                    "Poll interval {:.1} s",
                    self.interval.as_secs_f64()
                ));
            }
            Request::StartLog(path) => self.start_log(path),
            Request::StopLog => self.stop_log(None),
            Request::ReadProgram(n) => self.read_program(n),
            Request::WriteProgram {
                create,
                number,
                recipe,
                limits,
                select_after,
            } => {
                if self.write_program(number, &recipe, &limits, create) && select_after {
                    self.with_conn("Selecting program", |c, info| {
                        c.select(info, number)
                            .map(|_| format!("Program {number} selected for Run"))
                    });
                }
            }
            Request::SetGuard {
                auto_reset,
                sp_limit,
            } => {
                self.auto_reset = auto_reset;
                self.sp_limit = sp_limit;
            }
            Request::SelectProgram(n) => self.with_conn("Selecting program", |c, info| {
                c.select(info, n).map(|_| format!("Program {n} selected"))
            }),
            Request::RunReviewed {
                number,
                recipe,
                limit,
                require_log,
            } => {
                if require_log && self.logger.is_none() {
                    self.error("Run canceled because CSV logging did not start");
                    return;
                }
                let limit = limit.min(self.sp_limit);
                let abort = self.abort_read.clone();
                let mut verified = false;
                self.with_conn("Verifying program before Run", |c, info| {
                    if abort.load(Ordering::SeqCst) {
                        return Err("Canceled by Stop".into());
                    }
                    match c {
                        Device::Es(es) => es.start_verified(number, &recipe, limit)?,
                        Device::E5(client) => {
                            start_e5_reviewed(client, info, number, &recipe, limit, &abort)?
                        }
                    }
                    verified = true;
                    Ok(format!("Program {number} running"))
                });
                if !verified {
                    self.emit(Event::VerificationLost);
                }
                self.poll();
            }
            Request::Run(cmd) => {
                if cmd == RunCommand::Reset {
                    // This Reset is being handled; later reads run normally.
                    self.abort_read.store(false, Ordering::Relaxed);
                }
                self.with_conn(cmd.label(), |c, _| {
                    c.command(cmd).map(|_| format!("{} sent", cmd.label()))
                })
            }
            Request::Tagged(tag, inner) => {
                self.last_error.borrow_mut().take();
                self.handle(*inner);
                let error = self.last_error.borrow_mut().take();
                self.emit(Event::Done { tag, error });
            }
            Request::Shutdown => {}
        }
    }

    fn open(&self, mut source: Source, node: u8) -> Result<Connection, String> {
        // Resolve once. A reconnect must never fall back to a different powered bridge.
        if let Source::Usb { port: None } = source {
            let ports = if cfg!(windows) {
                crate::transport::omron_com_ports()
            } else {
                Vec::new()
            };
            let bridges = crate::transport::list_bridges().map_err(|e| e.to_string())?;
            let mut candidates = ports;
            candidates.extend(
                bridges
                    .into_iter()
                    .filter(|b| b.driver_usable())
                    .map(|b| b.port),
            );
            source = Source::Usb {
                port: Some(only_port(&candidates)?.to_owned()),
            };
        }
        let (link, time_scale): (Box<dyn Link>, f64) = match &source {
            Source::Es100 { port, simulation } => {
                let es = crate::es100_control::Controller::open(
                    port,
                    *simulation,
                    self.abort_read.clone(),
                )?;
                let time_scale = simulation.unwrap_or(1.);
                return Ok(Connection {
                    source,
                    node,
                    client: Device::Es(es),
                    info: crate::es100_control::info(),
                    alarms: None,
                    time_scale,
                });
            }
            Source::Simulation { speed } => (Box::new(SimLink::new(*speed)), *speed),
            Source::Usb { port } => (open_usb(port.as_deref())?, 1.),
        };
        let mut client = Client::new(link, node);
        let info = e5ar::read_info(&mut client).map_err(|e| e.to_string())?;
        let alarms = e5ar::read_alarms(&mut client, &info).ok();
        Ok(Connection {
            source,
            node,
            client: Device::E5(client),
            info,
            alarms,
            time_scale,
        })
    }

    fn connect(&mut self, source: Source, node: u8) {
        self.disconnect(None);
        self.emit(Event::Busy(Some("Connecting".into())));
        let result = self.open(source, node);
        self.emit(Event::Busy(None));
        match result {
            Ok(conn) => self.connected(conn, false),
            Err(e) => {
                self.error(format!("Connect failed: {e}"));
                self.emit(Event::Disconnected { reason: Some(e) });
            }
        }
    }

    fn connected(&mut self, conn: Connection, reconnected: bool) {
        let (label, simulated) = match &conn.client {
            Device::E5(c) => (c.describe(), c.is_simulated()),
            Device::Es(c) => {
                self.emit(Event::Directory {
                    programs: c.programs.clone(),
                    selected: c.selected,
                });
                let Source::Es100 { port, simulation } = &conn.source else {
                    unreachable!()
                };
                (
                    if simulation.is_some() {
                        "MILA-3000 simulation".into()
                    } else {
                        format!("ES100 · {port} · 9600 8E2 · unit 00")
                    },
                    simulation.is_some(),
                )
            }
        };
        if let Device::Es(c) = &conn.client {
            self.info(format!(
                "{label} · {} stored programs · mm:ss",
                c.programs.len()
            ));
        } else {
            self.info(format!(
                "{}: {} v{}.{:02}, {} segments × {} programs, {}",
                if reconnected {
                    "Reconnected"
                } else {
                    "Connected"
                },
                conn.info.model.trim(),
                conn.info.version >> 8,
                conn.info.version & 0xFF,
                conn.info.segments_per_program,
                conn.info.program_count,
                conn.info.time_unit.label()
            ));
        }
        if !reconnected {
            match &conn.alarms {
                Some(alarms) => {
                    for (i, a) in alarms.iter().enumerate().filter(|(_, a)| a.kind != 0) {
                        self.info(format!(
                            "Alarm {}: {} ({})",
                            i + 1,
                            a.kind_label(),
                            a.condition(&conn.info)
                        ));
                    }
                    if !alarms.iter().any(Alarm::is_over_temperature) {
                        self.emit(Event::Message(
                            Level::Warn,
                            "No over-temperature (absolute upper) alarm is set on the controller"
                                .into(),
                        ));
                    }
                }
                None if matches!(conn.client, Device::Es(_)) => {
                    self.info("ES100 alarms are display only. Check protection on the panel.")
                }
                None => self.emit(Event::Message(
                    Level::Warn,
                    "Could not read the alarm settings; over-temperature alarms are not watched"
                        .into(),
                )),
            }
            self.started = Instant::now();
        }
        self.stall.reset();
        self.stall_msg = None;
        self.peak = PeakGuard::default();
        self.runaway.reset();
        self.emit(Event::Connected {
            usb_port: match &conn.source {
                Source::Usb { port } => port.clone(),
                _ => None,
            },
            label,
            info: conn.info.clone(),
            simulated,
            alarms: conn.alarms,
            reconnected,
        });
        self.conn = Some(conn);
        self.failures = 0;
    }

    /// Contact lost: keep the log open and retry every few seconds. The
    /// controller keeps running its program meanwhile.
    fn lose_contact(&mut self, reason: String) {
        let Some(conn) = self.conn.take() else { return };
        self.reconnect = Some(Reconnect {
            source: conn.source.clone(),
            node: conn.node,
            next: Instant::now() + RECONNECT_EVERY,
            attempts: 0,
        });
        drop(conn);
        self.emit(Event::Disconnected {
            reason: Some(reason.clone()),
        });
        self.emit(Event::Reconnecting(Some(format!(
            "Lost contact ({reason}). Reconnecting every {} s; the controller keeps running its program. Stop it on the front panel if needed.",
            RECONNECT_EVERY.as_secs()
        ))));
    }

    fn try_reconnect(&mut self) {
        let Some(r) = self.reconnect.as_mut() else {
            return;
        };
        r.attempts += 1;
        r.next = Instant::now() + RECONNECT_EVERY;
        let (source, node, attempts) = (r.source.clone(), r.node, r.attempts);
        match self.open(source, node) {
            Ok(conn) => {
                self.reconnect = None;
                self.emit(Event::Reconnecting(None));
                self.connected(conn, true);
            }
            Err(e) => {
                if attempts % 10 == 1 {
                    self.emit(Event::Message(
                        Level::Warn,
                        format!("Reconnect attempt {attempts} failed: {e}"),
                    ));
                }
            }
        }
    }

    fn cancel_reconnect(&mut self) {
        if self.reconnect.take().is_some() {
            self.stop_log(Some("stopped reconnecting".into()));
            self.emit(Event::Reconnecting(None));
        }
    }

    fn disconnect(&mut self, reason: Option<String>) {
        self.peak = PeakGuard::default();
        if self.conn.take().is_some() {
            self.stop_log(reason.clone());
            self.emit(Event::Disconnected { reason });
        }
    }

    fn poll(&mut self) {
        let timestamp = self.now();
        let elapsed = self.started.elapsed().as_secs_f64();
        let Some(conn) = self.conn.as_mut() else {
            return;
        };
        let t = elapsed * conn.time_scale;
        let alarms = conn.alarms;
        let result = match &mut conn.client {
            Device::E5(c) => monitor::poll(c, &conn.info, t, timestamp).map_err(|e| e.to_string()),
            Device::Es(c) => c.poll(t, timestamp),
        };
        self.flush_trace();
        match result {
            Ok(mut snapshot) => {
                self.failures = 0;
                if snapshot.es100 {
                    // Never delay a temperature trip for the optional diagnostic reads.
                    self.watch(&snapshot, alarms);
                    if let Some(Connection {
                        client: Device::Es(controller),
                        ..
                    }) = self.conn.as_mut()
                    {
                        snapshot.diagnostics = controller.diagnostics();
                    }
                }
                if let Some(logger) = self.logger.as_mut()
                    && let Err(e) = logger.append(&snapshot)
                {
                    let msg = format!("Log write failed: {e}");
                    self.stop_log(Some(msg));
                }
                self.emit(Event::Sample(snapshot.clone()));
                if !snapshot.es100 {
                    self.watch(&snapshot, alarms);
                }
            }
            Err(e) => {
                self.failures += 1;
                self.emit(Event::Message(
                    Level::Warn,
                    format!("Read failed ({}/{MAX_FAILURES}): {e}", self.failures),
                ));
                if self.failures >= MAX_FAILURES {
                    self.lose_contact(e.to_string());
                }
            }
        }
    }

    /// Safety checks on each sample: stall warning, and Reset on a trip.
    fn watch(&mut self, snapshot: &Snapshot, alarms: Option<[Alarm; 4]>) {
        let stall = self.stall.push(snapshot);
        if stall.is_some() != self.stall_msg.is_some() {
            if let Some(msg) = &stall {
                self.emit(Event::Message(Level::Warn, msg.clone()));
            }
            self.emit(Event::Stall(stall.clone()));
        }
        self.stall_msg = stall;
        let runaway = self.runaway.push(snapshot);
        if runaway.is_some() != self.runaway_msg.is_some() {
            if let Some(msg) = &runaway {
                self.error(msg.clone());
            }
            self.emit(Event::Runaway(runaway.clone()));
        }
        self.runaway_msg = runaway.clone();
        let peak = self.peak.push(snapshot);
        if !self.auto_reset {
            return;
        }
        let reason = safety::trip_reason(snapshot, alarms.as_ref(), self.sp_limit)
            .or(peak)
            .or(runaway.filter(|_| snapshot.run_state.is_controlling()));
        let Some(reason) = reason else { return };
        self.error(format!("Automatic stop: {reason}"));
        let Some(conn) = self.conn.as_mut() else {
            return;
        };
        match conn.client.command(RunCommand::Reset) {
            Ok(()) => self.emit(Event::Tripped(reason)),
            // Tried again on the next sample while the condition holds.
            Err(e) => self.error(format!(
                "Automatic stop failed: {e}. Press Emergency stop or use the front panel."
            )),
        }
    }

    fn flush_trace(&mut self) {
        // Traces are kept only for diagnostics; nothing is emitted per poll.
        if let Some(conn) = self.conn.as_mut()
            && let Device::E5(c) = &mut conn.client
            && c.trace.len() > 200
        {
            c.trace.clear();
        }
    }

    fn start_log(&mut self, path: PathBuf) {
        self.stop_log(None);
        let es100 = self
            .conn
            .as_ref()
            .is_some_and(|c| matches!(c.client, Device::Es(_)));
        match CsvLogger::create_for(&path, es100) {
            Ok(logger) => {
                // The logger may have chosen a numbered name to avoid a clash.
                let actual = logger.path().to_path_buf();
                self.logger = Some(logger);
                self.emit(Event::LogStarted(actual));
            }
            Err(e) => self.error(format!("Cannot create {}: {e}", path.display())),
        }
    }

    fn stop_log(&mut self, error: Option<String>) {
        if let Some(logger) = self.logger.take() {
            let path = logger.path().to_path_buf();
            let rows = logger.rows();
            drop(logger);
            self.emit(Event::LogStopped { path, rows, error });
        }
    }

    fn with_conn(
        &mut self,
        busy: &str,
        f: impl FnOnce(&mut Device, &ControllerInfo) -> Result<String, String>,
    ) {
        let Some(conn) = self.conn.as_mut() else {
            self.error(format!("{busy}: not connected"));
            return;
        };
        let _ = self.events.send(Event::Busy(Some(busy.into())));
        (self.notify)();
        let result = f(&mut conn.client, &conn.info);
        self.emit(Event::Busy(None));
        match result {
            Ok(msg) => self.info(msg),
            Err(e) => self.error(format!("{busy} failed: {e}")),
        }
    }

    fn progress_sender(&self) -> impl FnMut(usize, usize, &str) + use<> {
        let events = self.events.clone();
        let notify = Arc::clone(&self.notify);
        move |done, total, message: &str| {
            let _ = events.send(Event::Progress {
                done,
                total,
                message: message.into(),
            });
            // Wake the GUI so the bar advances without mouse movement.
            notify();
        }
    }

    fn read_program(&mut self, number: u8) {
        let mut progress = self.progress_sender();
        let Some(conn) = self.conn.as_mut() else {
            self.error("Load: not connected");
            return;
        };
        let _ = self
            .events
            .send(Event::Busy(Some(format!("Loading program {number}"))));
        (self.notify)();
        let result = match &mut conn.client {
            Device::Es(c) => c.read(number, &mut progress, &self.abort_read),
            Device::E5(client) => e5ar::read_program_cancellable(
                client,
                &conn.info,
                number,
                &mut progress,
                &self.abort_read,
            )
            .map_err(|e| e.to_string()),
        };
        self.emit(Event::Busy(None));
        match result {
            Err(e) if e.to_string().contains(e5ar::READ_ABORTED) => {
                self.emit(Event::Message(
                    Level::Warn,
                    format!("Load of program {number} stopped so Reset could be sent first"),
                ));
            }
            Ok(recipe) => {
                self.info(format!(
                    "Loaded program {number}: {} segment(s), {}",
                    recipe.segments.len(),
                    e5ar::format_duration(recipe.total_seconds())
                ));
                self.emit(Event::ProgramRead { number, recipe });
            }
            Err(e) => self.error(format!("Load program {number} failed: {e}")),
        }
    }

    /// Returns true when the program was written and verified.
    fn write_program(
        &mut self,
        number: u8,
        recipe: &Recipe,
        limits: &SafetyLimits,
        create: bool,
    ) -> bool {
        let mut progress = self.progress_sender();
        let Some(conn) = self.conn.as_mut() else {
            self.error("Write: not connected");
            return false;
        };
        let _ = self
            .events
            .send(Event::Busy(Some(format!("Writing program {number}"))));
        (self.notify)();
        let es = matches!(conn.client, Device::Es(_));
        let result = match &mut conn.client {
            Device::Es(c) => c.write(
                number,
                recipe,
                create,
                limits,
                &mut progress,
                &self.abort_read,
            ),
            Device::E5(_) if create => Err("ES100 required".into()),
            Device::E5(client) => {
                e5ar::write_program(client, &conn.info, number, recipe, limits, &mut progress)
                    .map_err(|e| e.to_string())
            }
        };
        self.emit(Event::Busy(None));
        match result {
            Ok(readback) => {
                self.info(format!(
                    "Wrote program {number} ({} segment(s)) and verified the read-back",
                    readback.segments.len()
                ));
                self.emit(Event::ProgramWritten {
                    number,
                    recipe: readback,
                });
                true
            }
            Err(e) => {
                if es {
                    self.emit(Event::VerificationLost);
                }
                self.error(format!("Write program {number} failed: {e}"));
                false
            }
        }
    }
}

fn only_port(ports: &[String]) -> Result<&str, String> {
    match ports {
        [p] => Ok(p),
        [] => Err("No usable MILA-5000 bridge. Check power, cable and driver.".into()),
        _ => Err("Multiple bridges found. Choose a USB port in Device.".into()),
    }
}

fn start_e5_reviewed(
    client: &mut Client,
    info: &ControllerInfo,
    number: u8,
    expected: &Recipe,
    limit: f64,
    abort: &AtomicBool,
) -> Result<(), String> {
    let check = |c: &mut Client| -> Result<(), String> {
        let s = monitor::poll(c, info, 0., String::new()).map_err(|e| e.to_string())?;
        if s.run_state != e5ar::RunState::Reset
            || s.program != Some(number.into())
            || s.input_error()
            || s.pv.is_none()
            || s.mv != Some(0.)
        {
            return Err("Check Reset, selected program, PV and heater output".into());
        }
        Ok(())
    };
    check(client)?;
    let mut actual = e5ar::read_program_cancellable(client, info, number, &mut |_, _, _| {}, abort)
        .map_err(|e| e.to_string())?;
    actual.name.clone_from(&expected.name);
    actual.note.clone_from(&expected.note);
    if actual != *expected {
        return Err("Program changed on the controller. Reload and review.".into());
    }
    if let Some(issue) = actual
        .validate(
            info,
            &SafetyLimits {
                max_sp: limit,
                ..Default::default()
            },
        )
        .first()
    {
        return Err(issue.to_string());
    }
    check(client)?;
    if abort.load(Ordering::SeqCst) {
        return Err("Canceled by Stop".into());
    }
    e5ar::run_command(client, RunCommand::Run).map_err(|e| e.to_string())
}

fn open_usb(port: Option<&str>) -> Result<Box<dyn Link>, String> {
    crate::transport::open_rear_usb_at(port).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn wait_for(handle: &WorkerHandle, what: impl Fn(&Event) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(event) = handle.rx.recv_timeout(Duration::from_millis(100))
                && what(&event)
            {
                return true;
            }
        }
        false
    }

    #[test]
    fn resolve_one_bridge_or_refuse_ambiguity() {
        assert!(only_port(&[]).is_err());
        assert_eq!(only_port(&["1-2".into()]).unwrap(), "1-2");
        assert!(only_port(&["1-2".into(), "1-3".into()]).is_err());
    }
    #[test]
    fn missing_requested_csv_prevents_a_start() {
        let h = spawn(UtcOffset::UTC, || {});
        h.send(Request::Connect {
            source: Source::Simulation { speed: 1. },
            node: 1,
        });
        assert!(wait_for(&h, |e| matches!(e, Event::Connected { .. })));
        h.send(Request::RunReviewed {
            number: 1,
            recipe: Recipe::default(),
            limit: 500.,
            require_log: true,
        });
        assert!(wait_for(
            &h,
            |e| matches!(e,Event::Message(Level::Error,m) if m.contains("CSV logging"))
        ));
        assert!(wait_for(
            &h,
            |e| matches!(e,Event::Sample(s) if s.run_state==e5ar::RunState::Reset)
        ));
    }
    #[test]
    fn reviewed_e5_rejects_mismatch_and_stop_before_run() {
        let mut c = Client::new(Box::new(SimLink::new(1.)), 1);
        let info = e5ar::read_info(&mut c).unwrap();
        let mut r = e5ar::read_program(&mut c, &info, 1, &mut |_, _, _| {}).unwrap();
        let abort = AtomicBool::new(false);
        assert!(start_e5_reviewed(&mut c, &info, 2, &r, 500., &abort).is_err());
        r.segments[0].time_s += 1.;
        assert!(start_e5_reviewed(&mut c, &info, 1, &r, 500., &abort).is_err());
        r.segments[0].time_s -= 1.;
        assert!(start_e5_reviewed(&mut c, &info, 1, &r, 500., &AtomicBool::new(true)).is_err());
        assert_eq!(
            monitor::poll(&mut c, &info, 0., String::new())
                .unwrap()
                .run_state,
            e5ar::RunState::Reset
        );
        start_e5_reviewed(&mut c, &info, 1, &r, 500., &abort).unwrap();
        assert_eq!(
            monitor::poll(&mut c, &info, 0., String::new())
                .unwrap()
                .run_state,
            e5ar::RunState::Running
        );
    }
    #[test]
    fn es100_worker_records_panel_steps_and_trips() {
        let h = spawn(UtcOffset::UTC, || {});
        h.send(Request::SetInterval(Duration::from_millis(150)));
        h.send(Request::Connect {
            source: Source::Es100 {
                port: String::new(),
                simulation: Some(60.),
            },
            node: 0,
        });
        assert!(wait_for(&h, |e| matches!(
            e,
            Event::Connected {
                simulated: true,
                ..
            }
        )));
        h.send(Request::ReadProgram(24));
        let loaded = std::cell::RefCell::new(None);
        assert!(wait_for(&h, |e| {
            if let Event::ProgramRead { number: 24, recipe } = e {
                loaded.replace(Some(recipe.clone()));
                true
            } else {
                false
            }
        }));
        let mut recipe = loaded.into_inner().unwrap();
        recipe.segments[3].time_s = 60.;
        h.send(Request::WriteProgram {
            create: false,
            number: 24,
            recipe: recipe.clone(),
            limits: SafetyLimits::default(),
            select_after: false,
        });
        assert!(wait_for(&h, |e| matches!(
            e,
            Event::ProgramWritten { number: 24, .. }
        )));
        let path = std::env::temp_dir().join(format!(
            "anneal-es100-{}.csv",
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        h.send(Request::StartLog(path.clone()));
        h.send(Request::RunReviewed {
            number: 24,
            recipe,
            limit: 500.,
            require_log: true,
        });
        assert!(wait_for(
            &h,
            |e| matches!(e,Event::Sample(s) if s.es100 && s.run_state==e5ar::RunState::Running)
        ));
        h.send(Request::SetGuard {
            auto_reset: true,
            sp_limit: 30.,
        });
        assert!(wait_for(
            &h,
            |e| matches!(e,Event::Tripped(r) if r.contains("SP limit"))
        ));
        assert!(wait_for(
            &h,
            |e| matches!(e,Event::Sample(s) if s.run_state==e5ar::RunState::Reset)
        ));
        h.send(Request::StopLog);
        assert!(wait_for(&h, |e| matches!(
            e,
            Event::LogStopped { error: None, .. }
        )));
        let data = std::fs::read_to_string(&path).unwrap();
        assert!(
            data.lines()
                .any(|line| line.contains(",24,0,") && line.contains("MILA-3000 simulation"))
        );
        let mut lines = data.lines();
        let names: Vec<_> = lines.next().unwrap().split(',').collect();
        assert_eq!(names[39], "error_group_14");
        for row in lines {
            let values: Vec<_> = row.split(',').collect();
            assert_eq!(values.len(), names.len());
            assert_eq!(
                &values[10..17],
                ["on_off_count", "0", "0", "0", "1", "1", "1"]
            );
            assert_eq!(values[39], "0x08");
        }
        std::fs::remove_file(path).unwrap();
    }

    /// With auto-Reset on, PV beyond the SP limit + margin stops a run.
    #[test]
    fn auto_reset_stops_a_run() {
        let handle = spawn(UtcOffset::UTC, || {});
        handle.send(Request::SetInterval(Duration::from_millis(200)));
        handle.send(Request::Connect {
            source: Source::Simulation { speed: 120.0 },
            node: 1,
        });
        assert!(wait_for(&handle, |e| matches!(
            e,
            Event::Connected {
                alarms: Some(_),
                ..
            }
        )));
        // Trip once PV passes 30 + OVERSHOOT_MARGIN = 50 °C.
        handle.send(Request::SetGuard {
            auto_reset: true,
            sp_limit: 30.0,
        });
        handle.send(Request::Run(RunCommand::Run));
        assert!(wait_for(
            &handle,
            |e| matches!(e, Event::Tripped(r) if r.contains("SP limit"))
        ));
        assert!(wait_for(&handle, |e| matches!(
            e,
            Event::Sample(s) if s.run_state == e5ar::RunState::Reset
        )));
    }

    /// Reset during a Load is sent, and does not leave a stale abort behind
    /// that would stop the next Load.
    #[test]
    fn reset_during_load_then_load_again() {
        let handle = spawn(UtcOffset::UTC, || {});
        handle.send(Request::Connect {
            source: Source::Simulation { speed: 1.0 },
            node: 1,
        });
        assert!(wait_for(&handle, |e| matches!(e, Event::Connected { .. })));
        handle.send(Request::ReadProgram(1));
        handle.send(Request::Run(RunCommand::Reset));
        assert!(wait_for(&handle, |e| matches!(
            e,
            Event::Message(Level::Info, t) if t == "Reset sent"
        )));
        handle.send(Request::ReadProgram(1));
        assert!(wait_for(&handle, |e| matches!(
            e,
            Event::ProgramRead { number: 1, .. }
        )));
    }
}
