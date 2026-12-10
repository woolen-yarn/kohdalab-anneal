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

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    Usb,
    Simulation { speed: f64 },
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
    Connected {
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

struct Connection {
    source: Source,
    node: u8,
    client: Client,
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
                number,
                recipe,
                limits,
                select_after,
            } => {
                if self.write_program(number, &recipe, &limits) && select_after {
                    self.with_conn("Selecting program", |c, info| {
                        e5ar::select_program(c, info, number)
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
                e5ar::select_program(c, info, n).map(|_| format!("Program {n} selected"))
            }),
            Request::Run(cmd) => {
                if cmd == RunCommand::Reset {
                    // This Reset is being handled; later reads run normally.
                    self.abort_read.store(false, Ordering::Relaxed);
                }
                self.with_conn(cmd.label(), |c, _| {
                    e5ar::run_command(c, cmd).map(|_| format!("{} sent", cmd.label()))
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

    fn open(source: Source, node: u8) -> Result<Connection, String> {
        let link: Box<dyn Link> = match source {
            Source::Simulation { speed } => Box::new(SimLink::new(speed)),
            Source::Usb => open_usb()?,
        };
        let time_scale = match source {
            Source::Simulation { speed } => speed,
            Source::Usb => 1.0,
        };
        let mut client = Client::new(link, node);
        let info = e5ar::read_info(&mut client).map_err(|e| e.to_string())?;
        let alarms = e5ar::read_alarms(&mut client, &info).ok();
        Ok(Connection {
            source,
            node,
            client,
            info,
            alarms,
            time_scale,
        })
    }

    fn connect(&mut self, source: Source, node: u8) {
        self.disconnect(None);
        self.emit(Event::Busy(Some("Connecting".into())));
        let result = Self::open(source, node);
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
        let label = conn.client.describe();
        let simulated = conn.client.is_simulated();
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
            source: conn.source,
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
        let (source, node, attempts) = (r.source, r.node, r.attempts);
        match Self::open(source, node) {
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
        let result = monitor::poll(&mut conn.client, &conn.info, t, timestamp);
        self.flush_trace();
        match result {
            Ok(snapshot) => {
                self.failures = 0;
                if let Some(logger) = self.logger.as_mut()
                    && let Err(e) = logger.append(&snapshot)
                {
                    let msg = format!("Log write failed: {e}");
                    self.stop_log(Some(msg));
                }
                self.emit(Event::Sample(snapshot.clone()));
                self.watch(&snapshot, alarms);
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
        match e5ar::run_command(&mut conn.client, RunCommand::Reset) {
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
            && conn.client.trace.len() > 200
        {
            conn.client.trace.clear();
        }
    }

    fn start_log(&mut self, path: PathBuf) {
        self.stop_log(None);
        match CsvLogger::create(&path) {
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
        f: impl FnOnce(&mut Client, &ControllerInfo) -> crate::client::Result<String>,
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
        let result = e5ar::read_program_cancellable(
            &mut conn.client,
            &conn.info,
            number,
            &mut progress,
            &self.abort_read,
        );
        self.emit(Event::Busy(None));
        match result {
            Err(e) if e.to_string().contains(e5ar::READ_ABORTED) => {
                self.abort_read.store(false, Ordering::Relaxed);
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
    fn write_program(&mut self, number: u8, recipe: &Recipe, limits: &SafetyLimits) -> bool {
        let mut progress = self.progress_sender();
        let Some(conn) = self.conn.as_mut() else {
            self.error("Write: not connected");
            return false;
        };
        let _ = self
            .events
            .send(Event::Busy(Some(format!("Writing program {number}"))));
        (self.notify)();
        let result = e5ar::write_program(
            &mut conn.client,
            &conn.info,
            number,
            recipe,
            limits,
            &mut progress,
        );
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
                self.error(format!("Write program {number} failed: {e}"));
                false
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn open_usb() -> Result<Box<dyn Link>, String> {
    crate::transport::K3scLink::open()
        .map(|l| Box::new(l) as Box<dyn Link>)
        .map_err(|e| e.to_string())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn open_usb() -> Result<Box<dyn Link>, String> {
    Err("direct USB access is supported on Linux and macOS only".into())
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
