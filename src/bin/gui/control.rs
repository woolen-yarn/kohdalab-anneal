//! KohdaLab Control Protocol 1 for the Anneal GUI, started with `--gui-api`.
//!
//! Authenticated loopback JSON Lines, published through a private descriptor
//! in `~/.kohdalab/anneal/run`. The GUI keeps the only controller connection:
//! API operations go through the same worker and admission rules as the
//! buttons, and the GUI shows who is in control.
//!
//! Safety policy (reported by `describe`):
//! - Mutations need the exclusive lease; `stop` (controller Reset) needs only the token.
//! - `run` needs `equipment_checked: true`, the program stopped, auto-stop on, and is
//!   refused when the editor's program would jump the SP far above the PV
//!   unless `allow_sp_jump: true`.
//! - Lost heartbeat (10 s) or release while a program runs stops it unless
//!   the client acquired with `stop_on_disconnect: false`.
//! - The API cannot turn auto-stop off or change the SP limit.

use std::collections::{HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use kohdalab_control_protocol as common;
use serde_json::{Value, json};

use super::*;

pub const APPLICATION: &str = "kohdalab-anneal";
const API_VERSION: u64 = 1;
const MAX_REQUEST: usize = 1 << 20;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const LEASE_TIMEOUT: Duration = Duration::from_secs(10);
const HEARTBEAT_S: f64 = 1.0;
const JOB_LIMIT: usize = 64;
const REQUEST_ID_LIMIT: usize = 512;
/// A Run ACK that never shows an operating state within this time is an error.
const START_TIMEOUT: Duration = Duration::from_secs(20);

const METHODS: &[&str] = &[
    "control.describe",
    "control.status",
    "control.config",
    "control.result",
    "control.acquire",
    "control.heartbeat",
    "control.release",
    "control.connect",
    "control.disconnect",
    "control.set_recipe",
    "control.write",
    "control.select",
    "control.start_log",
    "control.stop_log",
    "control.run",
    "control.stop",
];

type Outcome = Result<Value, (&'static str, String)>;

fn fail<T>(code: &'static str, message: impl Into<String>) -> Result<T, (&'static str, String)> {
    Err((code, message.into()))
}

pub struct ApiRequest {
    body: Value,
    method: String,
    reply: mpsc::SyncSender<Value>,
}

impl ApiRequest {
    fn respond(self, outcome: Outcome) {
        let native = match outcome {
            Ok(result) => json!({"ok": true, "result": result}),
            Err((code, message)) => json!({"ok": false, "error_code": code, "error": message}),
        };
        let _ = self.reply.send(native);
    }
}

// ------------------------------------------------------------ server

pub struct Server {
    endpoint: PathBuf,
    stop: Arc<AtomicBool>,
    requests: mpsc::Receiver<ApiRequest>,
}

impl Server {
    pub fn start(notify: Arc<dyn Fn() + Send + Sync>) -> Result<Self, String> {
        Self::in_directory(
            common::paths::AppPaths::for_app("anneal")?.run_dir(),
            notify,
        )
    }

    fn in_directory(
        directory: PathBuf,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, String> {
        std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        remove_stale(&directory);
        let listener =
            TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let token = uuid::Uuid::new_v4().to_string();
        let instance = uuid::Uuid::new_v4().to_string();
        let endpoint = directory.join(format!("anneal-{}-{instance}.json", std::process::id()));
        let declaration = common::descriptor(
            json!({
                "protocol": API_VERSION,
                "pid": std::process::id(),
                "address": listener.local_addr().map_err(|e| e.to_string())?.to_string(),
                "token": token,
                "instance_id": instance,
            }),
            APPLICATION,
            API_VERSION,
        );
        // Publish atomically; NamedTempFile is private (0600) on Unix.
        let mut file = tempfile::NamedTempFile::new_in(&directory).map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut file, &declaration).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        file.persist_noclobber(&endpoint)
            .map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let (send, requests) = mpsc::sync_channel(16);
        std::thread::spawn(move || {
            let clients = Arc::new(AtomicUsize::new(0));
            while !thread_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, peer)) if peer.ip().is_loopback() => {
                        if clients.load(Ordering::Acquire) >= 4 {
                            continue;
                        }
                        clients.fetch_add(1, Ordering::AcqRel);
                        let (clients, send, token, notify) =
                            (clients.clone(), send.clone(), token.clone(), notify.clone());
                        std::thread::spawn(move || {
                            let _ = serve(stream, &token, &send, &*notify);
                            clients.fetch_sub(1, Ordering::AcqRel);
                        });
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20))
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            endpoint,
            stop,
            requests,
        })
    }

    pub fn endpoint(&self) -> &Path {
        &self.endpoint
    }

    fn next(&self) -> Option<ApiRequest> {
        self.requests.try_recv().ok()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = std::fs::remove_file(&self.endpoint);
    }
}

/// Remove descriptors left by Anneal processes that no longer run (Linux;
/// elsewhere clients skip them because they do not answer).
fn remove_stale(directory: &Path) {
    if !cfg!(target_os = "linux") {
        return;
    }
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let pid = name
            .strip_prefix("anneal-")
            .and_then(|rest| rest.split('-').next())
            .and_then(|pid| pid.parse::<u32>().ok());
        if let Some(pid) = pid
            && !Path::new(&format!("/proc/{pid}")).exists()
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn serve(
    mut stream: TcpStream,
    token: &str,
    send: &mpsc::SyncSender<ApiRequest>,
    notify: &(dyn Fn() + Send + Sync),
) -> Result<(), String> {
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut bytes = Vec::new();
    loop {
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or("Request timed out")?;
        stream
            .set_read_timeout(Some(left))
            .map_err(|e| e.to_string())?;
        let mut chunk = [0; 4096];
        let count = stream.read(&mut chunk).map_err(|e| e.to_string())?;
        if count == 0 {
            return Err("Incomplete request".into());
        }
        let end = chunk[..count].iter().position(|b| *b == b'\n');
        bytes.extend_from_slice(&chunk[..end.unwrap_or(count)]);
        if bytes.len() > MAX_REQUEST {
            return Err("Request too large".into());
        }
        if end.is_some() {
            break;
        }
    }
    let original: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let native = (|| {
        if !original["token"].as_str().is_some_and(|t| same(t, token)) {
            return json!({"ok": false, "error_code": "authentication", "error": "GUI control authentication failed"});
        }
        if !common::is_common(&original) {
            return json!({"ok": false, "error_code": "unsupported_protocol", "error": "Use KohdaLab Control Protocol 1 (control.* methods)"});
        }
        let body = match common::prepare(&original) {
            Ok(body) => body,
            Err(error) => return error,
        };
        let method = body["_control_method"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let (reply, receive) = mpsc::sync_channel(1);
        if send
            .try_send(ApiRequest {
                body,
                method,
                reply,
            })
            .is_err()
        {
            return json!({"ok": false, "error_code": "busy", "error": "GUI control queue is full"});
        }
        notify();
        receive.recv_timeout(REQUEST_TIMEOUT).unwrap_or_else(|_| {
            json!({"ok": false, "error_code": "timeout", "error": "GUI is not responding; inspect its screen before retrying"})
        })
    })();
    let value = common::response(&original, native);
    serde_json::to_writer(&mut stream, &value).map_err(|e| e.to_string())?;
    stream.write_all(b"\n").map_err(|e| e.to_string())
}

// ------------------------------------------------------------ state

struct Owner {
    client: String,
    lease: String,
    seen: Instant,
    stop_on_disconnect: bool,
}

struct Job {
    id: String,
    kind: &'static str,
    status: &'static str,
    /// Worker tag while the request is pending.
    tag: Option<u64>,
    /// Done, but waiting for the next sample so status reflects the change
    /// (write/select/run): the next operation sees the new program state.
    await_sample: bool,
    error: Option<String>,
    linked: Option<String>,
    native: Value,
    program: Option<ProgramWatch>,
}

/// A program started by `run`: finished when the controller leaves operation.
struct ProgramWatch {
    acked_at: Option<Instant>,
    seen_operating: bool,
    expected_s: Option<f64>,
    last_elapsed_s: Option<f64>,
    stop_requested: bool,
}

pub struct Api {
    pub server: Server,
    owner: Option<Owner>,
    revoked: HashSet<String>,
    used: VecDeque<String>,
    jobs: VecDeque<Job>,
    next_tag: u64,
    /// A Reset sent by stop/release/lease loss is awaiting a Reset sample.
    reset_requested: Option<Instant>,
}

impl Api {
    pub fn new(server: Server) -> Self {
        Self {
            server,
            owner: None,
            revoked: HashSet::new(),
            used: VecDeque::new(),
            jobs: VecDeque::new(),
            next_tag: 1,
            reset_requested: None,
        }
    }

    pub fn owned(&self) -> bool {
        self.owner.is_some()
    }

    pub fn owner_label(&self) -> Option<String> {
        self.owner
            .as_ref()
            .map(|o| o.client.chars().take(8).collect())
    }

    fn push_job(&mut self, job: Job) {
        self.jobs.push_back(job);
        while self.jobs.len() > JOB_LIMIT {
            // Drop the oldest finished job; never an active one.
            match self.jobs.iter().position(|j| j.status != "running") {
                Some(i) => {
                    self.jobs.remove(i);
                }
                None => break,
            }
        }
    }

    fn job(&mut self, id: &str) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    fn pending_tag(&self) -> bool {
        self.jobs
            .iter()
            .any(|j| j.tag.is_some() || (j.await_sample && j.status == "running"))
    }

    fn receipt(job: &Job, cleanup: &str) -> Value {
        let mut native = job.native.clone();
        if let Some(e) = &job.error {
            native["error"] = json!(e);
        }
        common::receipt(
            &job.id,
            job.kind,
            job.status,
            cleanup,
            job.linked.as_deref(),
            native,
        )
    }
}

// ------------------------------------------------------------ GUI side

impl App {
    /// Called once per frame: lease expiry, program jobs, then requests.
    pub(super) fn serve_api(&mut self, ctx: &egui::Context) {
        if self.api.is_none() {
            return;
        }
        self.expire_lease();
        self.watch_programs();
        while let Some(request) = self.api.as_ref().and_then(|a| a.server.next()) {
            let method = request.method.clone();
            let body = request.body.clone();
            let outcome = self.dispatch(&method, &body);
            request.respond(outcome);
        }
        let api = self.api.as_ref().expect("api");
        if api.owned() || api.jobs.iter().any(|j| j.status == "running") {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    /// Worker finished a tagged request.
    pub(super) fn api_done(&mut self, tag: u64, error: Option<String>) {
        let Some(api) = self.api.as_mut() else { return };
        let Some(job) = api.jobs.iter_mut().find(|j| j.tag == Some(tag)) else {
            return;
        };
        job.tag = None;
        let linked = job.linked.clone();
        match error {
            None if job.await_sample => {}
            None => {
                job.status = "completed";
            }
            Some(e) => {
                job.status = "error";
                job.error = Some(e.clone());
                if let Some(linked) = linked
                    && let Some(program) = api.job(&linked)
                {
                    program.status = "error";
                    program.error = Some(format!("Run was not accepted: {e}"));
                    program.program = None;
                }
                return;
            }
        }
        if let Some(linked) = linked
            && let Some(program) = api.job(&linked)
            && let Some(watch) = program.program.as_mut()
        {
            watch.acked_at = Some(Instant::now());
        }
    }

    /// A new sample arrived: jobs waiting for it are complete.
    pub(super) fn api_sample(&mut self) {
        let Some(api) = self.api.as_mut() else { return };
        for job in api.jobs.iter_mut() {
            if job.await_sample && job.tag.is_none() && job.status == "running" {
                job.await_sample = false;
                job.status = "completed";
            }
        }
    }

    /// The controller link dropped: unfinished jobs cannot complete.
    pub(super) fn api_disconnected(&mut self) {
        let Some(api) = self.api.as_mut() else { return };
        for job in api.jobs.iter_mut() {
            if job.status == "running"
                && job.tag.is_none()
                && (job.await_sample || job.program.is_some())
            {
                job.status = "error";
                job.error = Some("Disconnected from the controller".into());
                job.await_sample = false;
                job.program = None;
            }
        }
    }

    /// GUI "Take control": ends the client's ownership without a Reset.
    pub(super) fn take_control(&mut self) {
        if let Some(api) = self.api.as_mut()
            && let Some(owner) = api.owner.take()
        {
            api.revoked.insert(owner.client);
            self.note(Level::Warn, "API control taken back by the GUI");
        }
    }

    /// Reset from the API banner or `stop`: marks running program jobs.
    pub(super) fn api_reset(&mut self) {
        if let Some(api) = self.api.as_mut() {
            api.reset_requested = Some(Instant::now());
            for job in api.jobs.iter_mut() {
                if let Some(w) = job.program.as_mut() {
                    w.stop_requested = true;
                }
            }
        }
        self.worker.send(Request::Run(RunCommand::Reset));
    }

    fn expire_lease(&mut self) {
        let operating = self.state().is_controlling();
        let Some(api) = self.api.as_mut() else { return };
        let expired = api
            .owner
            .as_ref()
            .is_some_and(|o| o.seen.elapsed() > LEASE_TIMEOUT);
        if !expired {
            return;
        }
        let owner = api.owner.take().expect("owner");
        api.revoked.insert(owner.client.clone());
        if owner.stop_on_disconnect && operating {
            self.note(
                Level::Error,
                "API client stopped responding: program stopped",
            );
            self.api_reset();
        } else {
            self.note(
                Level::Warn,
                "API client stopped responding: control released",
            );
        }
    }

    fn watch_programs(&mut self) {
        let latest = self.latest.clone();
        let trip = self.trip.clone();
        let interval = self.prefs.interval_s;
        let Some(api) = self.api.as_mut() else { return };
        for job in api.jobs.iter_mut() {
            let Some(watch) = job.program.as_mut() else {
                continue;
            };
            let Some(acked) = watch.acked_at else {
                continue;
            };
            let operating = latest.as_ref().is_some_and(|s| s.run_state.is_operating());
            if operating {
                watch.seen_operating = true;
                watch.last_elapsed_s = latest
                    .as_ref()
                    .and_then(|s| s.program_elapsed_s)
                    .or(watch.last_elapsed_s);
                continue;
            }
            if !watch.seen_operating {
                if acked.elapsed() > START_TIMEOUT {
                    job.status = "error";
                    job.error = Some("The controller did not start the program".into());
                    job.program = None;
                }
                continue;
            }
            let state = latest
                .as_ref()
                .map(|s| s.run_state.label())
                .unwrap_or("unknown");
            let finished = match (watch.expected_s, watch.last_elapsed_s) {
                (Some(expected), Some(elapsed)) => elapsed >= expected - (2.0 * interval + 2.0),
                _ => !watch.stop_requested,
            };
            job.native["end_state"] = json!(state);
            job.native["elapsed_s"] = json!(watch.last_elapsed_s);
            if let Some((time, reason)) = &trip {
                job.status = "error";
                job.error = Some(format!("Automatic stop at {time}: {reason}"));
            } else if watch.stop_requested || !finished {
                job.status = "stopped";
            } else {
                job.status = "completed";
            }
            job.program = None;
        }
    }

    fn cleanup(&self) -> &'static str {
        let Some(sent) = self.api.as_ref().and_then(|api| api.reset_requested) else {
            return "not_required";
        };
        // A dropped link or an old Reset sample cannot verify a new stop.
        if self.fresh_reading()
            && self.latest_at.is_some_and(|at| at > sent)
            && self.state() == RunState::Reset
            && self.latest.as_ref().is_some_and(|s| s.mv == Some(0.0))
        {
            "verified"
        } else {
            "pending"
        }
    }

    fn phase(&self) -> &'static str {
        match self.link {
            Link::Disconnected => "disconnected",
            Link::Connecting => "connecting",
            Link::Connected { .. } if self.busy.is_some() => "busy",
            Link::Connected { .. } if self.latest.is_none() => "connecting",
            Link::Connected { .. } => match self.state() {
                RunState::Reset => "idle",
                RunState::Hold => "hold",
                RunState::End => "end",
                s if s.is_operating() => "running",
                _ => "unknown",
            },
        }
    }

    fn api_busy(&self) -> bool {
        self.busy.is_some()
            || matches!(self.link, Link::Connecting)
            || self.state().is_operating()
            || self.api.as_ref().is_some_and(Api::pending_tag)
    }

    fn dispatch(&mut self, method: &str, body: &Value) -> Outcome {
        match method {
            "describe" => Ok(self.api_describe()),
            "status" => Ok(self.api_status(body)),
            "config" => Ok(self.api_config()),
            "result" => {
                let id = body["job_id"].as_str().unwrap_or_default();
                let cleanup = self.cleanup();
                let api = self.api.as_ref().expect("api");
                match api.jobs.iter().find(|j| j.id == id) {
                    Some(job) => Ok(Api::receipt(job, cleanup)),
                    None => fail("unknown_job", "Unknown or expired job"),
                }
            }
            "acquire" => self.api_acquire(body),
            "heartbeat" => {
                self.check_lease(body)?;
                if let Some(o) = self.api.as_mut().and_then(|a| a.owner.as_mut()) {
                    o.seen = Instant::now();
                }
                Ok(json!({"lease_timeout_seconds": LEASE_TIMEOUT.as_secs_f64()}))
            }
            "release" => self.api_release(body),
            "stop" => {
                if body.get("job_id").is_some() {
                    return fail(
                        "invalid_request",
                        "Anneal Stop targets furnace A. Omit job_id.",
                    );
                }
                self.fresh_request(body)?;
                if !self.connected() {
                    return fail("invalid_request", "Not connected");
                }
                let id = self.api_reset_job();
                let api = self.api.as_ref().expect("api");
                let job = api.jobs.iter().find(|j| j.id == id).expect("job");
                Ok(Api::receipt(job, "pending"))
            }
            "connect" | "disconnect" | "set_recipe" | "write" | "select" | "start_log"
            | "stop_log" | "run" => {
                self.check_lease(body)?;
                self.fresh_request(body)?;
                if let Some(o) = self.api.as_mut().and_then(|a| a.owner.as_mut()) {
                    o.seen = Instant::now();
                }
                self.mutate(method, body)
            }
            _ => fail(
                "unsupported",
                format!("Unsupported method control.{method}"),
            ),
        }
    }

    fn api_describe(&self) -> Value {
        let info = self.info();
        common::describe(
            APPLICATION,
            env!("CARGO_PKG_VERSION"),
            API_VERSION,
            METHODS,
            json!({
                "stop_requires_lease": false,
                "stop_on_disconnect_default": true,
                "heartbeat_seconds": HEARTBEAT_S,
                "lease_timeout_seconds": LEASE_TIMEOUT.as_secs_f64(),
                "run_requires": ["equipment_checked=true", "program stopped (controller Reset)", "auto-stop on", "selected program verified in editor"],
                "sp_jump_check": format!("run is refused when the editor's program would jump the SP more than {SP_JUMP_WARN} above the PV, unless allow_sp_jump=true"),
                "auto_reset": self.prefs.auto_reset,
                "auto_reset_changeable": false,
                "sp_limit": self.prefs.max_sp,
                "not_observed": ["HEAT switch", "cooling water", "gas", "door"],
            }),
            json!({
                "unit": info.unit_label(),
                "programs": info.program_count,
                "segments_per_program": info.segments_per_program,
                "time_unit": info.time_unit.label(),
                "pv_start": info.pv_start.label(),
                "operations": {
                    "connect": {"simulation": "optional bool; default follows the GUI setting"},
                    "set_recipe": {"recipe": "recipe object or kohdalab-anneal-recipe document"},
                    "write": {"program": "1..programs", "select": "bool, default true"},
                    "select": {"program": "1..programs"},
                    "run": {"equipment_checked": "must be true", "allow_sp_jump": "bool, default false"},
                    "stop": "emergency stop (controller Reset); no lease required",
                },
            }),
        )
    }

    fn api_status(&self, body: &Value) -> Value {
        let api = self.api.as_ref().expect("api");
        let mine = api
            .owner
            .as_ref()
            .is_some_and(|o| body["client_id"].as_str() == Some(o.client.as_str()));
        let ownership = json!({
            "owned": api.owner.is_some(),
            "mine": mine,
            "controller": if api.owner.is_some() { "api" } else { "gui" },
        });
        let s = self.latest.as_ref();
        let info = self.info();
        let native = json!({
            "connected": self.connected(),
            "simulated": matches!(self.link, Link::Connected { simulated: true, .. }),
            "busy_text": self.busy,
            "run_state": s.map(|s| s.run_state.label()),
            "pv": s.and_then(|s| s.pv),
            "sp": s.and_then(|s| s.sp),
            "mv": s.and_then(|s| s.mv),
            "program": s.and_then(|s| s.program),
            "segment": s.and_then(Snapshot::panel_step),
            "model":info.model,
            "stored_programs":self.stored,
            "segment_remaining_s": s.and_then(|s| s.segment_remaining_s),
            "program_elapsed_s": s.and_then(|s| s.program_elapsed_s),
            "alarms_on": s.map(|s| s.alarms_text()),
            "es100_diagnostics": s.filter(|s|s.es100).map(|s|s.diagnostics),
            "input_error": s.map(|s| s.input_error()),
            "alarms": self.alarms.map(|a| a.iter().map(|a| json!({
                "type": a.kind_label(),
                "condition": a.condition(&info),
                "over_temperature": a.is_over_temperature(),
            })).collect::<Vec<_>>()),
            "trip": self.trip.as_ref().map(|(t, r)| json!({"time": t, "reason": r})),
            "heating_warning": self.stall,
            "logging": self.logging.as_ref().map(|p| p.display().to_string()),
            "log_rows": self.log_rows,
            "auto_reset": self.prefs.auto_reset,
            "sp_limit": self.prefs.max_sp,
            "editor": {
                "name": self.recipe.name,
                "summary": self.summary(&info),
                "dirty": self.dirty,
                "sp_jump_warning": self.jump_note(&info),
            },
        });
        common::status(
            self.phase(),
            self.api_busy(),
            ownership,
            self.cleanup(),
            native,
        )
    }

    fn api_config(&self) -> Value {
        json!({
            "prefs": {
                "simulation": self.simulation(),
                "poll_interval_s": self.prefs.interval_s,
                "sp_limit": self.prefs.max_sp,
                "auto_reset": self.prefs.auto_reset,
                "log_dir": self.prefs.log_dir.display().to_string(),
            },
            "recipe": self.recipe,
        })
    }

    fn api_acquire(&mut self, body: &Value) -> Outcome {
        let client = body["client_id"].as_str().unwrap_or_default().to_owned();
        if uuid::Uuid::parse_str(&client).is_err() {
            return fail("invalid_request", "client_id must be a UUID");
        }
        self.fresh_request(body)?;
        let stop_on_disconnect = match body.get("stop_on_disconnect") {
            None => true,
            Some(v) => v.as_bool().ok_or((
                "invalid_request",
                "stop_on_disconnect must be boolean".to_string(),
            ))?,
        };
        if self.confirm.is_some() {
            return fail("busy", "A confirmation dialog is open in the GUI");
        }
        let api = self.api.as_mut().expect("api");
        if api.revoked.contains(&client) {
            return fail(
                "revoked",
                "This client's control was revoked; create a new client",
            );
        }
        if let Some(owner) = &api.owner
            && owner.client != client
        {
            return fail("ownership", "Another client controls the GUI");
        }
        let lease = uuid::Uuid::new_v4().to_string();
        api.owner = Some(Owner {
            client,
            lease: lease.clone(),
            seen: Instant::now(),
            stop_on_disconnect,
        });
        self.note(Level::Info, "API client took control of the GUI");
        Ok(json!({
            "lease": lease,
            "heartbeat_seconds": HEARTBEAT_S,
            "lease_timeout_seconds": LEASE_TIMEOUT.as_secs_f64(),
            "stop_on_disconnect": stop_on_disconnect,
        }))
    }

    fn api_release(&mut self, body: &Value) -> Outcome {
        self.check_lease(body)?;
        let operating = self.state().is_controlling();
        let owner = self
            .api
            .as_mut()
            .and_then(|a| a.owner.take())
            .expect("owner");
        let cleanup = if owner.stop_on_disconnect && operating {
            self.note(Level::Warn, "API client released control: program stopped");
            self.api_reset();
            "pending"
        } else {
            self.note(Level::Info, "API client released control");
            "not_required"
        };
        Ok(json!({"released": true, "cleanup": cleanup}))
    }

    fn check_lease(&self, body: &Value) -> Result<(), (&'static str, String)> {
        let api = self.api.as_ref().expect("api");
        let client = body["client_id"].as_str().unwrap_or_default();
        if api.revoked.contains(client) {
            return fail(
                "revoked",
                "Control was revoked (lease expired or taken by the GUI)",
            );
        }
        match &api.owner {
            Some(o) if o.client == client && body["lease"].as_str() == Some(o.lease.as_str()) => {
                Ok(())
            }
            Some(_) => fail("ownership", "Another client controls the GUI"),
            None => fail("invalid_lease", "Acquire control first"),
        }
    }

    fn fresh_request(&mut self, body: &Value) -> Result<(), (&'static str, String)> {
        let Some(id) = body["request_id"].as_str() else {
            return fail("invalid_request", "Mutations need a request_id UUID");
        };
        if uuid::Uuid::parse_str(id).is_err() {
            return fail("invalid_request", "request_id must be a UUID");
        }
        let api = self.api.as_mut().expect("api");
        if api.used.iter().any(|u| u == id) {
            return fail("request_id_conflict", "request_id was already used");
        }
        api.used.push_back(id.to_owned());
        while api.used.len() > REQUEST_ID_LIMIT {
            api.used.pop_front();
        }
        Ok(())
    }

    /// Queue a worker request as a job; returns its id.
    fn tagged(&mut self, kind: &'static str, request: Request, native: Value) -> String {
        let api = self.api.as_mut().expect("api");
        let tag = api.next_tag;
        api.next_tag += 1;
        let id = uuid::Uuid::new_v4().to_string();
        api.push_job(Job {
            id: id.clone(),
            kind,
            status: "running",
            tag: Some(tag),
            await_sample: matches!(kind, "write" | "select" | "run"),
            error: None,
            linked: None,
            native,
            program: None,
        });
        self.worker.send(Request::Tagged(tag, Box::new(request)));
        id
    }

    fn api_reset_job(&mut self) -> String {
        self.api_reset();
        let id = uuid::Uuid::new_v4().to_string();
        self.api.as_mut().expect("api").push_job(Job {
            id: id.clone(),
            kind: "stop",
            status: "completed",
            tag: None,
            await_sample: false,
            error: None,
            linked: None,
            native: json!({"sent": "Reset"}),
            program: None,
        });
        id
    }

    fn ensure_idle(&self, needs_reset: bool) -> Result<(), (&'static str, String)> {
        if !self.connected() {
            return fail("invalid_request", "Not connected");
        }
        if self.busy.is_some()
            || self.pending_run.is_some()
            || self.api.as_ref().is_some_and(Api::pending_tag)
        {
            return fail("busy", "The controller is busy");
        }
        if self.confirm.is_some() {
            return fail("busy", "A confirmation dialog is open in the GUI");
        }
        if needs_reset && self.state() != RunState::Reset {
            return fail(
                "safety",
                format!(
                    "Needs the program stopped (now {})",
                    state_text(self.state())
                ),
            );
        }
        Ok(())
    }

    fn program_arg(&self, body: &Value) -> Result<u8, (&'static str, String)> {
        let count = self.info().program_count as u64;
        match body["program"].as_u64() {
            Some(n) if (1..=count).contains(&n) => Ok(n as u8),
            _ => fail("range", format!("program must be 1–{count}")),
        }
    }

    fn mutate(&mut self, method: &str, body: &Value) -> Outcome {
        let cleanup = self.cleanup();
        let id = match method {
            "connect" => {
                if !matches!(self.link, Link::Disconnected) {
                    return fail("invalid_request", "Already connected or connecting");
                }
                let simulation = match body.get("simulation") {
                    None | Some(Value::Null) => self.simulation(),
                    Some(v) => v
                        .as_bool()
                        .ok_or(("invalid_request", "simulation must be boolean".to_string()))?,
                };
                let simulation = simulation || self.force_simulation;
                if let Some(reason) = self.connection_problem(simulation) {
                    return fail("invalid_request", reason);
                }
                let source = self.connection_source(simulation);
                self.link = Link::Connecting;
                self.tagged(
                    "connect",
                    Request::Connect {
                        source,
                        node: self.prefs.node,
                    },
                    json!({"simulation": simulation}),
                )
            }
            "disconnect" => {
                if self.state().is_controlling() {
                    return fail("safety", "Stop the program before disconnecting");
                }
                self.tagged("disconnect", Request::Disconnect, json!({}))
            }
            "set_recipe" => return self.api_set_recipe(body),
            "write" => {
                self.ensure_idle(true)?;
                let n = self.program_arg(body)?;
                let select = body
                    .get("select")
                    .map_or(Some(true), Value::as_bool)
                    .ok_or(("invalid_request", "select must be boolean".to_string()))?;
                let info = self.info();
                let issues = self.recipe.validate(&info, &self.limits());
                if let Some(issue) = issues.first() {
                    return fail(
                        "validation",
                        format!("Recipe is not valid: {}", issue.message),
                    );
                }
                let selected = self.latest.as_ref().and_then(|s| s.program);
                let jump = self.jump_note(&info);
                self.tagged(
                    "write",
                    Request::WriteProgram {
                        create: false,
                        number: n,
                        recipe: self.recipe.clone(),
                        limits: self.limits(),
                        select_after: select && selected != Some(n as i32),
                    },
                    json!({"program": n, "select": select, "sp_jump_warning": jump}),
                )
            }
            "select" => {
                self.ensure_idle(true)?;
                let n = self.program_arg(body)?;
                self.tagged("select", Request::SelectProgram(n), json!({"program": n}))
            }
            "start_log" => {
                if !self.connected() {
                    return fail("invalid_request", "Not connected");
                }
                if self.logging.is_some() {
                    return fail("invalid_request", "Already logging");
                }
                let now = OffsetDateTime::now_utc().to_offset(self.offset);
                let path = self.log_path(now);
                self.tagged(
                    "start_log",
                    Request::StartLog(path.clone()),
                    json!({"path": path.display().to_string()}),
                )
            }
            "stop_log" => {
                if self.logging.is_none() {
                    return fail("invalid_request", "Not logging");
                }
                self.tagged("stop_log", Request::StopLog, json!({}))
            }
            "run" => return self.api_run(body),
            _ => {
                return fail(
                    "unsupported",
                    format!("Unsupported method control.{method}"),
                );
            }
        };
        let api = self.api.as_ref().expect("api");
        let job = api.jobs.iter().find(|j| j.id == id).expect("job");
        Ok(Api::receipt(job, cleanup))
    }

    fn api_set_recipe(&mut self, body: &Value) -> Outcome {
        if self.busy.is_some() || self.pending_run.is_some() {
            return fail("busy", "The controller is busy");
        }
        if self.confirm.is_some() {
            return fail("busy", "A confirmation dialog is open in the GUI");
        }
        let info = self.info();
        let value = &body["recipe"];
        let recipe_value = if value.get("format").is_some() {
            if value["format"].as_str() != Some(recipe_file::FORMAT) {
                return fail("validation", "Unknown recipe document format");
            }
            if let Some(unit) = value["unit"].as_str()
                && unit != info.unit_label()
            {
                return fail(
                    "validation",
                    format!(
                        "Recipe unit {unit} differs from the controller's {}",
                        info.unit_label()
                    ),
                );
            }
            value["recipe"].clone()
        } else {
            value.clone()
        };
        let recipe: Recipe = serde_json::from_value(recipe_value)
            .map_err(|e| ("validation", format!("Invalid recipe: {e}")))?;
        let issues = recipe.validate(&info, &self.limits());
        if !issues.is_empty() {
            let text: Vec<String> = issues.iter().map(|i| i.message.clone()).collect();
            return fail(
                "validation",
                format!("Recipe is not valid: {}", text.join("; ")),
            );
        }
        self.recipe = recipe;
        self.origin = Origin::New;
        self.dirty = true;
        self.file_name.clear();
        self.note(
            Level::Info,
            format!("API set the editor recipe “{}”", self.recipe.name),
        );
        let start = info.pv_start.start_sp(&self.recipe, self.reset_pv());
        Ok(json!({
            "summary": self.summary(&info),
            "profile": self.recipe.profile(start),
            "sp_jump_warning": self.jump_note(&info),
        }))
    }

    fn api_run(&mut self, body: &Value) -> Outcome {
        self.ensure_idle(true)?;
        if body["equipment_checked"].as_bool() != Some(true) {
            return fail(
                "safety",
                "Check cooling water, gas flow, the sample and the over-temperature protection, then pass equipment_checked=true",
            );
        }
        if !self.prefs.auto_reset {
            return fail(
                "safety",
                "Auto-stop is off in the GUI Settings; the API runs only with it on",
            );
        }
        let info = self.info();
        let selected = self.latest.as_ref().and_then(|s| s.program);
        let editor_is_selected = matches!(self.origin, Origin::Loaded(n) | Origin::Written(n)
            if Some(n as i32) == selected)
            && !self.dirty;
        if !editor_is_selected {
            return fail("safety", "Load or verify the selected program before Run");
        }
        let Some(number) = selected.and_then(|v| u8::try_from(v).ok()) else {
            return fail("safety", "No selected program");
        };
        if let Some(reason) = self.run_block(number) {
            return fail("safety", reason);
        }
        if let Some(jump) = self.jump_note(&info)
            && body["allow_sp_jump"].as_bool() != Some(true)
        {
            return fail(
                "safety",
                format!("{jump} Pass allow_sp_jump=true to run anyway."),
            );
        }
        let expected_s = Some(self.recipe.total_seconds());
        self.trip = None;
        self.last_run = None;
        let program_id = uuid::Uuid::new_v4().to_string();
        let run_id = self.tagged(
            "run",
            Request::RunReviewed {
                number,
                recipe:self.recipe.clone(),
                limit:self.prefs.max_sp,
                require_log:self.logging.is_some()
            },
            json!({"program": selected, "logging": self.logging.as_ref().map(|p| p.display().to_string())}),
        );
        let api = self.api.as_mut().expect("api");
        api.reset_requested = None;
        api.job(&run_id).expect("job").linked = Some(program_id.clone());
        api.push_job(Job {
            id: program_id,
            kind: "program",
            status: "running",
            tag: None,
            await_sample: false,
            error: None,
            linked: None,
            native: json!({"program": selected, "expected_s": expected_s}),
            program: Some(ProgramWatch {
                acked_at: None,
                seen_operating: false,
                expected_s,
                last_elapsed_s: None,
                stop_requested: false,
            }),
        });
        let job = api.jobs.iter().find(|j| j.id == run_id).expect("job");
        Ok(Api::receipt(job, "not_required"))
    }

    /// Banner shown while an API client controls the GUI.
    pub(super) fn api_banner(&mut self, ui: &mut egui::Ui) {
        let Some(label) = self.api.as_ref().and_then(Api::owner_label) else {
            return;
        };
        let mut reset = false;
        let mut take = false;
        egui::Frame::new()
            .fill(Color32::from_rgb(0x2a, 0x22, 0x3a))
            .stroke(Stroke::new(1.0_f32, PROFILE_COLOR))
            .corner_radius(8)
            .inner_margin(egui::Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new("API CONTROL").strong().color(PROFILE_COLOR));
                    ui.label(
                        RichText::new(format!("client {label} · GUI inputs are locked · Emergency stop stays available"))
                            .color(MUTED),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        take = ui.button("Take control").on_hover_text("End the client's control without stopping the program").clicked();
                        reset = ui
                            .add_enabled(self.connected(), stop_button("Stop"))
                            .clicked();
                    });
                });
            });
        if reset {
            self.api_reset();
        }
        if take {
            self.take_control();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptor_is_private_and_removed_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::in_directory(dir.path().into(), Arc::new(|| {})).unwrap();
        let path = server.endpoint().to_path_buf();
        let d: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(d["application"], APPLICATION);
        assert_eq!(d["control_protocol"], 1);
        assert_eq!(d["host"], "127.0.0.1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0);
        }
        drop(server);
        assert!(!path.exists());
    }

    #[test]
    fn wrong_token_is_rejected_before_the_gui() {
        let dir = tempfile::tempdir().unwrap();
        let server = Server::in_directory(dir.path().into(), Arc::new(|| {})).unwrap();
        let d: Value = serde_json::from_slice(&std::fs::read(server.endpoint()).unwrap()).unwrap();
        let mut peer =
            TcpStream::connect(("127.0.0.1", d["port"].as_u64().unwrap() as u16)).unwrap();
        peer.write_all(b"{\"control_protocol\":1,\"method\":\"control.status\",\"token\":\"wrong-token-wrong-token\"}\n").unwrap();
        let mut text = String::new();
        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let _ = peer.read_to_string(&mut text);
        let v: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "authentication");
        assert!(server.next().is_none());
    }
}
