#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! KohdaLab Anneal desktop app.

mod control;
mod theme;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui::{self, Align, Color32, Layout, RichText, Stroke, Vec2};
use egui_plot::{Legend, Line, LineStyle, Plot, PlotPoints, Points};
use kohdalab_anneal::e5ar::{
    self, Alarm, ControllerInfo, Recipe, RunCommand, RunState, SafetyLimits, Segment, TimeUnit,
};
use kohdalab_anneal::monitor::Snapshot;
use kohdalab_anneal::recipe_file;
use kohdalab_anneal::safety::{OVERSHOOT_MARGIN, PEAK_MARGIN};
use kohdalab_anneal::worker::{self, Event, Level, Request, Source, WorkerHandle};
use kohdalab_anneal::{es100_control, logger};
use serde::{Deserialize, Serialize};
use theme::*;
use time::{OffsetDateTime, UtcOffset};

const HISTORY_LIMIT: usize = 200_000;
const PREFS_SETTLE: Duration = Duration::from_millis(400);
const LEFT_WIDTH: f32 = 320.0;
const RIGHT_WIDTH: f32 = 320.0;
const TOGGLE_WIDTH: f32 = 34.0;
/// Below this inner width the Program card stacks Run and Log under the form.
/// Below this window width the right rail starts hidden (its toggle still opens it).
const AUTO_HIDE_RIGHT: f32 = 1320.0;

fn main() -> eframe::Result<()> {
    // Read the local offset before any thread starts (required on Linux).
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("kohdalab-anneal {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let simulate = args.iter().any(|a| a == "--simulate");
    // --gui-api: serve KohdaLab Control Protocol 1 on loopback (opt-in).
    let gui_api = args.iter().any(|a| a == "--gui-api");
    let flag = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .map(PathBuf::from)
    };
    // Capture hooks save a PNG of the window and exit.
    // --demo-capture: simulator only; loads and runs program 1. Never opens hardware.
    // --usb-capture: connects to the rear USB bridge and only reads (loads the
    //   controller's selected program); it sends no Run, write or select.
    let capture = flag("--demo-capture")
        .map(|p| (p, false))
        .or_else(|| flag("--usb-capture").map(|p| (p, true)));
    let mila = args.iter().any(|a| a == "--mila-3000");
    if mila && matches!(capture, Some((_, true))) {
        eprintln!("MILA-3000 does not support --usb-capture");
        std::process::exit(2);
    }
    // --size WxH sets the initial window size (used for capture checks).
    let size = args
        .iter()
        .position(|a| a == "--size")
        .and_then(|i| args.get(i + 1))
        .and_then(|v| v.split_once('x'))
        .and_then(|(w, h)| Some([w.parse::<f32>().ok()?, h.parse::<f32>().ok()?]))
        .unwrap_or([1440.0, 880.0]);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("KohdaLab Anneal")
            .with_app_id("kohdalab-anneal")
            .with_inner_size(size)
            .with_min_inner_size([1180.0, 700.0])
            .with_icon(app_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "KohdaLab Anneal",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let demo = matches!(capture, Some((_, false)));
            let mut app = if demo {
                App::from_prefs(cc.egui_ctx.clone(), offset, true, Prefs::default())
            } else {
                match Prefs::load(simulate || capture.is_some()) {
                    Ok(prefs) => App::from_prefs(cc.egui_ctx.clone(), offset, simulate, prefs),
                    Err(error) => return Ok(Box::new(ConfigError(error))),
                }
            };
            if mila || capture.is_some() {
                if capture.is_some() {
                    app.prefs.es100 = mila;
                }
                if mila {
                    if demo {
                        app.prefs.program = 24;
                    }
                    app.device_open = true;
                    app.collapsed = false;
                }
            }
            if let Some((path, usb)) = capture.clone() {
                app.start_capture(&cc.egui_ctx, path, usb);
            }
            if gui_api {
                let ctx = cc.egui_ctx.clone();
                match control::Server::start(std::sync::Arc::new(move || ctx.request_repaint())) {
                    Ok(server) => {
                        app.note(
                            Level::Info,
                            format!("GUI API on: {}", server.endpoint().display()),
                        );
                        app.api = Some(control::Api::new(server));
                    }
                    Err(e) => app.note(Level::Error, format!("GUI API could not start: {e}")),
                }
            }
            Ok(Box::new(app))
        }),
    )
}

struct ConfigError(String);
impl eframe::App for ConfigError {
    fn ui(&mut self, root: &mut egui::Ui, _: &mut eframe::Frame) {
        egui::CentralPanel::default().show_inside(root, |ui| {
            ui.heading("Cannot load KohdaLab Anneal settings");
            ui.label(&self.0);
            ui.label("Check the file and permissions, then restart. No furnace was connected.");
        });
    }
}

// ------------------------------------------------------------ preferences

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Prefs {
    /// Operator intent only. The app cannot sense or switch mains power.
    parked: bool,
    es100: bool,
    serial_port: String,
    /// Furnace name shown on its card and in the log (`A`, `B`, `C`).
    name: String,
    /// USB port of this furnace's bridge (`kohdalab-anneal-cli usb`); empty
    /// opens the only bridge.
    port: String,
    /// The user's label for this furnace, e.g. "MILA-5000 north".
    label: String,
    /// Show every furnace's run plot side by side (kept in furnace A's settings).
    side_by_side: bool,
    /// Furnaces B and C (only in the first furnace's settings).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stations: Vec<Prefs>,
    simulation: bool,
    sim_speed: f64,
    node: u8,
    interval_s: f64,
    max_sp: f64,
    /// Reset automatically on over-temperature alarm, input error or PV far
    /// above the SP limit.
    auto_reset: bool,
    log_dir: PathBuf,
    recipe_dir: PathBuf,
    program: u8,
}

/// The user's home: `HOME`, or `USERPROFILE` on Windows.
fn home() -> PathBuf {
    kohdalab_control_protocol::paths::home_directory().unwrap_or_else(|_| PathBuf::from("."))
}

/// `~/.kohdalab/anneal`, as in the other KohdaLab apps (`%USERPROFILE%` on Windows).
fn app_root() -> PathBuf {
    kohdalab_control_protocol::paths::AppPaths::for_app("anneal")
        .map(|p| p.root().to_path_buf())
        .unwrap_or_else(|_| home().join(".kohdalab").join("anneal"))
}

/// Where 0.1.0 kept logs and recipes by default.
fn legacy_documents() -> PathBuf {
    home().join("Documents").join("KohdaLab Anneal")
}

/// Where 0.1.0 kept its settings.
fn legacy_prefs_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".config"));
    base.join("kohdalab-anneal").join("settings.json")
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            parked: false,
            es100: false,
            serial_port: String::new(),
            name: "A".into(),
            port: String::new(),
            label: String::new(),
            side_by_side: false,
            stations: Vec::new(),
            simulation: false,
            sim_speed: 20.0,
            node: 1,
            interval_s: 1.0,
            max_sp: 1000.0,
            auto_reset: true,
            log_dir: app_root().join("results"),
            recipe_dir: app_root().join("recipes"),
            program: 1,
        }
    }
}

fn prefs_path() -> PathBuf {
    app_root()
        .join("config")
        .join(if std::env::args().any(|a| a == "--mila-3000") {
            "mila-3000.json"
        } else if std::env::args().any(|a| a == "--multi-furnace") {
            "multi-furnace.json"
        } else {
            "config.json"
        })
}

impl Prefs {
    fn model(&self) -> &'static str {
        if self.es100 { "MILA-3000" } else { "MILA-5000" }
    }
    fn assigned_port(&self) -> &str {
        if self.es100 {
            &self.serial_port
        } else {
            &self.port
        }
    }

    fn multi_defaults() -> Self {
        Self {
            stations: vec![
                Self {
                    name: "B".into(),
                    es100: true,
                    ..Default::default()
                },
                Self {
                    name: "C".into(),
                    parked: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    fn read(path: &Path) -> std::io::Result<Self> {
        let bytes = std::fs::read(path)?;
        let prefs: Self = serde_json::from_slice(&bytes)?;
        if prefs.stations.len() >= MAX_STATIONS
            || prefs.stations.iter().any(|s| !s.stations.is_empty())
            || std::iter::once(&prefs).chain(&prefs.stations).any(|s| {
                s.interval_s <= 0.0
                    || Duration::try_from_secs_f64(s.interval_s).is_err()
                    || s.sim_speed <= 0.0
            })
        {
            return Err(std::io::Error::other(
                "Invalid furnace list or sampling settings",
            ));
        }
        Ok(prefs)
    }

    fn load(isolated: bool) -> Result<Self, String> {
        let path = prefs_path();
        let load = || -> std::io::Result<Self> {
            match Self::read(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                result => return result,
            }
            if path.ends_with("multi-furnace.json") {
                return Ok(Self::multi_defaults());
            }
            if path.ends_with("mila-3000.json") {
                return Ok(Self {
                    es100: true,
                    ..Default::default()
                });
            }
            if isolated {
                return Ok(Self::default());
            }
            let prefs = match Self::read(&legacy_prefs_path()) {
                Ok(old) => old.migrated(&legacy_documents(), &Self::default()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
                Err(e) => return Err(std::io::Error::other(format!("Legacy settings: {e}"))),
            };
            prefs.persist(&path, true)?;
            Self::read(&path)
        };
        load().map_err(|e| format!("{} — {e}", path.display()))
    }

    /// Folders still at their 0.1.0 defaults move to the new defaults;
    /// folders the user chose stay.
    fn migrated(mut self, old_documents: &Path, defaults: &Self) -> Self {
        if self.log_dir == old_documents.join("logs") {
            self.log_dir = defaults.log_dir.clone();
        }
        if self.recipe_dir == old_documents.join("recipes") {
            self.recipe_dir = defaults.recipe_dir.clone();
        }
        self
    }

    fn persist(&self, path: &Path, create_only: bool) -> std::io::Result<()> {
        let dir = path
            .parent()
            .ok_or_else(|| std::io::Error::other("Missing config directory"))?;
        std::fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(&mut tmp, self)?;
        tmp.as_file().sync_all()?;
        if create_only {
            if let Err(e) = tmp.persist_noclobber(path)
                && e.error.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(e.error);
            }
        } else {
            tmp.persist(path).map_err(|e| e.error)?;
        }
        Ok(())
    }
}

/// Configuration observed on the MILA-5000 (2026-12-10); used for editing while
/// disconnected and replaced by the controller's own values on connect.
fn assumed_info() -> ControllerInfo {
    ControllerInfo {
        model: "E5AR-T".into(),
        version: 0x103,
        input_type: 2,
        fahrenheit: false,
        decimals: 1,
        segments_per_program: 16,
        program_count: 16,
        time_unit: TimeUnit::MinutesSeconds,
        rate_mode: false,
        ramp_time_unit: 0,
        pv_start: e5ar::PvStart::Sp,
    }
}

// ------------------------------------------------------------ state

enum Link {
    Disconnected,
    Connecting,
    Connected { label: String, simulated: bool },
}

#[derive(Clone, PartialEq)]
enum Origin {
    New,
    Loaded(u8),
    Written(u8),
    File(PathBuf),
}

const RUN_CHECKS: [&str; 6] = [
    "Furnace, program, targets and times match the sample",
    "Cooling water is flowing and the gas is set",
    "Sample is in place and the chamber is closed",
    "Over-temperature protection and interlocks are enabled",
    "Panel alarms and the HEAT switch have been checked",
    "I will stay at the furnace throughout the run",
];
type RunChecks = [bool; RUN_CHECKS.len()];
const UNCHECKED: RunChecks = [false; RUN_CHECKS.len()];

fn checklist_ready(ready: bool, checks: &RunChecks) -> bool {
    ready && checks.iter().all(|&checked| checked)
}

enum Confirm {
    Write(u8),
    Create(u8),
    /// Run this program; the controller is switched to it first if needed.
    Run(u8, RunChecks),
    /// Discard unsaved editor changes for an empty recipe.
    New,
    /// Discard unsaved editor changes and show this program.
    Switch(u8),
    /// Discard unsaved editor changes and open this recipe file.
    Open(PathBuf),
}

struct Message {
    /// Furnace (name, index) when more than one is configured.
    station: Option<(String, usize)>,
    time: String,
    level: Level,
    text: String,
}

struct Station {
    stored: Vec<(u8, u8)>,
    worker: WorkerHandle,
    prefs: Prefs,
    saved_prefs: Prefs,
    link: Link,
    info: Option<ControllerInfo>,
    busy: Option<String>,
    progress: Option<(usize, usize, String)>,
    latest: Option<Snapshot>,
    history: VecDeque<Snapshot>,
    run_start: Option<f64>,
    /// Last finished run (start, end), shown in the center plot until the
    /// next Run or Clear.
    last_run: Option<(f64, f64)>,
    /// How the last run ended, e.g. "completed 18:47" or "stopped 18:44".
    last_run_note: Option<String>,
    /// PV when the program started (segment 1 ramps from it: PV start).
    run_start_pv: f64,
    logging: Option<PathBuf>,
    log_rows: u64,
    recipe: Recipe,
    origin: Origin,
    dirty: bool,
    confirm: Option<Confirm>,
    /// Alarm 1–4 settings read on connect.
    alarms: Option<[Alarm; 4]>,
    /// Last automatic stop (time, reason), shown until the next Run.
    trip: Option<(String, String)>,
    /// Heating-not-responding warning from the worker.
    stall: Option<String>,
    /// Heating with output at 0 % (possible stuck lamp power).
    runaway: Option<String>,
    /// Lost contact; the worker is reconnecting.
    reconnecting: Option<String>,
    /// Run sent after the controller reports this program selected (in
    /// Reset); given up after `PENDING_RUN_TIMEOUT`.
    pending_run: Option<(u8, std::time::Instant)>,
    /// Pending preference change: saved and applied once editing settles.
    prefs_changed_at: Option<std::time::Instant>,
    /// Connection settings are independent of the measurement details.
    device_open: bool,
    preview_profile: bool,
    /// Recipe folder the recipe path last followed (see `follow_recipe_dir`).
    recipe_dir_seen: PathBuf,
    /// When the latest sample arrived (LIVE vs STALE).
    latest_at: Option<std::time::Instant>,
    file_name: String,
    recipe_path: PathBuf,
    start_log_on_run: bool,
    /// The card's details (SP/MV, alarms) are hidden.
    collapsed: bool,
}

struct App {
    offset: UtcOffset,
    messages: VecDeque<Message>,
    /// Runtime-only simulation from --simulate or --demo-capture; never saved.
    force_simulation: bool,
    /// KohdaLab Control Protocol 1 server (`--gui-api`).
    api: Option<control::Api>,
    left_collapsed: bool,
    /// None follows the window width; a click on the toggle makes it explicit.
    right_collapsed: Option<bool>,
    capture: Option<Capture>,
    /// Up to `MAX_STATIONS` furnaces; the panels show `stations[sel]`.
    stations: Vec<Station>,
    sel: usize,
    /// "Remove this furnace" was clicked on the selected card.
    remove_pending: Option<usize>,
    /// Settings card expanded.
    settings_open: bool,
    /// The centre panel (program bar, plot, steps) is shown. Hiding it only
    /// changes the view: runs, logging and the worker are untouched.
    center_open: bool,
}

const MAX_STATIONS: usize = 3;

/// `a` moved toward `b` by `t` (0–1), opaque.
fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Card and log colour of furnace `i`.
fn station_color(i: usize) -> Color32 {
    [AMBER, PURPLE, TEAL][i % 3]
}

impl std::ops::Deref for App {
    type Target = Station;
    fn deref(&self) -> &Station {
        &self.stations[self.sel]
    }
}

impl std::ops::DerefMut for App {
    fn deref_mut(&mut self) -> &mut Station {
        &mut self.stations[self.sel]
    }
}

impl Station {
    fn new(ctx: &egui::Context, offset: UtcOffset, mut prefs: Prefs) -> Self {
        prefs.stations.clear();
        let repaint = ctx.clone();
        let worker = worker::spawn(offset, move || repaint.request_repaint());
        worker.send(Request::SetInterval(Duration::from_secs_f64(
            prefs.interval_s,
        )));
        worker.send(guard_request(&prefs));
        let recipe_path = prefs.recipe_dir.join("recipe.anneal.json");
        Self {
            worker,
            stored: Vec::new(),
            saved_prefs: prefs.clone(),
            prefs,
            link: Link::Disconnected,
            info: None,
            busy: None,
            progress: None,
            latest: None,
            latest_at: None,
            history: VecDeque::new(),
            run_start: None,
            last_run: None,
            last_run_note: None,
            run_start_pv: 25.0,
            logging: None,
            log_rows: 0,
            recipe: Recipe {
                name: "New recipe".into(),
                ..Recipe::default()
            },
            origin: Origin::New,
            dirty: false,
            confirm: None,
            alarms: None,
            trip: None,
            stall: None,
            runaway: None,
            reconnecting: None,
            pending_run: None,
            prefs_changed_at: None,
            device_open: false,
            preview_profile: false,
            recipe_dir_seen: PathBuf::new(),
            file_name: String::new(),
            recipe_path,
            start_log_on_run: true,
            collapsed: true,
        }
    }
}

struct Capture {
    path: PathBuf,
    started: std::time::Instant,
    step: u8,
    usb: bool,
    stage: String,
}

impl App {
    fn from_prefs(ctx: egui::Context, offset: UtcOffset, simulate: bool, mut prefs: Prefs) -> Self {
        let others: Vec<Prefs> = std::mem::take(&mut prefs.stations);
        let stations = std::iter::once(prefs)
            .chain(others)
            .take(MAX_STATIONS)
            .map(|p| Station::new(&ctx, offset, p))
            .collect();
        let mut app = Self {
            offset,
            messages: VecDeque::new(),
            force_simulation: simulate,
            api: None,
            left_collapsed: false,
            right_collapsed: None,
            capture: None,
            stations,
            sel: 0,
            remove_pending: None,
            settings_open: true,
            center_open: true,
        };
        app.sel = app
            .stations
            .iter()
            .position(|s| !s.prefs.parked)
            .unwrap_or(0);
        app.note(
            Level::Info,
            "Ready. Connect to read the controller; nothing is opened automatically.",
        );
        app
    }

    fn start_capture(&mut self, ctx: &egui::Context, path: PathBuf, usb: bool) {
        // Layout check with several simulated furnaces: KOHDALAB_CAPTURE_STATIONS=2|3.
        let multi = !usb && std::env::args().any(|arg| arg == "--multi-furnace");
        let extra = std::env::var("KOHDALAB_CAPTURE_STATIONS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|_| !usb)
            .unwrap_or(if multi { MAX_STATIONS } else { 1 })
            .clamp(1, MAX_STATIONS);
        self.stations.truncate(1);
        self.stations[0].prefs.name = "A".into();
        self.stations[0].prefs.parked = false;
        for i in 1..extra {
            let mut prefs = self.stations[0].prefs.clone();
            prefs.name = ["A", "B", "C"][i].into();
            prefs.parked = false;
            prefs.es100 = multi && i == 1;
            prefs.program = 1;
            self.stations.push(Station::new(ctx, self.offset, prefs));
        }
        // KOHDALAB_CAPTURE_OFFLINE=1 leaves the last furnace disconnected.
        let offline = (std::env::var("KOHDALAB_CAPTURE_OFFLINE").is_ok() || multi) && extra > 1;
        // Inspect the initial device controls without opening any port.
        if !usb && std::env::var("KOHDALAB_CAPTURE_STAGE").as_deref() == Ok("setup") {
            if offline {
                self.stations[extra - 1].prefs.parked = true;
            }
            self.device_open = true;
            self.capture = Some(Capture {
                path,
                started: std::time::Instant::now(),
                step: 2,
                usb,
                stage: "setup".into(),
            });
            return;
        }
        for i in (1..self.stations.len()).rev() {
            if offline && i == extra - 1 {
                self.stations[i].prefs.parked = true;
                continue;
            }
            self.sel = i;
            self.worker
                .send(Request::SetInterval(Duration::from_millis(250)));
            self.link = Link::Connecting;
            self.worker.send(Request::Connect {
                source: if self.prefs.es100 {
                    Source::Es100 {
                        port: String::new(),
                        simulation: Some(60.),
                    }
                } else {
                    Source::Simulation { speed: 60.0 }
                },
                node: self.prefs.node,
            });
            if i == 1 && !self.prefs.es100 {
                // Exercise an independent running furnace.
                self.worker.send(Request::Run(RunCommand::Run));
            }
        }
        self.sel = 0;
        if std::env::var("KOHDALAB_CAPTURE_LAYOUT").as_deref() == Ok("side") {
            self.stations[0].prefs.side_by_side = true;
        }
        // Compact rail: Settings closed.
        if std::env::var("KOHDALAB_CAPTURE_COMPACT").is_ok() {
            self.stations[0].collapsed = true;
            self.settings_open = false;
        }
        // Monitor view: centre hidden, the rail fills the window.
        if std::env::var("KOHDALAB_CAPTURE_MONITOR").is_ok() {
            self.center_open = false;
        }
        for (i, label) in ["North", "South", "Spare"].into_iter().enumerate() {
            if extra > 1
                && let Some(st) = self.stations.get_mut(i)
            {
                st.prefs.label = label.into();
            }
        }
        let source = if usb {
            Source::Usb { port: None }
        } else {
            self.worker
                .send(Request::SetInterval(Duration::from_millis(250)));
            if self.prefs.es100 {
                Source::Es100 {
                    port: String::new(),
                    simulation: Some(60.),
                }
            } else {
                Source::Simulation { speed: 60.0 }
            }
        };
        self.link = Link::Connecting;
        self.worker.send(Request::Connect {
            source,
            node: self.prefs.node,
        });
        self.capture = Some(Capture {
            path,
            started: std::time::Instant::now(),
            step: 0,
            usb,
            // Demo capture stage: edit (no Run), run (default) or review
            // (Run, then Stop). Simulation only.
            stage: std::env::var("KOHDALAB_CAPTURE_STAGE").unwrap_or_else(|_| "run".into()),
        });
    }

    fn drive_capture(&mut self, ctx: &egui::Context) {
        let Some(mut cap) = self.capture.take() else {
            return;
        };
        self.capture_step(ctx, &mut cap);
        self.capture = Some(cap);
    }

    fn capture_step(&mut self, ctx: &egui::Context, cap: &mut Capture) {
        let t = cap.started.elapsed().as_secs_f64();
        ctx.request_repaint_after(Duration::from_millis(100));
        if cap.step == 0 && t > 1.5 {
            cap.step = 1;
            let program = if self.prefs.es100 {
                24
            } else if cap.usb {
                self.latest
                    .as_ref()
                    .and_then(|s| s.program)
                    .unwrap_or(1)
                    .clamp(1, 32) as u8
            } else {
                1
            };
            self.prefs.program = program;
            if !self.editor_matches(program) {
                self.worker.send(Request::ReadProgram(program));
            }
        } else if cap.step == 1 && t > 2.5 {
            cap.step = 2;
            if !cap.usb && cap.stage == "checklist" {
                self.confirm = Some(Confirm::Run(self.prefs.program, UNCHECKED));
            } else if !cap.usb && cap.stage != "edit" {
                self.start_log_on_run = false;
                self.worker.send(self.run_request(self.prefs.program));
            }
            // Layout check: pad the editor to N segments (simulation only).
            if let Some(n) = std::env::var("KOHDALAB_CAPTURE_SEGMENTS")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                && !cap.usb
            {
                while let Some(last) = self.recipe.segments.last().cloned()
                    && self.recipe.segments.len() < n.min(16)
                {
                    self.recipe.segments.push(last);
                }
            }
        } else if cap.step == 2 && cap.stage == "review" && t > 9.0 {
            cap.step = 20;
            self.worker.send(Request::Run(RunCommand::Reset));
        } else if (cap.step == 2 || cap.step == 20)
            && t > if cap.stage == "setup" { 1. } else { 12. }
        {
            cap.step = 3;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        } else if cap.step == 3 {
            let shot = ctx.input(|i| {
                i.events.iter().find_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
            });
            if let Some(image) = shot {
                let [w, h] = image.size;
                let bytes: Vec<u8> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
                if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                    let _ = buf.save(&cap.path);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// Save preferences and apply the poll interval only after a drag or text
    /// edit ends and nothing changed for `PREFS_SETTLE`; capture runs never save.
    fn settle_prefs(&mut self, ctx: &egui::Context) {
        if self.prefs == self.saved_prefs {
            self.prefs_changed_at = None;
            return;
        }
        let editing = ctx.dragged_id().is_some() || ctx.egui_wants_keyboard_input();
        let since = *self
            .prefs_changed_at
            .get_or_insert_with(std::time::Instant::now);
        if editing {
            self.prefs_changed_at = Some(std::time::Instant::now());
            return;
        }
        if since.elapsed() < PREFS_SETTLE {
            ctx.request_repaint_after(PREFS_SETTLE);
            return;
        }
        self.commit_prefs();
    }

    /// One settings file: furnace A's settings with B and C under `stations`.
    fn save_all_prefs(&mut self) {
        if self.force_simulation || self.capture.is_some() {
            return;
        }
        let mut first = self.stations[0].prefs.clone();
        first.stations = self.stations[1..].iter().map(|s| s.prefs.clone()).collect();
        if let Err(e) = first.persist(&prefs_path(), false) {
            self.note(Level::Error, format!("Could not save settings: {e}"));
        }
    }

    fn commit_prefs(&mut self) {
        if self.prefs == self.saved_prefs {
            return;
        }
        if self.prefs.interval_s != self.saved_prefs.interval_s {
            self.worker
                .send(Request::SetInterval(Duration::from_secs_f64(
                    self.prefs.interval_s,
                )));
        }
        if self.prefs.auto_reset != self.saved_prefs.auto_reset
            || self.prefs.max_sp != self.saved_prefs.max_sp
        {
            self.worker.send(guard_request(&self.prefs));
        }
        if self.capture.is_none() {
            self.save_all_prefs();
        }
        self.saved_prefs = self.prefs.clone();
        self.prefs_changed_at = None;
    }

    /// When the recipe folder changes, an unsaved recipe path follows it; a
    /// path that names a saved, unchanged file stays where it is.
    fn follow_recipe_dir(&mut self) {
        let dir = self.prefs.recipe_dir.clone();
        if dir == self.recipe_dir_seen {
            return;
        }
        let in_old = self.recipe_path.parent() == Some(self.recipe_dir_seen.as_path());
        let saved = self.origin == Origin::File(self.recipe_path.clone()) && !self.dirty;
        if (in_old || self.recipe_dir_seen.as_os_str().is_empty()) && !saved {
            let name = self
                .recipe_path
                .file_name()
                .map(PathBuf::from)
                .unwrap_or_else(|| "recipe.anneal.json".into());
            self.recipe_path = dir.join(name);
        }
        self.recipe_dir_seen = dir;
    }

    fn simulation(&self) -> bool {
        self.prefs.simulation || self.force_simulation
    }

    /// Temperature in engineering units at the controller's resolution.
    fn temp(&self, v: f64) -> String {
        let prec = self.info().decimals as usize;
        format!("{v:.prec$}")
    }

    /// "3 seg · 25:00 · max 300.0 °C", with "—" for an empty program.
    /// Emergency stop: controller Reset, from the button, the shortcut or the
    /// API banner. Works in any state while connected.
    fn emergency_stop(&mut self, via: &str) {
        self.pending_run = None;
        self.confirm = None;
        if !self.connected() {
            self.note(
                Level::Error,
                "Emergency stop: not connected. Stop the program on the controller's front panel.",
            );
            return;
        }
        self.note(Level::Warn, format!("Emergency stop ({via})"));
        if self.api.is_some() && self.api_station() {
            self.api_reset();
        } else {
            self.worker.send(Request::Run(RunCommand::Reset));
        }
    }

    /// Full-width warnings above the Program card: heating with output at
    /// 0 % and lost contact. Shown only while the condition holds.
    fn alert_banners(&mut self, ui: &mut egui::Ui) {
        let banner = |ui: &mut egui::Ui, fill: Color32, title: &str, text: &str| {
            egui::Frame::new()
                .fill(fill)
                .corner_radius(8)
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(title).strong().color(Color32::WHITE));
                    ui.add(egui::Label::new(RichText::new(text).color(Color32::WHITE)).wrap());
                });
            ui.add_space(6.0);
        };
        if let Some(text) = self.runaway.clone() {
            banner(
                ui,
                STOP,
                "HEATING WITH OUTPUT AT 0 % — CUT THE FURNACE'S MAIN POWER",
                &text,
            );
        }
        if let Some(text) = self.reconnecting.clone() {
            banner(
                ui,
                Color32::from_rgb(0x7a, 0x4a, 0x10),
                "LOST CONTACT WITH THE CONTROLLER",
                &text,
            );
        }
    }

    /// PV now if the controller is in Reset (the next Run starts from it).
    fn reset_pv(&self) -> f64 {
        self.latest
            .as_ref()
            .filter(|s| s.run_state == RunState::Reset)
            .and_then(|s| s.pv)
            .unwrap_or(25.0)
    }

    /// Warning when Run would make the SP jump far above the PV.
    fn jump_note(&self, info: &ControllerInfo) -> Option<String> {
        let pv = self.reset_pv();
        info.pv_start.jump(&self.recipe, pv, SP_JUMP_WARN).map(|jump| {
            format!(
                "Run sets the SP to {} {u} at once ({:+.0} {u} from PV {}): heating starts at full power. To ramp, make segment 1 a short step near the current temperature and ramp in segment 2.",
                self.temp(self.recipe.segments[0].sp),
                jump,
                self.temp(pv),
                u = info.unit_label()
            )
        })
    }

    fn summary(&self, info: &ControllerInfo) -> String {
        let max = peak_sp(&self.recipe)
            .map(|v| format!("{} {}", self.temp(v), info.unit_label()))
            .unwrap_or("—".into());
        format!(
            "{} seg · {} · max {max}",
            self.recipe.segments.len(),
            e5ar::format_duration(self.recipe.total_seconds())
        )
    }

    /// Program-level settings stored with the segments. Returns true on change.
    fn program_options(&mut self, ui: &mut egui::Ui, info: &ControllerInfo) -> bool {
        if self.prefs.es100 {
            ui.weak("ES100 · PID, wait and event settings stay on the controller.");
            return false;
        }
        let unit = info.unit_label();
        let scale = info.scale();
        let decimals = info.decimals as usize;
        let uses_wait = self.recipe.segments.iter().any(|s| s.wait);
        let band_off = self.recipe.wait_band_high == 0.0 && self.recipe.wait_band_low == 0.0;
        let mut changed = false;
        let mut title = "Program options".to_string();
        if let Some(extra) = chain_note(&self.recipe) {
            title = format!("Program options · {extra}");
        }
        egui::CollapsingHeader::new(title)
            .id_salt("program-options")
            .default_open(false)
            .show(ui, |ui| {
                egui::Grid::new("program-options-grid")
                    .num_columns(4)
                    .spacing([10.0, 6.0])
                    .show(ui, |ui| {
                        let r = &mut self.recipe;
                        form_label(ui, "Wait band +", 80.0);
                        let a = ui
                            .add(
                                egui::DragValue::new(&mut r.wait_band_high)
                                    .clamp_existing_to_range(false)
                                    .range(0.0..=1300.0)
                                    .fixed_decimals(decimals)
                                    .suffix(format!(" {unit}")),
                            )
                            .on_hover_text("Upper wait band; 0 = OFF");
                        form_label(ui, "Wait band −", 80.0);
                        let b = ui
                            .add(
                                egui::DragValue::new(&mut r.wait_band_low)
                                    .clamp_existing_to_range(false)
                                    .range(0.0..=1300.0)
                                    .fixed_decimals(decimals)
                                    .suffix(format!(" {unit}")),
                            )
                            .on_hover_text("Lower wait band; 0 = OFF");
                        if a.changed() || b.changed() {
                            r.wait_band_high = round_to(r.wait_band_high, scale);
                            r.wait_band_low = round_to(r.wait_band_low, scale);
                            changed = true;
                        }
                        ui.end_row();
                        form_label(ui, "Repeats", 80.0);
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut r.repetitions)
                                    .clamp_existing_to_range(false)
                                    .range(0..=9999),
                            )
                            .on_hover_text("Extra runs after the first; 0 = run once")
                            .changed();
                        form_label(ui, "Link to", 80.0);
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut r.link)
                                    .clamp_existing_to_range(false)
                                    .range(0..=info.program_count as i32)
                                    .custom_formatter(|v, _| {
                                        if v == 0.0 {
                                            "none".into()
                                        } else {
                                            format!("program {v}")
                                        }
                                    }),
                            )
                            .on_hover_text("Program started when this one ends; 0 = none")
                            .changed();
                        ui.end_row();
                        form_label(ui, "PID set", 80.0);
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut r.pid_set)
                                    .clamp_existing_to_range(false)
                                    .range(0..=8)
                                    .custom_formatter(|v, _| {
                                        if v == 0.0 {
                                            "auto".into()
                                        } else {
                                            format!("{v}")
                                        }
                                    }),
                            )
                            .on_hover_text("0 = automatic PID set selection")
                            .changed();
                        form_label(ui, "Alarm set", 80.0);
                        changed |= ui
                            .add(
                                egui::DragValue::new(&mut r.alarm_set)
                                    .clamp_existing_to_range(false)
                                    .range(1..=4),
                            )
                            .changed();
                        ui.end_row();
                    });
            });
        if uses_wait && band_off {
            ui.label(
                RichText::new(
                    "Wait is ticked but both wait bands are 0 (OFF), so segments do not wait.",
                )
                .small()
                .color(AMBER),
            );
        }
        changed
    }

    /// Open a recipe file, asking first when the editor holds edits.
    fn open_or_ask(&mut self, path: PathBuf, info: &ControllerInfo) {
        if self.dirty {
            self.confirm = Some(Confirm::Open(path));
        } else {
            self.recipe_path = path.clone();
            self.open_recipe(&path, info);
        }
    }

    fn now(&self) -> String {
        let fmt = time::macros::format_description!("[hour]:[minute]:[second]");
        OffsetDateTime::now_utc()
            .to_offset(self.offset)
            .format(&fmt)
            .unwrap_or_default()
    }

    fn note(&mut self, level: Level, text: impl Into<String>) {
        let time = self.now();
        let station = (self.stations.len() > 1).then(|| (self.prefs.name.clone(), self.sel));
        self.messages.push_back(Message {
            station,
            time,
            level,
            text: text.into(),
        });
        while self.messages.len() > 500 {
            self.messages.pop_front();
        }
    }

    fn info(&self) -> ControllerInfo {
        self.info.clone().unwrap_or_else(|| {
            if self.prefs.es100 {
                es100_control::info()
            } else {
                assumed_info()
            }
        })
    }

    fn connected(&self) -> bool {
        matches!(self.link, Link::Connected { .. })
    }

    fn state(&self) -> RunState {
        self.latest
            .as_ref()
            .map(|s| s.run_state)
            .unwrap_or_default()
    }

    fn limits(&self) -> SafetyLimits {
        SafetyLimits {
            max_sp: self.prefs.max_sp,
            ..SafetyLimits::default()
        }
    }

    /// Run `f` with each furnace in turn as the current one.
    fn for_each_station(&mut self, mut f: impl FnMut(&mut Self)) {
        let sel = self.sel;
        for i in 0..self.stations.len() {
            self.sel = i;
            f(self);
        }
        self.sel = sel.min(self.stations.len().saturating_sub(1));
    }

    /// The GUI API follows furnace A only.
    fn api_station(&self) -> bool {
        self.sel == 0
    }

    fn drain_events(&mut self) {
        while let Ok(event) = self.worker.rx.try_recv() {
            match event {
                Event::Directory { programs, selected } => {
                    if !self.dirty && !matches!(self.origin, Origin::File(_)) {
                        self.prefs.program = programs
                            .iter()
                            .find(|&&(n, _)| n == selected)
                            .or(programs.first())
                            .map_or(1, |p| p.0);
                        self.origin = Origin::New;
                    }
                    self.stored = programs;
                }
                Event::VerificationLost => {
                    self.dirty = true;
                    self.origin = Origin::New;
                    self.pending_run = None;
                }
                Event::Connected {
                    label,
                    info,
                    simulated,
                    alarms,
                    reconnected,
                    usb_port,
                } => {
                    if let Some(port) = usb_port {
                        self.prefs.port = port;
                    }
                    self.prefs.parked = false;
                    self.link = Link::Connected { label, simulated };
                    self.alarms = alarms;
                    self.stall = None;
                    if reconnected {
                        // Same controller and time base: keep the history,
                        // but the program may have changed meanwhile.
                        self.info = Some(info);
                        if !self.dirty && !matches!(self.origin, Origin::File(_)) {
                            self.worker.send(Request::ReadProgram(self.prefs.program));
                        }
                        continue;
                    }
                    if self.prefs.program > info.program_count {
                        self.prefs.program = 1;
                    }
                    self.info = Some(info);
                    self.history.clear();
                    self.run_start = None;
                    self.last_run = None;
                    self.device_open = false;
                    self.preview_profile = false;
                    // Show the chosen program unless the editor holds work.
                    if !self.dirty && !matches!(self.origin, Origin::File(_)) {
                        self.worker.send(Request::ReadProgram(self.prefs.program));
                    }
                }
                Event::Disconnected { reason } => {
                    if self.api_station() {
                        self.api_disconnected();
                    }
                    self.link = Link::Disconnected;
                    self.stored.clear();
                    if matches!(self.origin, Origin::Loaded(_) | Origin::Written(_)) {
                        self.origin = Origin::New;
                    }
                    self.stall = None;
                    self.pending_run = None;
                    // A pending Write/Run/Select no longer applies.
                    self.confirm = None;
                    self.device_open = true;
                    self.latest = None;
                    self.latest_at = None;
                    self.busy = None;
                    self.progress = None;
                    if let Some(r) = reason {
                        self.note(Level::Error, format!("Disconnected: {r}"));
                    } else {
                        self.note(Level::Info, "Disconnected");
                    }
                }
                Event::Sample(s) => {
                    if s.es100
                        && self
                            .latest
                            .as_ref()
                            .filter(|v| v.es100)
                            .map(|v| v.diagnostics)
                            != Some(s.diagnostics)
                    {
                        let d = s.diagnostics;
                        let flags = s.alarms_text();
                        let flags = if flags.is_empty() { "none" } else { &flags };
                        let warning =
                            flags != "none" || d.events.is_none() || d.errors_text() != "none";
                        self.note(
                            if warning { Level::Warn } else { Level::Info },
                            format!(
                                "ES100 alarms {flags} · Events {} · Error groups {}",
                                d.events_text(),
                                d.errors_text()
                            ),
                        );
                    }
                    let previous = self.state();
                    let previous_pv = self.latest.as_ref().and_then(|p| p.pv);
                    if s.run_state.is_operating() && !previous.is_operating() {
                        // Elapsed program time anchors the profile when joining a running program.
                        self.run_start = Some(s.t - s.program_elapsed_s.unwrap_or(0.0));
                        self.run_start_pv = previous_pv.or(s.pv).unwrap_or(25.0);
                    }
                    if !s.run_state.is_operating() && previous.is_operating() {
                        if let Some(start) = self.run_start {
                            // End at the last operating sample: the plot shows
                            // the run, not the drop to the stopped SP.
                            let end = self.latest.as_ref().map(|p| p.t).unwrap_or(s.t);
                            self.last_run = Some((start, end));
                            let finished = self.latest.as_ref().is_some_and(|p| {
                                p.segment_remaining_s
                                    .is_some_and(|r| r <= self.prefs.interval_s + 1.0)
                                    && self
                                        .running_recipe()
                                        .is_none_or(|r| p.segment == Some(r.segments.len() as i32))
                            });
                            let how = if self.trip.is_some() {
                                "stopped automatically"
                            } else if finished {
                                "completed"
                            } else {
                                "stopped"
                            };
                            self.last_run_note = Some(format!("{how} at {}", self.now()));
                        }
                        self.run_start = None;
                    }
                    self.history.push_back(s.clone());
                    while self.history.len() > HISTORY_LIMIT {
                        self.history.pop_front();
                    }
                    self.latest = Some(s);
                    self.latest_at = Some(std::time::Instant::now());
                    self.start_pending_run();
                    if self.api_station() {
                        self.api_sample();
                    }
                    if self.logging.is_some() {
                        self.log_rows += 1;
                    }
                }
                Event::Busy(b) => {
                    if b.is_none() {
                        self.progress = None;
                    }
                    if matches!(b.as_deref(), Some("Connecting")) {
                        self.link = Link::Connecting;
                    }
                    self.busy = b;
                }
                Event::Progress {
                    done,
                    total,
                    message,
                } => self.progress = Some((done, total, message)),
                Event::ProgramRead { number, recipe } => {
                    self.recipe = recipe;
                    self.file_name.clear();
                    self.origin = Origin::Loaded(number);
                    self.dirty = false;
                }
                Event::ProgramWritten { number, recipe } => {
                    self.prefs.program = number;
                    if self.prefs.es100 {
                        self.stored.retain(|&(id, _)| id != number);
                        self.stored.push((number, recipe.segments.len() as u8));
                        self.stored.sort_unstable();
                    }
                    let name = self.recipe.name.clone();
                    self.recipe = Recipe { name, ..recipe };
                    self.origin = Origin::Written(number);
                    self.dirty = false;
                }
                Event::LogStarted(path) => {
                    self.note(Level::Info, format!("Logging to {}", path.display()));
                    self.logging = Some(path);
                    self.log_rows = 0;
                }
                Event::LogStopped { path, rows, error } => {
                    self.logging = None;
                    match error {
                        Some(e) => self.note(
                            Level::Error,
                            format!(
                                "Logging stopped after {rows} rows ({e}): {}",
                                path.display()
                            ),
                        ),
                        None => self.note(
                            Level::Info,
                            format!("Saved {rows} rows: {}", path.display()),
                        ),
                    }
                }
                Event::Message(level, text) => self.note(level, text),
                Event::Done { tag, error } => {
                    if self.api_station() {
                        self.api_done(tag, error);
                    }
                }
                Event::Tripped(reason) => {
                    let time = self.now();
                    self.trip = Some((time, reason));
                }
                Event::Stall(message) => self.stall = message,
                Event::Runaway(message) => self.runaway = message,
                Event::Reconnecting(message) => {
                    if let Some(m) = &message {
                        self.note(Level::Error, m.clone());
                    }
                    self.reconnecting = message;
                }
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.for_each_station(|app| app.drain_events());
        let ctx = root.ctx().clone();
        // The GUI API addresses furnace A (the first) only.
        let sel = std::mem::replace(&mut self.sel, 0);
        self.serve_api(&ctx);
        self.sel = sel;
        let emergency = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Period);
        if ctx.input_mut(|i| i.consume_shortcut(&emergency)) {
            self.emergency_stop(EMERGENCY_KEY);
        }
        let locked = self.api.as_ref().is_some_and(control::Api::owned);
        self.drive_capture(&ctx);
        self.settle_prefs(&ctx);
        self.follow_recipe_dir();
        // Measured on the whole window, before any panel takes its share.
        let right_collapsed = self
            .right_collapsed
            .unwrap_or(root.max_rect().width() < AUTO_HIDE_RIGHT);
        let rail = egui::Frame::new()
            .fill(BG)
            .inner_margin(egui::Margin::symmetric(12, 12));

        if !self.left_collapsed && self.center_open {
            egui::Panel::left("left-rail")
                .exact_size(LEFT_WIDTH)
                .resizable(false)
                .frame(rail)
                .show_inside(root, |ui| self.rail(ui, locked));
        }
        egui::Panel::left("left-toggle")
            .exact_size(TOGGLE_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(0, 12)),
            )
            .show_inside(root, |ui| {
                if !self.center_open {
                    return;
                }
                let label = if self.left_collapsed { ">" } else { "<" };
                if rail_toggle(ui, label)
                    .on_hover_text(if self.left_collapsed {
                        "Show the device rail"
                    } else {
                        "Hide the device rail"
                    })
                    .clicked()
                {
                    self.left_collapsed = !self.left_collapsed;
                }
            });
        if !right_collapsed {
            egui::Panel::right("right-rail")
                .exact_size(RIGHT_WIDTH)
                .resizable(false)
                .frame(rail)
                .show_inside(root, |ui| {
                    let h = ui.available_height();
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), (h * 0.36).max(180.0)),
                        Layout::top_down(Align::Min),
                        |ui| self.log_box(ui),
                    );
                    ui.add_space(10.0);
                    self.field_table(ui);
                });
        }
        egui::Panel::right("right-toggle")
            .exact_size(TOGGLE_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(0, 12)),
            )
            .show_inside(root, |ui| {
                let label = if right_collapsed { "<" } else { ">" };
                if rail_toggle(ui, label)
                    .on_hover_text(if right_collapsed {
                        "Show log and values"
                    } else {
                        "Hide log and values"
                    })
                    .clicked()
                {
                    self.right_collapsed = Some(!right_collapsed);
                }
            });
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(8, 12)),
            )
            .show_inside(root, |ui| {
                if self.center_open {
                    self.center(ui);
                } else {
                    self.monitor(ui, locked);
                }
            });

        self.confirm_dialog(&ctx);
        if let Some(index) = self.remove_pending.take() {
            self.remove_station(index);
        }
    }
}

impl App {
    /// Left rail: Config, view switch, one card per furnace, Settings. With
    /// the centre hidden (Monitor view) it fills the central area instead.
    fn rail(&mut self, ui: &mut egui::Ui, locked: bool) {
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.add_enabled_ui(!locked, |ui| self.config_card(ui));
                ui.add_space(4.);
                self.view_switch(ui);
                for i in 0..self.stations.len() {
                    let sel = std::mem::replace(&mut self.sel, i);
                    let clicked = ui
                        .push_id(("furnace", i), |ui| self.station_card(ui, i == sel, false))
                        .inner;
                    self.sel = sel;
                    if clicked {
                        self.select_station(i);
                    }
                    ui.add_space(6.0);
                }
                if self.stations.len() < MAX_STATIONS
                    && ui
                        .add_enabled(!locked, egui::Button::new("+ Add furnace"))
                        .on_hover_text("Control another furnace from this window (up to three)")
                        .clicked()
                {
                    self.add_station(ui.ctx());
                }
                ui.add_enabled_ui(!locked, |ui| self.settings_card(ui));
            });
    }

    /// Monitor view (centre hidden): one column per furnace with its live
    /// value, run progress and Stop. Config and Settings stay in Full view.
    fn active_indices(&self) -> Vec<usize> {
        self.stations
            .iter()
            .enumerate()
            .filter_map(|(i, st)| (!st.prefs.parked).then_some(i))
            .collect()
    }

    fn monitor(&mut self, ui: &mut egui::Ui, _locked: bool) {
        self.view_switch(ui);
        // The centre's warnings, for every furnace.
        let sel = self.sel;
        for i in 0..self.stations.len() {
            self.sel = i;
            self.alert_banners(ui);
        }
        self.sel = sel;
        if self.api.as_ref().is_some_and(control::Api::owned) {
            self.api_banner(ui);
            ui.add_space(6.0);
        }
        let active = self.active_indices();
        if active.len() < self.stations.len() {
            ui.horizontal_wrapped(|ui| {
                ui.weak("Unused");
                for i in 0..self.stations.len() {
                    let st = &self.stations[i];
                    if st.prefs.parked
                        && ui
                            .button(format!("Use {} · {}", st.prefs.name, st.prefs.model()))
                            .on_hover_text(station_title(&st.prefs))
                            .clicked()
                    {
                        self.select_station(i);
                        self.prefs.parked = false;
                        self.collapsed = false;
                        self.device_open = true;
                        self.commit_prefs();
                        self.center_open = true;
                    }
                }
            });
            ui.add_space(6.);
        }
        let n = active.len();
        if n == 0 {
            ui.weak("All furnaces are set aside.");
            return;
        }
        let gap = 10.0;
        let width =
            ((ui.available_width() - gap * (n as f32 - 1.0)) / n as f32).clamp(260.0, 520.0);
        let mut pick = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for i in active {
                        let selected = self.sel;
                        self.sel = i;
                        ui.push_id(("monitor", i), |ui| {
                            ui.allocate_ui_with_layout(
                                Vec2::new(width, 0.0),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(width);
                                    if self.station_card(ui, i == selected, true) {
                                        pick = Some(i);
                                    }
                                },
                            );
                        });
                        self.sel = selected;
                    }
                });
            });
        if let Some(i) = pick {
            self.select_station(i);
        }
    }

    /// "View: Full | Monitor". Switching only shows or hides the centre
    /// panel; nothing is sent to a controller and nothing stops.
    fn view_switch(&mut self, ui: &mut egui::Ui) {
        let mut open = self.center_open;
        ui.horizontal(|ui| {
            ui.label(RichText::new("View").small().color(MUTED));
            if ui
                .selectable_label(open, "Full")
                .on_hover_text("Program bar, plot and steps in the centre")
                .clicked()
            {
                open = true;
            }
            if ui
                .selectable_label(!open, "Monitor")
                .on_hover_text(
                    "Live values and run progress only. Runs and logging continue; \
                     Stop stays on each card.",
                )
                .clicked()
            {
                open = false;
            }
            if self.center_open && self.stations.len() > 1 {
                let online = self
                    .stations
                    .iter()
                    .filter(|s| matches!(s.link, Link::Connected { .. }))
                    .count();
                let used = self.active_indices().len();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("{online} / {used} connected"))
                            .small()
                            .color(MUTED),
                    )
                    .on_hover_text("Furnaces set aside are excluded");
                });
            } else if !self.center_open {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.emergency_button(ui);
                });
            }
        });
        ui.add_space(4.0);
        if open != self.center_open {
            self.center_open = open;
            if !open {
                // The rail must be visible to monitor anything.
                self.left_collapsed = false;
            }
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Keep a change that had not settled when the window closed.
        self.for_each_station(|app| app.commit_prefs());
    }
}

fn rail_toggle(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.vertical_centered(|ui| {
        ui.add_sized(
            [24.0, 30.0],
            egui::Button::new(RichText::new(label).color(MUTED)).fill(BG),
        )
    })
    .inner
}

/// "B" or "B · label".
fn station_title(prefs: &Prefs) -> String {
    match prefs.label.trim() {
        "" => prefs.name.clone(),
        label => format!("{} · {label}", prefs.name),
    }
}

/// The furnace's colour dot before its name.
fn station_dot(ui: &mut egui::Ui, i: usize) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(10.0, 10.0), egui::Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), 4.0, station_color(i));
}

/// USB port of the bridge: listed while the menu is open (opens nothing).
fn usb_port_combo(ui: &mut egui::Ui, port: &mut String) {
    let shown = if port.is_empty() {
        "Only bridge".to_string()
    } else {
        port.clone()
    };
    egui::ComboBox::from_id_salt("usb-port")
        .width(150.0)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            ui.selectable_value(port, String::new(), "Only bridge")
                .on_hover_text("Use the only connected bridge; refused when there are several");
            let mut ports: Vec<(String, String)> = kohdalab_anneal::transport::list_bridges()
                .unwrap_or_default()
                .into_iter()
                .map(|b| {
                    let hint = format!("{} · {}", b.location, b.product.unwrap_or_default());
                    (b.port, hint)
                })
                .collect();
            if cfg!(windows) {
                ports.extend(
                    kohdalab_anneal::transport::omron_com_ports()
                        .into_iter()
                        .map(|c| (c, "OMRON K3SC driver (COM port)".to_string())),
                );
            }
            if !port.is_empty() && !ports.iter().any(|(p, _)| p == port) {
                ports.push((port.clone(), "not connected now".to_string()));
            }
            for (p, hint) in ports {
                let label = p.clone();
                ui.selectable_value(port, p, label).on_hover_text(hint);
            }
        })
        .response
        .on_hover_text("Each furnace's bridge is told apart by the USB port it is plugged into");
}

impl App {
    /// CSV path in the log folder; with several furnaces the name carries
    /// the furnace, e.g. `anneal-B-20261211-181200.csv`.
    fn log_path(&self, now: OffsetDateTime) -> PathBuf {
        let name = logger::default_file_name(now);
        let tag: String = self
            .prefs
            .name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        let name = if self.stations.len() > 1 && !tag.is_empty() {
            name.replacen("anneal-", &format!("anneal-{tag}-"), 1)
        } else {
            name
        };
        self.prefs.log_dir.join(name)
    }

    /// " on furnace B · label" when more than one furnace is configured.
    fn on_furnace(&self) -> String {
        if self.stations.len() > 1 {
            format!(" on furnace {}", self.title())
        } else {
            String::new()
        }
    }

    /// "B" or "B · label".
    fn title(&self) -> String {
        station_title(&self.prefs)
    }

    fn select_station(&mut self, i: usize) {
        if i < self.stations.len() && i != self.sel {
            if matches!(self.confirm, Some(Confirm::Run(..))) {
                self.confirm = None;
            }
            self.commit_prefs();
            self.sel = i;
        }
    }

    fn add_station(&mut self, ctx: &egui::Context) {
        if self.stations.len() >= MAX_STATIONS {
            return;
        }
        let used: Vec<String> = self.stations.iter().map(|s| s.prefs.name.clone()).collect();
        let name = ["A", "B", "C", "D"]
            .into_iter()
            .find(|n| !used.iter().any(|u| u == n))
            .unwrap_or("?");
        let mut prefs = self.stations[self.sel].prefs.clone();
        prefs.name = name.into();
        prefs.parked = false;
        prefs.label.clear();
        prefs.program = 1;
        prefs.port.clear();
        prefs.serial_port.clear();
        prefs.stations.clear();
        self.stations.push(Station::new(ctx, self.offset, prefs));
        self.sel = self.stations.len() - 1;
        self.collapsed = false;
        self.device_open = true;
        if self.capture.is_none() {
            self.save_all_prefs();
        }
        self.note(Level::Info, format!("Added furnace {name}"));
    }

    fn remove_station(&mut self, i: usize) {
        if self.stations.len() < 2 || i >= self.stations.len() {
            return;
        }
        if !matches!(self.stations[i].link, Link::Disconnected)
            || self.stations[i].reconnecting.is_some()
        {
            self.note(Level::Warn, "Disconnect the furnace before removing it");
            return;
        }
        let name = self.stations[i].prefs.name.clone();
        // Dropping the station stops its worker thread.
        drop(self.stations.remove(i));
        if i < self.sel {
            self.sel -= 1;
        }
        self.sel = self.sel.min(self.stations.len() - 1);
        if self.capture.is_none() {
            self.save_all_prefs();
        }
        self.note(Level::Info, format!("Removed furnace {name}"));
    }

    /// One line per furnace above the centre panels: name, state and PV;
    /// a click selects it. Shown only with two or more furnaces.
    fn station_selector(&mut self, ui: &mut egui::Ui) {
        if self.stations.len() < 2 {
            return;
        }
        let mut pick = None;
        let mut switch = None;
        let compact = ui.available_width() < self.stations.len() as f32 * 210. + 125.;
        ui.horizontal_wrapped(|ui| {
            for i in 0..self.stations.len() {
                let st = &self.stations[i];
                let state = match (&st.link, st.latest.as_ref()) {
                    (Link::Connected { .. }, Some(s)) => {
                        let pv = s.pv.map(|v| format!(" {v:.1}")).unwrap_or_default();
                        format!("{}{pv}", state_text(s.run_state))
                    }
                    (Link::Connecting, _) => "Connecting…".into(),
                    (Link::Connected { .. }, None) => "Connected".into(),
                    (Link::Disconnected, _) if st.reconnecting.is_some() => "Retrying".into(),
                    (Link::Disconnected, _) if st.prefs.parked => "Unused".into(),
                    (Link::Disconnected, _) => "Offline".into(),
                };
                let tripped = if st.trip.is_some() {
                    " · auto-stop"
                } else {
                    ""
                };
                let selected = i == self.sel;
                let mut job = egui::text::LayoutJob::default();
                let font = egui::FontId::proportional(14.0);
                job.append(
                    "●  ",
                    0.0,
                    egui::TextFormat::simple(font.clone(), station_color(i)),
                );
                job.append(
                    &format!(
                        "{} · {state}{tripped}",
                        if compact {
                            st.prefs.name.clone()
                        } else {
                            station_title(&st.prefs)
                        }
                    ),
                    0.0,
                    egui::TextFormat::simple(font, if selected { TEXT } else { MUTED }),
                );
                let button = egui::Button::new(job)
                    .fill(if selected { BUTTON } else { BG })
                    .stroke(Stroke::new(
                        if selected { 1.5_f32 } else { 0.7_f32 },
                        if selected { station_color(i) } else { BORDER },
                    ))
                    .corner_radius(8);
                if ui
                    .add(button)
                    .on_hover_text(format!(
                        "{} · {} · {}",
                        station_title(&st.prefs),
                        st.prefs.model(),
                        st.prefs.assigned_port()
                    ))
                    .clicked()
                {
                    pick = Some(i);
                }
            }
            let side = self.stations[0].prefs.side_by_side;
            if ui
                .selectable_label(side, "Side by side")
                .on_hover_text("Toggle plots for all furnaces in use")
                .clicked()
            {
                switch = Some(!side);
            }
        });
        if let Some(on) = switch {
            self.set_side_by_side(on);
        }
        ui.add_space(6.0);
        if let Some(i) = pick {
            self.select_station(i);
        }
    }
}

/// A right-aligned form label in the first grid column (family form style).
fn form_label(ui: &mut egui::Ui, text: &str, width: f32) {
    let galley = egui::WidgetText::from(RichText::new(text).color(MUTED)).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    );
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(width.max(galley.size().x), 24.0),
        egui::Sense::hover(),
    );
    let pos = egui::pos2(
        rect.right() - galley.size().x,
        rect.center().y - galley.size().y / 2.0,
    );
    ui.painter().galley(pos, galley, MUTED);
}

/// Shorten a path for a fixed-width field: keep the last components.
fn short_path(path: &Path, max_chars: usize) -> String {
    let full = path.display().to_string();
    if full.chars().count() <= max_chars {
        return full;
    }
    let tail: String = full
        .chars()
        .rev()
        .take(max_chars.saturating_sub(2))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    match tail.find('/') {
        Some(i) => format!("…{}", &tail[i..]),
        None => format!("…{tail}"),
    }
}

fn tag(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.label(RichText::new(text).size(10.5).color(color));
}

/// Blink phase for warning badges (500 ms, as in IV); asks for the next frame.
fn blink_on(ctx: &egui::Context) -> bool {
    ctx.request_repaint_after(Duration::from_millis(250));
    (ctx.input(|i| i.time) * 2.0) as i64 % 2 == 0
}

// ------------------------------------------------------------ left rail

impl App {
    fn group_connectable(&self) -> bool {
        matches!(self.link, Link::Disconnected)
            && !self.prefs.parked
            && self.reconnecting.is_none()
            && self.busy.is_none()
    }

    fn group_disconnectable(&self) -> bool {
        self.connected()
            && self.fresh_reading()
            && self.state() == RunState::Reset
            && self.latest.as_ref().is_some_and(|s| s.mv == Some(0.))
            && self.busy.is_none()
            && self.pending_run.is_none()
            && self.logging.is_none()
    }

    fn connection_row(&mut self, ui: &mut egui::Ui) {
        let mut any = false;
        let mut online = false;
        let mut safe = true;
        self.for_each_station(|app| {
            any |= app.group_connectable();
            online |= app.connected();
            safe &= if app.connected() {
                app.group_disconnectable()
            } else {
                app.reconnecting.is_none() && !matches!(app.link, Link::Connecting)
            };
        });
        ui.horizontal(|ui| {
            let w = (ui.available_width() - ui.spacing().item_spacing.x) / 2.;
            if ui
                .add_enabled(
                    any,
                    egui::Button::new("All Connect").min_size(Vec2::new(w, 24.)),
                )
                .on_hover_text(
                    "Connect unused ports for enabled furnaces. Skips furnaces set aside.",
                )
                .on_disabled_hover_text("No offline furnaces in use")
                .clicked()
            {
                self.for_each_station(|app| {
                    if app.group_connectable() {
                        app.connect()
                    }
                });
            }
            if ui
                .add_enabled(
                    online && safe,
                    egui::Button::new("All Disconnect").min_size(Vec2::new(w, 24.)),
                )
                .on_hover_text("Disconnect all idle furnaces. This does not switch power.")
                .on_disabled_hover_text(
                    "Requires fresh data, Reset, zero output, no pending work and no logging",
                )
                .clicked()
            {
                self.for_each_station(|app| {
                    if app.group_disconnectable() {
                        app.worker.send(Request::Disconnect)
                    }
                });
            }
        });
    }

    fn config_card(&mut self, ui: &mut egui::Ui) {
        let info = self.info();
        rail_card(ui, |ui| {
            ui.label(RichText::new("Config").size(13.));
            let field_width = ui.available_width() - ui.spacing().item_spacing.x - 72.;
            ui.horizontal(|ui| {
                let shown = short_path(&self.recipe_path, 24);
                // Read-only: Browse picks or names the file.
                egui::Frame::new()
                    .fill(INPUT)
                    .stroke(Stroke::new(0.7_f32, BORDER))
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_width(field_width - 18.);
                        ui.add(egui::Label::new(RichText::new(shown).color(TEXT)).truncate());
                    })
                    .response
                    .on_hover_text(format!("Recipe file\n{}", self.recipe_path.display()));
                self.browse_menu(ui, &info);
            });
            ui.add_space(4.);
            ui.horizontal(|ui| {
                let third = ((ui.available_width() - 16.0) / 3.0).max(40.0);
                if ui
                    .add_sized([third, 26.0], egui::Button::new("New"))
                    .on_hover_text("Start an empty recipe in the editor (the controller is not touched)")
                    .clicked()
                {
                    if self.dirty {
                        self.confirm = Some(Confirm::New);
                    } else {
                        self.new_recipe();
                    }
                }
                if ui
                    .add_sized([third, 26.0], egui::Button::new("Open"))
                    .on_hover_text("Open this recipe file from the PC into the editor (the controller is not touched)")
                    .clicked()
                {
                    let path = self.recipe_path.clone();
                    self.open_or_ask(path, &info);
                }
                if ui
                    .add_sized([third, 26.0], egui::Button::new("Save"))
                    .on_hover_text("Save the editor to this recipe file on the PC (the controller is not touched)")
                    .clicked()
                {
                    let path = self.recipe_path.clone();
                    self.save_recipe(&path, &info);
                }
            });
            ui.add_space(4.);
            self.connection_row(ui);
        });
    }

    fn new_recipe(&mut self) {
        self.file_name.clear();
        self.recipe = Recipe {
            name: "New recipe".into(),
            ..Recipe::default()
        };
        self.origin = Origin::New;
        self.dirty = false;
    }

    fn run_request(&self, n: u8) -> Request {
        Request::RunReviewed {
            number: n,
            recipe: self.recipe.clone(),
            limit: self.prefs.max_sp,
            require_log: self.start_log_on_run || self.logging.is_some(),
        }
    }

    fn connection_source(&self, simulate: bool) -> Source {
        if self.prefs.es100 {
            Source::Es100 {
                port: self.prefs.serial_port.clone(),
                simulation: simulate.then_some(self.prefs.sim_speed),
            }
        } else if simulate {
            Source::Simulation {
                speed: self.prefs.sim_speed,
            }
        } else {
            Source::Usb {
                port: Some(self.prefs.port.clone()).filter(|p| !p.is_empty()),
            }
        }
    }

    fn connection_problem(&self, simulation: bool) -> Option<String> {
        if self.prefs.parked {
            return Some("Choose Use on the furnace card first".into());
        }
        if self.reconnecting.is_some() {
            return Some("Already reconnecting".into());
        }
        if simulation {
            return None;
        }
        let p = &self.prefs;
        let port = p.assigned_port();
        if p.es100 && port.is_empty() {
            return Some("Choose a serial port in Device".into());
        }
        for (i, other) in self.stations.iter().enumerate() {
            if i == self.sel {
                continue;
            }
            let q = &other.prefs;
            let reserved = match other.link {
                Link::Connected { simulated, .. } => !simulated,
                Link::Connecting => true,
                Link::Disconnected => other.reconnecting.is_some(),
            };
            if !p.es100 && !q.es100 && port.is_empty() && (reserved || !q.simulation) {
                return Some("Choose a fixed USB port for each MILA-5000 in Device".into());
            }
            if reserved
                && ((!port.is_empty() && q.assigned_port().eq_ignore_ascii_case(port))
                    || (!p.es100 && !q.es100 && q.port.is_empty()))
            {
                return Some(format!("Check the port assigned to furnace {}", q.name));
            }
        }
        None
    }

    fn connect(&mut self) {
        if let Some(reason) = self.connection_problem(self.simulation()) {
            self.collapsed = false;
            self.device_open = true;
            self.note(Level::Warn, reason);
            return;
        }
        let source = self.connection_source(self.simulation());
        self.link = Link::Connecting;
        self.worker.send(Request::Connect {
            source,
            node: self.prefs.node,
        });
    }

    fn browse_menu(&mut self, ui: &mut egui::Ui, info: &ControllerInfo) {
        let dir = self.prefs.recipe_dir.clone();
        egui::containers::menu::MenuButton::from_button(
            egui::Button::new("Browse").min_size(Vec2::new(72., 24.)),
        )
        .ui(ui, |ui| {
            ui.set_min_width(260.0);
            ui.label(RichText::new(short_path(&dir, 40)).small().color(MUTED))
                .on_hover_text(dir.display().to_string());
            ui.separator();
            let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
                .map(|it| {
                    it.filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|p| p.to_string_lossy().ends_with(".anneal.json"))
                        .collect()
                })
                .unwrap_or_default();
            files.sort();
            if files.is_empty() {
                ui.label(RichText::new("No recipe files yet").color(MUTED));
            }
            for path in files {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .trim_end_matches(".anneal.json")
                    .to_string();
                if ui.button(&name).clicked() {
                    self.open_or_ask(path.clone(), info);
                    ui.close();
                }
            }
            ui.separator();
            ui.label(RichText::new("Save as").small().color(MUTED));
            ui.horizontal(|ui| {
                if self.file_name.is_empty() {
                    self.file_name = sanitize(&self.recipe.name);
                }
                ui.add(egui::TextEdit::singleline(&mut self.file_name).desired_width(170.0));
                if ui.button("Save").clicked() {
                    let path = dir.join(format!("{}.anneal.json", sanitize(&self.file_name)));
                    self.recipe_path = path.clone();
                    self.save_recipe(&path, info);
                    ui.close();
                }
            });
        });
    }

    fn open_recipe(&mut self, path: &Path, info: &ControllerInfo) {
        match recipe_file::load(path, info.unit_label()) {
            Ok(recipe) => {
                self.recipe = recipe;
                self.file_name.clear();
                self.origin = Origin::File(path.to_path_buf());
                self.dirty = false;
                self.note(Level::Info, format!("Opened {}", path.display()));
            }
            Err(e) => self.note(Level::Error, e),
        }
    }

    fn save_recipe(&mut self, path: &Path, info: &ControllerInfo) {
        let result = path
            .parent()
            .map(std::fs::create_dir_all)
            .unwrap_or(Ok(()))
            .map_err(|e| e.to_string())
            .and_then(|_| recipe_file::save(path, &self.recipe, info.unit_label()));
        match result {
            Ok(()) => {
                self.note(Level::Info, format!("Saved {}", path.display()));
                // A copy of an unedited program still matches the controller.
                if self.dirty || !matches!(self.origin, Origin::Loaded(_) | Origin::Written(_)) {
                    self.origin = Origin::File(path.to_path_buf());
                    self.dirty = false;
                }
            }
            Err(e) => self.note(Level::Error, format!("Save failed: {e}")),
        }
    }

    /// One card per furnace, the same for every furnace (family live
    /// monitor): identity, Device and Stop, live temperature, trace and details.
    /// The look follows the state: running (amber accent), stopped, not
    /// connected (dimmed); the selected furnace has the selection outline.
    /// Returns true when the card was clicked (select it).
    fn station_card(&mut self, ui: &mut egui::Ui, selected: bool, monitor: bool) -> bool {
        let info = self.info();
        let unit = info.unit_label().to_string();
        let connected = self.connected();
        let operating = self.operating();
        let s = self.latest.clone();
        let open = monitor || !self.collapsed;
        let fill = if self.prefs.parked {
            BG
        } else if operating {
            lerp_color(PANEL, AMBER, 0.06)
        } else {
            PANEL
        };
        let stroke = if selected {
            Stroke::new(1.0_f32, SELECTION)
        } else {
            Stroke::new(0.7_f32, BORDER)
        };
        let mut stop = false;
        let response = egui::Frame::new()
            .fill(fill)
            .stroke(stroke)
            .corner_radius(10)
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if !monitor {
                    ui.spacing_mut().item_spacing.y = 2.;
                }
                let (state, color) = match &self.link {
                    Link::Connected { .. } if !self.fresh_reading() && self.latest.is_some() => {
                        ("Stale", AMBER)
                    }
                    Link::Connected { .. } => ("Connected", TEAL),
                    Link::Connecting => ("Connecting", AMBER),
                    Link::Disconnected if self.reconnecting.is_some() => ("Retrying", AMBER),
                    Link::Disconnected if self.prefs.parked => ("Unused", MUTED),
                    Link::Disconnected => ("Disconnected", MUTED),
                };
                let title = format!("{} · {}", self.title(), self.prefs.model());
                ui.horizontal(|ui| {
                    ui.set_row_height(16.);
                    let w = ui.available_width() - 90.;
                    ui.allocate_ui_with_layout(
                        Vec2::new(w, 16.),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(egui::Label::new(RichText::new(&title).size(13.)).truncate())
                                .on_hover_text(&title);
                        },
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new(state).small().color(color));
                    });
                });
                let simulation = match &self.link {
                    Link::Connected { simulated, .. } => *simulated,
                    _ => self.simulation(),
                };
                let source = if simulation {
                    "Simulation"
                } else if !self.prefs.assigned_port().is_empty() {
                    self.prefs.assigned_port()
                } else if self.prefs.es100 {
                    "Serial"
                } else {
                    "Rear USB"
                };
                let source = source.to_owned();
                ui.horizontal(|ui| {
                    let width = ui.available_width();
                    let action = if matches!(self.link, Link::Connecting) {
                        100.
                    } else {
                        86.
                    };
                    let space = (width - action - 8.).max(70.);
                    if monitor || self.prefs.parked {
                        ui.add_sized(
                            [space, 24.],
                            egui::Label::new(RichText::new(source).color(MUTED))
                                .halign(Align::Min)
                                .truncate(),
                        );
                    } else {
                        let label = format!(
                            "{}  Device · {source}",
                            if self.device_open { "▾" } else { "▸" }
                        );
                        if ui
                            .add_sized([space, 24.], egui::Button::new(&label).truncate())
                            .on_hover_text(format!("{label} — connection and port settings"))
                            .clicked()
                        {
                            self.device_open = !self.device_open;
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let size = Vec2::new(action, 24.);
                        let reconnecting = self.reconnecting.is_some();
                        match &self.link {
                            Link::Connected { .. } => {
                                if ui
                                    .add(stop_button("Stop").min_size(size))
                                    .on_hover_text(format!(
                                        "Stop furnace {} now (controller Reset)",
                                        self.prefs.name
                                    ))
                                    .clicked()
                                {
                                    stop = true;
                                }
                            }
                            Link::Disconnected if self.prefs.parked => {
                                if ui
                                    .add(egui::Button::new("Use").min_size(size))
                                    .on_hover_text(
                                        "Restore controls without connecting or switching power",
                                    )
                                    .clicked()
                                {
                                    self.prefs.parked = false;
                                    self.collapsed = false;
                                    self.device_open = true;
                                    self.commit_prefs();
                                }
                            }
                            Link::Disconnected if reconnecting => {
                                if ui
                                    .add(egui::Button::new("Cancel").min_size(size))
                                    .on_hover_text("Stop reconnecting")
                                    .clicked()
                                {
                                    self.worker.send(Request::Disconnect);
                                }
                            }
                            Link::Disconnected => {
                                if ui
                                    .add(egui::Button::new("Connect").min_size(size))
                                    .on_hover_text("Open this furnace's controller (reads only)")
                                    .clicked()
                                {
                                    self.connect();
                                }
                            }
                            Link::Connecting => {
                                ui.add_enabled(false, egui::Button::new("Connecting…"));
                            }
                        }
                    });
                });
                if self.prefs.parked {
                    return;
                }
                if self.device_open && !monitor {
                    self.device_section(ui, &info);
                }
                if !connected
                    && !self.prefs.parked
                    && self.reconnecting.is_none()
                    && matches!(self.link, Link::Disconnected)
                    && let Some(reason) = self.connection_problem(self.simulation())
                {
                    ui.add(egui::Label::new(RichText::new(reason).small().color(AMBER)).wrap());
                }
                if let Some(reason) = &self.reconnecting {
                    ui.colored_label(AMBER, "Lost contact · Retrying")
                        .on_hover_text(reason);
                }
                ui.separator();
                // Family live monitor: quantity, origin, freshness, badge;
                // the run state on the right.
                let simulated = matches!(
                    self.link,
                    Link::Connected {
                        simulated: true,
                        ..
                    }
                );
                ui.horizontal(|ui| {
                    ui.label(RichText::new("PV").strong().color(PV_COLOR));
                    if connected || !self.history.is_empty() {
                        tag(
                            ui,
                            if simulated {
                                "SIM"
                            } else if self.prefs.es100 {
                                "SERIAL"
                            } else {
                                "USB"
                            },
                            MUTED,
                        );
                    }
                    let (state, color) = self.live_state();
                    tag(ui, state, color);
                    // Reserved badge slot (family geometry): never resizes the card.
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(34.0, 14.0), egui::Sense::hover());
                    if let Some(badge) = self.live_badge() {
                        let on = blink_on(ui.ctx());
                        ui.painter()
                            .rect_filled(rect, 3.0, if on { STOP } else { BUTTON });
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            badge,
                            egui::FontId::proportional(9.0),
                            Color32::WHITE,
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.state_chip(ui);
                    });
                });
                let input_error = s.as_ref().is_some_and(|s| s.input_error());
                let pv_text = match s.as_ref() {
                    Some(_) if input_error => "Input error".to_string(),
                    Some(s) => s.pv.map(|v| self.temp(v)).unwrap_or("—".into()),
                    None => "—".into(),
                };
                // Same row height either way, so the card never jumps.
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 30.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        if input_error {
                            ui.label(RichText::new(pv_text).size(22.0).color(ERROR))
                                .on_hover_text("The thermocouple input is out of range or open");
                        } else {
                            let color = if connected && s.is_some() {
                                PV_COLOR
                            } else {
                                MUTED
                            };
                            ui.label(RichText::new(pv_text).size(22.0).monospace().color(color));
                            ui.label(RichText::new(&unit).size(20.0).monospace().color(color));
                        }
                        if !open {
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let sp = s
                                    .as_ref()
                                    .and_then(|s| s.sp)
                                    .filter(|_| connected)
                                    .map(|v| self.temp(v))
                                    .unwrap_or("—".into());
                                ui.label(RichText::new(sp).monospace().color(SP_COLOR));
                                ui.label(RichText::new("SP").small().strong().color(SP_COLOR));
                            });
                        }
                    },
                );
                // 6 px output bar (family bar; MV is 0–100 %, so it is unipolar).
                let (bar, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), 6.0),
                    egui::Sense::hover(),
                );
                ui.painter().rect_filled(bar, 3.0, BUTTON);
                if let Some(mv) = s.as_ref().and_then(|s| s.mv).filter(|_| connected) {
                    let mut fill = bar;
                    fill.set_width(bar.width() * (mv / 100.0).clamp(0.0, 1.0) as f32);
                    ui.painter().rect_filled(fill, 3.0, MV_COLOR);
                }
                ui.add_space(4.0);
                let spark_h = if monitor { 140.0 } else { 44.0 };
                if self.history.is_empty() {
                    // Same height as the plot, so every card is the same size.
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width(), spark_h + 14.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_stroke(
                        rect,
                        6.0,
                        Stroke::new(0.7_f32, BORDER),
                        egui::StrokeKind::Inside,
                    );
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        if connected {
                            "Waiting for the first reading"
                        } else {
                            "Live plot · Connect to start"
                        },
                        egui::FontId::proportional(12.0),
                        MUTED,
                    );
                } else {
                    self.sparkline(ui, &unit, spark_h, false);
                }
                // Reserved status line: progress while running, otherwise
                // the state in words.
                self.status_line(ui);
                if !monitor {
                    ui.horizontal(|ui| {
                        let label = if open { "▾  Details" } else { "▸  Details" };
                        if ui
                            .small_button(label)
                            .on_hover_text("Setpoint, heater output and alarms")
                            .clicked()
                        {
                            self.collapsed = open;
                        }
                        if let Some(s) = s.as_ref() {
                            let alarms = s.alarms_text();
                            let active = !alarms.is_empty();
                            let text = if active {
                                format!("AL · {alarms}")
                            } else {
                                format!(
                                    "MV  {} %",
                                    s.mv.map_or_else(|| "—".into(), |v| format!("{v:.1}"))
                                )
                            };
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&text).small().color(if active {
                                            AMBER
                                        } else {
                                            MV_COLOR
                                        }),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(text);
                            });
                        }
                    });
                }
                if open {
                    ui.add_space(6.0);
                    self.live_values(ui, &unit, s.as_ref());
                    ui.add_space(4.0);
                    self.alarm_row(ui, &info, s.as_ref());
                }
            })
            .response;
        if stop {
            self.emergency_stop("card Stop");
        }
        // Passive click test: does not take clicks from the card's own widgets.
        !selected && ui.input(|i| i.pointer.primary_clicked()) && response.hovered()
    }

    /// Device: source, unit no., label, USB port (editable while
    /// disconnected) and the controller model once connected.
    fn device_section(&mut self, ui: &mut egui::Ui, info: &ControllerInfo) {
        let connected = self.connected();
        let forced = self.force_simulation;
        ui.push_id("device", |ui| {
                ui.spacing_mut().item_spacing.y=4.;
                if self.prefs.es100 && connected {
                    ui.weak(format!("ES100 · {} programs · mm:ss", self.stored.len()));
                    ui.weak(if matches!(self.link,Link::Connected{simulated:true,..}) {
                        "Simulation"
                    } else {
                        &self.prefs.serial_port
                    });
                } else if let Link::Connected { label, .. } = &self.link {
                    ui.label(
                        RichText::new(format!(
                            "{} v{}.{:02} · {} × {} seg · {}",
                            info.model.split_whitespace().next().unwrap_or("E5AR-T"),
                            info.version >> 8,
                            info.version & 0xFF,
                            info.program_count,
                            info.segments_per_program,
                            info.time_unit.label()
                        ))
                        .small()
                        .color(MUTED),
                    )
                    .on_hover_text(label.as_str());
                }
                if connected {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Disconnect to change these")
                                .small()
                                .color(MUTED),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !self.state().is_controlling()
                                        && self.busy.is_none()
                                        && self.pending_run.is_none(),
                                    egui::Button::new("Disconnect"),
                                )
                                .on_disabled_hover_text(
                                    "Stop the furnace and finish pending operations first",
                                )
                                .on_hover_text(
                                    "Close this connection and its log. Power stays unchanged.",
                                )
                                .clicked()
                            {
                                self.worker.send(Request::Disconnect);
                            }
                        });
                    });
                }
                ui.add_enabled_ui(
                    matches!(self.link, Link::Disconnected) && self.reconnecting.is_none(),
                    |ui| {
                        egui::Grid::new("device-grid")
                            .num_columns(2)
                            .spacing([8.0, 6.0])
                            .show(ui, |ui| {
                                form_label(ui, "Furnace", 64.);
                                let mut es = self.prefs.es100;
                                ui.horizontal(|ui| {
                                    ui.selectable_value(&mut es, false, "MILA-5000");
                                    ui.selectable_value(&mut es, true, "MILA-3000");
                                });
                                if es != self.prefs.es100 {
                                    self.prefs.es100 = es;
                                    self.prefs.program = 1;
                                    self.info = None;
                                    self.alarms = None;
                                    self.history.clear();
                                    self.last_run = None;
                                    self.origin = Origin::New;
                                    self.confirm = None;
                                    self.stored.clear();
                                }
                                ui.end_row();
                                let hardware = if es { "Front RS-232C" } else { "Rear USB" };
                                form_label(ui, "Source", 64.0);
                                ui.add_enabled_ui(!forced, |ui| {
                                    egui::ComboBox::from_id_salt("source")
                                        .width(150.0)
                                        .selected_text(if self.simulation() {
                                            "Simulation"
                                        } else {
                                            hardware
                                        })
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut self.prefs.simulation,
                                                false,
                                                hardware,
                                            )
                                            .on_hover_text(if es {
                                                "ES100 front port · 9600 8E2 · unit 00"
                                            } else {
                                                "OMRON K3SC USB-RS485 bridge, 0590:001C"
                                            });
                                            ui.selectable_value(
                                                &mut self.prefs.simulation,
                                                true,
                                                "Simulation",
                                            );
                                        });
                                })
                                .response
                                .on_disabled_hover_text(
                                    "Started with --simulate: simulation only for this run",
                                );
                                ui.end_row();
                                form_label(ui, "Unit no.", 64.0);
                                if es {
                                    ui.label("00   ·   9600 8E2");
                                } else {
                                    ui.add(
                                        egui::DragValue::new(&mut self.prefs.node).range(0..=99),
                                    );
                                }
                                ui.end_row();
                                form_label(ui, "Label", 64.0);
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.prefs.label)
                                        .hint_text("e.g. MILA-5000 north")
                                        .desired_width(150.0)
                                        .char_limit(24),
                                )
                                .on_hover_text("Shown on the card, the selector and the plots");
                                ui.end_row();
                                if !self.simulation() && es {
                                    form_label(ui, "Serial port", 64.);
                                    let port = &mut self.prefs.serial_port;
                                    egui::ComboBox::from_id_salt("es100-port")
                                        .width(150.)
                                        .selected_text(if port.is_empty() {
                                            "Choose port"
                                        } else {
                                            port.as_str()
                                        })
                                        .show_ui(ui, |ui| {
                                            let mut ports =
                                                serialport::available_ports().unwrap_or_default();
                                            ports.sort_by_key(|p| {
                                                (
                                                    p.port_name.starts_with("/dev/ttyS"),
                                                    p.port_name.clone(),
                                                )
                                            });
                                            if ports.is_empty() {
                                                ui.weak("No serial ports found");
                                            }
                                            for p in ports {
                                                let label = match p.port_type {
                                                    serialport::SerialPortType::UsbPort(u) => {
                                                        format!(
                                                            "{} · {}",
                                                            p.port_name,
                                                            u.manufacturer.unwrap_or_default()
                                                        )
                                                    }
                                                    _ => p.port_name.clone(),
                                                };
                                                ui.selectable_value(port, p.port_name, label);
                                            }
                                        });
                                    ui.end_row();
                                } else if !self.simulation() {
                                    form_label(ui, "USB port", 64.0);
                                    usb_port_combo(ui, &mut self.prefs.port);
                                    ui.end_row();
                                }
                                if self.simulation() {
                                    form_label(ui, "Speed", 64.0);
                                    ui.add(
                                        egui::DragValue::new(&mut self.prefs.sim_speed)
                                            .range(1.0..=200.0)
                                            .suffix(" ×"),
                                    );
                                    ui.end_row();
                                }
                            });
                    },
                );
                if matches!(self.link,Link::Disconnected) && self.reconnecting.is_none()
                    && ui.button("Set aside").on_hover_text("Keep this furnace configured but out of monitoring until Use. Power is unchanged.").clicked(){
                    self.prefs.parked=true;
                    self.confirm=None;
                    self.commit_prefs();
                }
                if self.stations.len() > 1
                    && matches!(self.link, Link::Disconnected)
                    && self.reconnecting.is_none()
                    && ui
                        .small_button("Remove this furnace")
                        .on_hover_text("Remove it from this window; its settings are deleted")
                        .clicked()
                {
                    self.remove_pending = Some(self.sel);
                }
            });
    }

    /// Filled chip: RUNNING / HOLD (amber), STOPPED, END, OFFLINE.
    fn state_chip(&self, ui: &mut egui::Ui) {
        let state = self.latest.as_ref().map(|s| s.run_state);
        let (text, fill, color) = match (self.connected(), state) {
            (false, _) => ("OFFLINE", BUTTON, MUTED),
            (true, Some(RunState::Running | RunState::Wait | RunState::Standby)) => {
                ("RUNNING", AMBER, BG)
            }
            (true, Some(RunState::Hold)) => ("HOLD", AMBER, BG),
            (true, Some(RunState::End)) => ("END", BUTTON, PLOT_BLUE),
            (true, Some(RunState::Reset)) => ("STOPPED", BUTTON, MUTED),
            (true, Some(other)) => (other.label(), BUTTON, ERROR),
            (true, None) => ("—", BUTTON, MUTED),
        };
        egui::Frame::new()
            .fill(fill)
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(8, 1))
            .show(ui, |ui| {
                ui.label(RichText::new(text).size(10.0).strong().color(color))
            });
    }

    /// One reserved two-row block under the plot: run progress while the
    /// controller runs, otherwise the state, program and any automatic stop.
    fn status_line(&self, ui: &mut egui::Ui) {
        let h = if self.operating() { 30.0 } else { 15.0 };
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), h),
            Layout::top_down(Align::Min),
            |ui| {
                ui.set_min_height(h);
                if let Some((time, _)) = &self.trip {
                    ui.label(
                        RichText::new(format!("Automatic stop at {time}"))
                            .small()
                            .color(ERROR),
                    );
                } else if self.operating() {
                    self.run_progress(ui);
                } else {
                    let program = self
                        .latest
                        .as_ref()
                        .and_then(|s| s.program)
                        .map(|p| format!(" · program {p}"))
                        .unwrap_or_default();
                    let text = match &self.link {
                        Link::Connected { .. } if !self.fresh_reading() => {
                            "Waiting for fresh readings".to_string()
                        }
                        Link::Connected { .. } => match self.state() {
                            RunState::End => format!("Program ended{program}"),
                            RunState::Reset
                                if self.latest.as_ref().is_some_and(|s| s.mv == Some(0.)) =>
                            {
                                format!("Stopped{program} · heating off")
                            }
                            RunState::Reset => format!("Reset{program} · check output"),
                            _ => "Controller state unknown".to_string(),
                        },
                        Link::Connecting => "Connecting…".to_string(),
                        Link::Disconnected if self.history.is_empty() => {
                            "Not connected · Connect reads the controller".to_string()
                        }
                        Link::Disconnected => "Not connected · last trace kept".to_string(),
                    };
                    ui.label(RichText::new(text).small().color(MUTED));
                }
            },
        );
    }

    /// SP and MV (family two-column values) and the program number.
    fn live_values(&self, ui: &mut egui::Ui, unit: &str, s: Option<&Snapshot>) {
        ui.columns(2, |cols| {
            let sp = s
                .and_then(|s| s.sp)
                .map(|v| format!("{} {unit}", self.temp(v)));
            let mv = s.and_then(|s| s.mv).map(|v| format!("{v:.1} %"));
            for (ui, (name, value, color, hint)) in cols.iter_mut().zip([
                ("SP", sp, SP_COLOR, "Controller setpoint"),
                ("MV", mv, MV_COLOR, "Heater output"),
            ]) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(name).strong().color(color))
                        .on_hover_text(hint);
                    tag(ui, if name == "SP" { "SETPOINT" } else { "OUTPUT" }, MUTED);
                });
                ui.label(
                    RichText::new(value.unwrap_or("—".into()))
                        .size(17.0)
                        .monospace()
                        .color(if s.is_some() { color } else { MUTED }),
                );
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Program").small().color(MUTED));
            ui.label(
                RichText::new(
                    s.and_then(|s| s.program)
                        .map(|p| p.to_string())
                        .unwrap_or("—".into()),
                )
                .small()
                .monospace(),
            );
        });
    }

    fn es100_alarm_row(&self, ui: &mut egui::Ui, s: Option<&Snapshot>) {
        let d = s
            .filter(|v| v.es100 && self.fresh_reading())
            .map(|v| v.diagnostics)
            .unwrap_or_default();
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.;
            for ((name, description), value) in [
                ("Wait", "Wait alarm"),
                ("Heater", "Heater burnout alarm"),
                ("Count", "ON/OFF count alarm"),
            ]
            .into_iter()
            .zip(d.flags())
            {
                let (state, fill, color) = match value {
                    Some(true) if name == "Heater" => ("ON", STOP, Color32::WHITE),
                    Some(true) => ("ON", BUTTON, AMBER),
                    Some(false) => ("off", BUTTON, TEXT),
                    None => ("—", BUTTON, MUTED),
                };
                egui::Frame::new()
                    .fill(fill)
                    .corner_radius(5)
                    .inner_margin(egui::Margin::symmetric(5, 2))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(format!("{name} {state}"))
                                .small()
                                .color(color),
                        )
                    })
                    .response
                    .on_hover_text(format!(
                        "{description} · {}",
                        if value.is_none() {
                            "unavailable"
                        } else {
                            state
                        }
                    ));
            }
        });
        let events = d.events_text();
        let groups = d.errors_text();
        let line = format!("Events {events}  ·  Errors {groups}");
        let color = if groups == "none" && d.events.is_some() {
            MUTED
        } else {
            AMBER
        };
        ui.add(egui::Label::new(RichText::new(&line).small().color(color)).truncate())
        .on_hover_text(format!("{line}\nActive event numbers and raw error group codes. Check assignments on the panel."));
    }

    /// Alarm 1–4 chips and one reserved line for an automatic Reset or a
    /// heating warning. Over-temperature alarms are red when ON; deviation
    /// alarms (ON whenever PV is above SP on this furnace) are amber.
    fn alarm_row(&self, ui: &mut egui::Ui, info: &ControllerInfo, s: Option<&Snapshot>) {
        if self.prefs.es100 {
            self.es100_alarm_row(ui, s);
        } else {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Alarms").small().color(MUTED));
                for n in 1..=4 {
                    let alarm = self.alarms.map(|a| a[n - 1]);
                    let on = s.is_some_and(|s| s.alarm(n));
                    let over = alarm.is_some_and(|a| a.is_over_temperature());
                    let used = alarm.is_none_or(|a| a.kind != 0);
                    let (fill, text) = match (on, over) {
                        (true, true) => (STOP, Color32::WHITE),
                        (true, false) => (BUTTON, AMBER),
                        (false, _) if used => (BUTTON, TEXT),
                        _ => (BUTTON, MUTED),
                    };
                    let label = if over {
                        format!("AL{n} OT")
                    } else {
                        format!("AL{n}")
                    };
                    let hover = match alarm {
                        Some(a) => format!(
                            "Alarm {n}: {} — {}{}",
                            a.kind_label(),
                            a.condition(info),
                            if on { " · ON now" } else { " · off" }
                        ),
                        None => format!("Alarm {n}{}", if on { ": ON now" } else { "" }),
                    };
                    egui::Frame::new()
                        .fill(fill)
                        .corner_radius(6)
                        .inner_margin(egui::Margin::symmetric(6, 1))
                        .show(ui, |ui| ui.label(RichText::new(label).small().color(text)))
                        .response
                        .on_hover_text(hover);
                }
            });
        }
        let over = self
            .alarms
            .and_then(|a| a.into_iter().find(Alarm::is_over_temperature))
            .map(|a| a.condition(info));
        let guard = if self.prefs.auto_reset {
            "auto-stop on"
        } else {
            "auto-stop OFF"
        };
        ui.label(
            RichText::new(match (&over, self.connected()) {
                (Some(c), _) => format!("Over-temperature alarm: {c} · {guard}"),
                (None, true) if self.prefs.es100 => format!("PV and output monitoring · {guard}"),
                (None, true) => format!("No over-temperature alarm on the controller · {guard}"),
                (None, false) => format!("Alarms are read on connect · {guard}"),
            })
            .small()
            .color(
                if over.is_none() && self.connected() || !self.prefs.auto_reset {
                    AMBER
                } else {
                    MUTED
                },
            ),
        );
        // Reserved line: trip first, then the stall warning.
        let (text, color) = match (&self.trip, &self.stall) {
            (Some((time, reason)), _) => (format!("Automatic stop at {time}: {reason}"), ERROR),
            (None, Some(stall)) => (stall.clone(), AMBER),
            (None, None) => (" ".to_string(), MUTED),
        };
        ui.add(egui::Label::new(RichText::new(text).small().color(color)).wrap());
    }

    /// LIVE / STALE / HELD / WAITING, as in IV and TRKR. STALE: no sample
    /// for three poll intervals. HELD: disconnected, last trace kept.
    fn fresh_reading(&self) -> bool {
        self.connected()
            && self
                .latest_at
                .is_some_and(|at| at.elapsed().as_secs_f64() <= 3. * self.prefs.interval_s.max(1.))
    }
    fn live_state(&self) -> (&'static str, Color32) {
        match (self.connected(), self.latest_at) {
            (true, Some(_)) if !self.fresh_reading() => ("STALE", AMBER),
            (true, Some(_)) => ("LIVE", PLOT_BLUE),
            (true, None) => ("WAITING", MUTED),
            (false, _) if !self.history.is_empty() => ("HELD", MUTED),
            (false, _) => ("", MUTED),
        }
    }

    /// Text for the reserved badge slot: an automatic stop or an
    /// over-temperature alarm that is on.
    fn live_badge(&self) -> Option<&'static str> {
        if self.trip.is_some() {
            Some("STOP")
        } else if self.runaway.is_some() {
            Some("MV 0")
        } else {
            None
        }
    }

    /// PV and SP over the last minutes under the live value (family live
    /// monitor). The window grows from one to ten minutes: a furnace changes
    /// over minutes, so the family's 30 s would show a flat line.
    fn sparkline(&self, ui: &mut egui::Ui, unit: &str, height: f32, large: bool) {
        let now = self.history.back().map(|s| s.t).unwrap_or(0.0);
        let first = self.history.front().map(|s| s.t).unwrap_or(now);
        let window = (now - first).clamp(60.0, 600.0);
        let recent = || {
            self.history
                .iter()
                .rev()
                .take_while(move |s| now - s.t <= window)
        };
        let pv: Vec<[f64; 2]> = recent()
            .filter_map(|s| s.pv.map(|v| [(s.t - now) / 60.0, v]))
            .collect();
        let sp: Vec<[f64; 2]> = recent()
            .filter_map(|s| s.sp.map(|v| [(s.t - now) / 60.0, v]))
            .collect();
        // At least 10 degrees tall, so noise does not look like a swing.
        let (lo, hi) = pv
            .iter()
            .chain(&sp)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), p| {
                (lo.min(p[1]), hi.max(p[1]))
            });
        let mut plot = Plot::new(("sparkline", self.sel, large))
            .height(height)
            .show_background(false)
            .show_axes([true, true])
            .show_grid([true, true])
            .allow_drag(false)
            .allow_zoom(false)
            .allow_scroll(false)
            .allow_boxed_zoom(false)
            .include_x(-window / 60.0)
            .include_x(0.0)
            .label_formatter(|_, _| String::new());
        if large {
            plot = plot
                .legend(Legend::default().background_alpha(0.45))
                .y_axis_label(format!("Temperature ({unit})"))
                .x_axis_label("Time relative to latest reading (min)");
        }
        if lo.is_finite() && hi - lo < 10.0 {
            let mid = (lo + hi) / 2.0;
            plot = plot.include_y(mid - 5.0).include_y(mid + 5.0);
        }
        plot.show(ui, |p| {
            p.line(
                Line::new("SP", PlotPoints::from(sp))
                    .color(SP_COLOR)
                    .width(1.0_f32)
                    .style(LineStyle::dashed_dense()),
            );
            p.line(
                Line::new("PV", PlotPoints::from(pv))
                    .color(PV_COLOR)
                    .width(1.5_f32),
            );
        });
        if large {
            return;
        }
        let age = match self.latest_at {
            Some(at) if self.connected() => {
                format!("updated {:.1} s ago", at.elapsed().as_secs_f64())
            }
            _ if !self.history.is_empty() => "held".to_string(),
            _ => "no data".to_string(),
        };
        ui.label(
            RichText::new(format!("Time · min ago · {unit} · {age}"))
                .size(9.0)
                .color(MUTED),
        );
    }

    fn settings_card(&mut self, ui: &mut egui::Ui) {
        let temp_unit = self.info().unit_label();
        let title = if self.stations.len() > 1 {
            format!("Settings · {}", self.title())
        } else {
            "Settings".to_string()
        };
        rail_card(ui, |ui| {
            ui.horizontal(|ui| {
                let arrow = if self.settings_open { "▾" } else { "▸" };
                if ui
                    .small_button(arrow)
                    .on_hover_text("Show or hide the settings")
                    .clicked()
                {
                    self.settings_open = !self.settings_open;
                }
                ui.label(RichText::new(&title).size(13.));
            });
            if !self.settings_open {
                return;
            }
            ui.add_space(4.0);
            egui::Grid::new("settings-grid")
                .num_columns(2)
                .spacing([8.0, 6.0])
                .show(ui, |ui| {
                    form_label(ui, "Poll interval", 82.0);
                    ui.add(
                        egui::DragValue::new(&mut self.prefs.interval_s)
                            .range(0.5..=60.0)
                            .speed(0.1)
                            .fixed_decimals(1)
                            .suffix(" s"),
                    );
                    ui.end_row();
                    form_label(ui, "SP limit", 82.0);
                    ui.add(
                        egui::DragValue::new(&mut self.prefs.max_sp)
                            .range(0.0..=1300.0)
                            .speed(5.0)
                            .suffix(format!(" {temp_unit}")),
                    )
                    .on_hover_text(
                        "Highest setpoint this app will write into a program. The controller's own limits still apply.",
                    );
                    ui.end_row();
                    form_label(ui, "Safety", 82.0);
                    ui.checkbox(&mut self.prefs.auto_reset, "Auto-stop")
                        .on_hover_text(format!(
                            "While a program runs, stop it (controller Reset) when the over-temperature alarm turns ON, the thermocouple input fails, PV exceeds the program's highest SP by {PEAK_MARGIN:.0} {temp_unit} or the SP limit by {OVERSHOOT_MARGIN:.0} {temp_unit}, or PV rises with output at 0 %. The furnace's own interlocks still apply."
                        ));
                    ui.end_row();
                    form_label(ui, "Log folder", 82.0);
                    path_field(ui, &mut self.prefs.log_dir);
                    ui.end_row();
                    form_label(ui, "Recipes", 82.0);
                    path_field(ui, &mut self.prefs.recipe_dir);
                    ui.end_row();
                });
        });
    }
}

fn rail_card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        });
}

fn path_field(ui: &mut egui::Ui, path: &mut PathBuf) {
    let mut text = path.display().to_string();
    let response = ui
        .add(egui::TextEdit::singleline(&mut text).desired_width(150.0))
        .on_hover_text(text.clone());
    if response.changed() {
        *path = PathBuf::from(text);
    }
}

// ------------------------------------------------------------ center

impl App {
    /// The center follows the work: edit a recipe (no plot), watch a run
    /// (plot and segment progress), then review the last run (plot and
    /// editor) until the next Run or Close.
    fn center(&mut self, ui: &mut egui::Ui) {
        self.station_selector(ui);
        self.alert_banners(ui);
        let locked = self.api.as_ref().is_some_and(control::Api::owned);
        if locked {
            self.api_banner(ui);
            ui.add_space(6.0);
        }
        self.control_bar(ui, locked);
        // Reads and writes replace the editor, and a pending Run starts what
        // the controller holds: no edits until they finish.
        let locked = locked || self.busy.is_some() || self.pending_run.is_some();
        ui.add_space(8.0);
        let mode = self.center_mode();
        if self.side_by_side() {
            self.plot_columns(ui, locked, mode);
            return;
        }
        match mode {
            CenterMode::Edit => {
                let available = self.connected() || !self.history.is_empty();
                if available {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.preview_profile, false, "Live plot");
                        ui.selectable_value(&mut self.preview_profile, true, "Program profile");
                        if !self.preview_profile {
                            let (state, color) = self.live_state();
                            tag(ui, state, color);
                        }
                    });
                }
                let preview = !available || self.preview_profile;
                if !preview {
                    let height = (ui.available_height() * 0.52).max(100.);
                    self.live_plot(ui, height);
                }
                ui.separator();
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), ui.available_height()),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.add_enabled_ui(!locked, |ui| self.segments(ui, preview))
                            .inner
                    },
                );
            }
            CenterMode::Run => {
                self.run_progress(ui);
                ui.add_space(4.0);
                // The step list keeps the room its rows need (up to 40 %);
                // it scrolls beyond that.
                let rows = self.running_recipe().map_or(3, |r| r.segments.len()) as f32;
                let list_h = (44.0 + (rows + 1.0) * 26.0).min(ui.available_height() * 0.4);
                let plot_h = (ui.available_height() - list_h - 12.0).max(160.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), plot_h),
                    Layout::top_down(Align::Min),
                    |ui| self.trend_plot(ui),
                );
                ui.add_space(4.0);
                ui.separator();
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), ui.available_height()),
                    Layout::top_down(Align::Min),
                    |ui| self.segment_progress(ui),
                );
            }
            CenterMode::Review => {
                let mut close = false;
                ui.horizontal(|ui| {
                    let (start, end) = self.last_run.unwrap_or_default();
                    ui.label(RichText::new("Last run").strong());
                    ui.label(
                        RichText::new(format!(
                            "{} · {}",
                            e5ar::format_duration(end - start),
                            self.last_run_note.as_deref().unwrap_or("ended")
                        ))
                        .color(MUTED),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close = ui
                            .button("Close plot")
                            .on_hover_text(
                                "Back to the recipe editor; the next Run starts a new plot",
                            )
                            .clicked();
                    });
                });
                // The table keeps the room its rows need (up to half the
                // height); the last-run plot gets the rest.
                let table_h = self.table_height().min(ui.available_height() * 0.5);
                let plot_h = (ui.available_height() - table_h - 14.0).max(160.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), plot_h),
                    Layout::top_down(Align::Min),
                    |ui| self.trend_plot(ui),
                );
                ui.add_space(6.0);
                ui.separator();
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), ui.available_height()),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.add_enabled_ui(!locked, |ui| self.segments(ui, false))
                            .inner
                    },
                );
                if close {
                    self.last_run = None;
                }
            }
        }
    }

    /// Side-by-side layout: chosen and more than one furnace.
    fn side_by_side(&self) -> bool {
        !self.prefs.parked && self.stations[0].prefs.side_by_side && self.active_indices().len() > 1
    }

    fn set_side_by_side(&mut self, on: bool) {
        let first = &mut self.stations[0];
        first.prefs.side_by_side = on;
        first.saved_prefs.side_by_side = on;
        if self.capture.is_none() {
            self.save_all_prefs();
        }
    }

    /// Every furnace's run plot in its own column (up to three), then the
    /// selected furnace's steps below. A click on a column header selects it.
    fn plot_columns(&mut self, ui: &mut egui::Ui, locked: bool, mode: CenterMode) {
        if mode == CenterMode::Run {
            self.run_progress(ui);
        }
        ui.add_space(4.0);
        let active = self.active_indices();
        let n = active.len();
        let gap = 10.0;
        let width = ((ui.available_width() - gap * (n as f32 - 1.0)) / n as f32).max(120.0);
        let height = (ui.available_height() * 0.58).max(200.0);
        let mut pick = None;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for i in active {
                let selected = self.sel;
                self.sel = i;
                ui.allocate_ui_with_layout(
                    Vec2::new(width, height),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(width);
                        if self.plot_header(ui, i == selected) {
                            pick = Some(i);
                        }
                        self.trend_plot(ui);
                    },
                );
                self.sel = selected;
            }
        });
        if let Some(i) = pick {
            self.select_station(i);
        }
        ui.add_space(4.0);
        ui.separator();
        let size = Vec2::new(ui.available_width(), ui.available_height());
        ui.allocate_ui_with_layout(size, Layout::top_down(Align::Min), |ui| match mode {
            CenterMode::Run => self.segment_progress(ui),
            CenterMode::Review => {
                ui.add_enabled_ui(!locked, |ui| self.segments(ui, false));
            }
            CenterMode::Edit => {
                ui.add_enabled_ui(!locked, |ui| self.segments(ui, true));
            }
        });
    }

    /// Column header over a side-by-side plot: furnace, state, PV and Stop.
    /// Returns true when the header was clicked.
    fn plot_header(&mut self, ui: &mut egui::Ui, selected: bool) -> bool {
        let connected = self.connected();
        let mut stop = false;
        let response = ui
            .horizontal(|ui| {
                station_dot(ui, self.sel);
                let title = RichText::new(self.title()).strong();
                ui.label(if selected {
                    title.color(TEXT)
                } else {
                    title.color(MUTED)
                });
                if let Some(s) = self.latest.as_ref() {
                    ui.label(RichText::new(state_text(s.run_state)).small().color(MUTED));
                    if let Some(pv) = s.pv {
                        ui.label(
                            RichText::new(format!(
                                "{} {}",
                                self.temp(pv),
                                self.info().unit_label()
                            ))
                            .monospace()
                            .color(PV_COLOR),
                        );
                    }
                }
                if let Some(badge) = self.live_badge() {
                    tag(ui, badge, ERROR);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(connected, stop_button("Stop"))
                        .on_hover_text(format!(
                            "Stop furnace {} now (controller Reset)",
                            self.title()
                        ))
                        .clicked()
                    {
                        stop = true;
                    }
                });
            })
            .response;
        if selected {
            let r = response.rect;
            ui.painter().line_segment(
                [
                    egui::pos2(r.left(), r.bottom() + 2.0),
                    egui::pos2(r.right(), r.bottom() + 2.0),
                ],
                Stroke::new(2.0_f32, station_color(self.sel)),
            );
        }
        ui.add_space(4.0);
        if stop {
            self.emergency_stop("plot Stop");
        }
        response
            .interact(egui::Sense::click())
            .on_hover_text("Select this furnace")
            .clicked()
    }

    fn center_mode(&self) -> CenterMode {
        if self.state().is_operating() && self.run_start.is_some() {
            CenterMode::Run
        } else if self.last_run.is_some() {
            CenterMode::Review
        } else {
            CenterMode::Edit
        }
    }

    /// The controller reports Run or Hold.
    fn operating(&self) -> bool {
        self.latest
            .as_ref()
            .is_some_and(|s| s.run_state.is_operating())
    }

    /// The editor's recipe when it is the program running on the controller.
    fn running_recipe(&self) -> Option<&Recipe> {
        let running = self.latest.as_ref().and_then(|s| s.program)?;
        (matches!(self.origin, Origin::Loaded(n) | Origin::Written(n) if n as i32 == running)
            && !self.dirty)
            .then_some(&self.recipe)
    }

    /// Run progress: one bar for the whole program (segment widths by time),
    /// with the current segment, time left and the expected end.
    fn run_progress(&self, ui: &mut egui::Ui) {
        let Some(s) = self.latest.as_ref() else {
            return;
        };
        let seg = s.segment.unwrap_or(0).max(1) as usize;
        let left = s.segment_remaining_s.unwrap_or(0.0);
        let recipe = self.running_recipe();
        let info = self.info();
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 10.0), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        let mut text = if s.es100 {
            format!("Step {}", seg - 1)
        } else {
            format!("Segment {seg}")
        };
        if let Some(r) = recipe {
            let total = r.total_seconds().max(1.0);
            let cur = r.segments.get(seg - 1).map(|x| x.time_s).unwrap_or(0.0);
            let mut x = rect.left();
            for (i, segment) in r.segments.iter().enumerate() {
                let w = rect.width() * (segment.time_s / total) as f32;
                let cell = egui::Rect::from_min_size(
                    egui::pos2(x, rect.top()),
                    Vec2::new((w - 2.0).max(1.0), rect.height()),
                );
                painter.rect_filled(cell, 3.0, BUTTON);
                let fill = if i + 1 < seg {
                    1.0
                } else if i + 1 == seg {
                    ((cur - left) / segment.time_s.max(1e-9)).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                if fill > 0.0 {
                    let mut f = cell;
                    f.set_width(cell.width() * fill);
                    painter.rect_filled(
                        f,
                        3.0,
                        if i + 1 == seg {
                            PROFILE_COLOR
                        } else {
                            PROFILE_COLOR.gamma_multiply(0.55)
                        },
                    );
                }
                x += w;
            }
            let rest: f64 = r.segments.iter().skip(seg).map(|x| x.time_s).sum::<f64>() + left;
            let end = OffsetDateTime::now_utc().to_offset(self.offset)
                + time::Duration::seconds_f64(rest);
            let target = r.segments.get(seg - 1).map(|x| x.sp).unwrap_or_default();
            let prev = if seg >= 2 {
                r.segments.get(seg - 2).map(|x| x.sp)
            } else {
                None
            };
            let kind = match prev {
                Some(p) if (p - target).abs() < 1e-6 => {
                    format!("Hold {} {}", self.temp(target), info.unit_label())
                }
                _ => format!("→ {} {}", self.temp(target), info.unit_label()),
            };
            text = format!(
                "{} · {kind} · {} left · ends {:02}:{:02}",
                if s.es100 {
                    format!("Step {}", seg - 1)
                } else {
                    format!("{seg}/{}", r.segments.len())
                },
                e5ar::format_duration(left),
                end.hour(),
                end.minute()
            );
        } else {
            painter.rect_filled(rect, 3.0, BUTTON);
            text = format!("{text} · {} left", e5ar::format_duration(left));
        }
        if s.run_state == RunState::Hold {
            ui.label(
                RichText::new(format!("Held (heating on) · {text}"))
                    .small()
                    .color(AMBER),
            );
        } else {
            ui.label(RichText::new(text).small().color(MUTED));
        }
    }

    /// Read-only segment list during a run, the current segment highlighted.
    fn segment_progress(&self, ui: &mut egui::Ui) {
        let info = self.info();
        let s = self.latest.as_ref();
        let seg = s.and_then(|s| s.segment).unwrap_or(0) as usize;
        let left = s.and_then(|s| s.segment_remaining_s).unwrap_or(0.0);
        ui.horizontal(|ui| {
            section_title(
                ui,
                if self.prefs.es100 {
                    "ES100 steps · zero-based"
                } else {
                    "Segments"
                },
            );
        });
        let Some(recipe) = self.running_recipe() else {
            ui.add_space(6.0);
            let msg = match s.and_then(|s| s.program) {
                Some(p) => {
                    format!("Program {p} is running — choose Program {p} above to see its steps")
                }
                None => "Choose this program above to see its steps".to_string(),
            };
            ui.label(RichText::new(msg).color(MUTED));
            return;
        };
        egui::ScrollArea::vertical()
            .id_salt("segment-progress")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("segment-progress-grid")
                    .num_columns(5)
                    .spacing([18.0, 4.0])
                    .min_row_height(22.0)
                    .show(ui, |ui| {
                        let steps = step_kinds(recipe);
                        for h in ["#", "Step", "Target", "Duration", "State"] {
                            ui.label(RichText::new(h).small().color(MUTED));
                        }
                        ui.end_row();
                        for (i, segment) in recipe.segments.iter().enumerate() {
                            let n = i + 1;
                            let (state, color) = if n < seg {
                                ("done".to_string(), MUTED)
                            } else if n == seg {
                                (
                                    format!("running · {} left", e5ar::format_duration(left)),
                                    PROFILE_COLOR,
                                )
                            } else {
                                ("next".to_string(), TEXT)
                            };
                            let strong = n == seg;
                            let cell = |t: String| {
                                let r = RichText::new(t).color(color);
                                if strong { r.strong() } else { r }
                            };
                            ui.label(
                                cell(format!("{:>2}", if self.prefs.es100 { i } else { n }))
                                    .monospace(),
                            );
                            ui.label(cell(steps[i].label().to_string()));
                            ui.label(cell(format!(
                                "{} {}",
                                self.temp(segment.sp),
                                info.unit_label()
                            )));
                            ui.label(cell(e5ar::format_duration(segment.time_s)));
                            ui.label(cell(state));
                            ui.end_row();
                        }
                    });
            });
    }

    /// Send the Run held back for a program switch once the controller reports
    /// that program selected and stopped; give up (starting nothing) otherwise.
    fn start_pending_run(&mut self) {
        let Some((n, since)) = self.pending_run else {
            return;
        };
        let Some(s) = self.latest.as_ref() else {
            return;
        };
        if s.run_state != RunState::Reset {
            self.pending_run = None;
            self.note(
                Level::Warn,
                format!("Run of program {n} cancelled: the controller left Stopped"),
            );
        } else if since.elapsed() > PENDING_RUN_TIMEOUT || !self.editor_matches(n) {
            self.pending_run = None;
            self.note(
                Level::Error,
                format!("Run canceled. Review program {n} and the controller selection."),
            );
        } else if s.program == Some(n as i32) && self.busy.is_none() {
            self.pending_run = None;
            self.worker.send(self.run_request(n));
        }
    }

    /// True when the editor shows exactly what program `n` holds on the
    /// controller (read or written and verified, not edited since).
    fn editor_matches(&self, n: u8) -> bool {
        matches!(self.origin, Origin::Loaded(m) | Origin::Written(m) if m == n) && !self.dirty
    }

    /// What the editor holds relative to the chosen program, and what to do next.
    fn editor_status(&self) -> (String, Color32) {
        let n = self.prefs.program;
        if !self.connected() {
            return if self.dirty {
                ("Edited (offline)".into(), AMBER)
            } else if matches!(self.origin, Origin::File(_)) {
                ("From file (offline)".into(), MUTED)
            } else {
                ("Offline".into(), MUTED)
            };
        }
        match &self.origin {
            Origin::Loaded(m) | Origin::Written(m) if *m == n && !self.dirty => {
                ("✓ Saved".into(), TEAL)
            }
            Origin::Loaded(m) | Origin::Written(m) if *m == n => ("Edited · unsaved".into(), AMBER),
            Origin::Loaded(m) | Origin::Written(m) => {
                (format!("From program {m} · not saved"), AMBER)
            }
            Origin::File(_) => ("From file · not saved".into(), AMBER),
            Origin::New => ("New · not saved".into(), AMBER),
        }
    }

    fn save_as_menu(&mut self, ui: &mut egui::Ui, idle: bool) {
        let used: usize = self.stored.iter().map(|&(_, k)| k as usize).sum();
        let valid = idle
            && self.state() == RunState::Reset
            && self.pending_run.is_none()
            && used + self.recipe.segments.len() <= 400
            && self.stored.len() < 99
            && es100_control::check_recipe(&self.recipe, &self.limits()).is_ok();
        ui.add_enabled_ui(valid, |ui| {
            ui.menu_button("Save as…", |ui| {
                ui.label(format!(
                    "Empty programs · {} free steps",
                    400usize.saturating_sub(used)
                ));
                egui::ScrollArea::vertical()
                    .max_height(200.)
                    .show(ui, |ui| {
                        for id in 1..=99 {
                            if !self.stored.iter().any(|&(k, _)| k == id)
                                && ui.button(format!("Program {id}")).clicked()
                            {
                                self.confirm = Some(Confirm::Create(id));
                                ui.close();
                            }
                        }
                    });
            });
        });
    }

    fn write_block_reason(&self) -> Option<String> {
        if !self.connected() {
            return Some("Connect first".into());
        }
        if self.busy.is_some() || self.pending_run.is_some() {
            return Some("Busy".into());
        }
        if self.state() != RunState::Reset {
            return Some(format!(
                "Save needs the program stopped (now {})",
                state_text(self.state())
            ));
        }
        if self.prefs.es100 {
            if !self.stored.iter().any(|&(id, _)| id == self.prefs.program) {
                return Some("Choose Save as to create a new program".into());
            }
            if let Some(&(_, count)) = self
                .stored
                .iter()
                .find(|&&(id, _)| id == self.prefs.program)
                && count as usize != self.recipe.segments.len()
            {
                return Some(format!(
                    "Use Save as for {} steps or match this slot ({count})",
                    self.recipe.segments.len()
                ));
            }
            return es100_control::check_recipe(&self.recipe, &self.limits()).err();
        }
        let issues = self.recipe.validate(&self.info(), &self.limits());
        issues.first().map(|i| format!("Fix: {i}"))
    }

    /// The centre's control bar. First line (always): program, editor
    /// state, Run/Hold/Stop, log and Emergency stop. Second line (unless
    /// collapsed): name, profile, Save and Revert. Emergency stop stays
    /// enabled under API control; everything else follows `locked`.
    /// Centre top: a Program card (number, state, name, profile, Save) and a
    /// Run card (state, Run/Hold/Stop, log, Emergency stop) beside it.
    fn control_bar(&mut self, ui: &mut egui::Ui, locked: bool) {
        let info = self.info();
        let gap = 10.0;
        let available = ui.available_width();
        let stacked = available < 590.;
        let run_w = if stacked {
            available
        } else {
            (available - 314.).clamp(274., 300.)
        };
        let program_w = if stacked {
            available
        } else {
            available - run_w - gap
        };
        let min_h = 118.0;
        let layout = if stacked {
            Layout::top_down(Align::Min)
        } else {
            Layout::left_to_right(Align::Min)
        };
        ui.allocate_ui_with_layout(Vec2::new(available, 0.), layout, |ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(
                Vec2::new(program_w, 0.0),
                Layout::top_down(Align::Min),
                |ui| {
                    card(ui, |ui| {
                        ui.set_min_height(min_h);
                        ui.add_enabled_ui(!locked, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                section_title(ui, "Program");
                                ui.add_space(4.0);
                                self.program_picker(ui, &info);
                                self.busy_note(ui);
                            });
                            ui.add_space(4.0);
                            self.program_details(ui, &info);
                        });
                    });
                },
            );
            ui.allocate_ui_with_layout(Vec2::new(run_w, 0.0), Layout::top_down(Align::Min), |ui| {
                card(ui, |ui| {
                    ui.set_min_height(min_h);
                    ui.horizontal(|ui| {
                        section_title(ui, "Run");
                        let (text, color) = self.run_status();
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(RichText::new(text).color(color));
                        });
                    });
                    ui.add_space(4.0);
                    ui.add_enabled_ui(!locked, |ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), 30.0),
                            Layout::right_to_left(Align::Center),
                            |ui| self.run_buttons(ui),
                        );
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!locked, |ui| self.log_button(ui));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            self.emergency_button(ui);
                        });
                    });
                });
            });
        });
    }

    /// "Running · 2/3", "Held", "Stopped" … for the Run card.
    fn run_status(&self) -> (String, Color32) {
        if !self.connected() {
            return ("Not connected".into(), MUTED);
        }
        let Some(s) = self.latest.as_ref() else {
            return ("—".into(), MUTED);
        };
        let seg = |s: &Snapshot| match (s.panel_step(), self.running_recipe()) {
            (Some(n), _) if s.es100 => format!(" · step {n}"),
            (Some(n), Some(r)) => format!(" · segment {n}/{}", r.segments.len()),
            (Some(n), None) => format!(" · segment {n}"),
            _ => String::new(),
        };
        match s.run_state {
            RunState::Running | RunState::Wait | RunState::Standby => {
                (format!("Running{}", seg(s)), AMBER)
            }
            RunState::Hold => (format!("Held{}", seg(s)), AMBER),
            RunState::End => ("Ended".into(), PLOT_BLUE),
            RunState::Reset => ("Stopped".into(), MUTED),
            other => (state_text(other).into(), ERROR),
        }
    }

    fn emergency_button(&mut self, ui: &mut egui::Ui) {
        let label = if self.stations.len() > 1 {
            format!("Emergency stop {}", self.prefs.name)
        } else {
            "Emergency stop".to_string()
        };
        if ui
            .add_enabled(self.connected(), stop_button(&label))
            .on_hover_text(format!("Stop the program and the control output now ({EMERGENCY_KEY}). Always available while connected, also under API control."))
            .on_disabled_hover_text("Not connected: stop the program on the controller's front panel")
            .clicked()
        {
            self.emergency_stop("button");
        }
    }

    /// Program number (opens it like a document) and the editor state.
    fn program_picker(&mut self, ui: &mut egui::Ui, info: &ControllerInfo) {
        let idle = self.busy.is_none() && self.pending_run.is_none();
        let n = self.prefs.program;
        let mut choice = n;
        ui.add_enabled_ui(
            idle && !(self.prefs.es100 && self.state().is_controlling()),
            |ui| {
                egui::ComboBox::from_id_salt("program-no")
                    .width(56.0)
                    .selected_text(format!("{n}"))
                    .show_ui(ui, |ui| {
                        if self.prefs.es100 && self.connected() {
                            for &(k, count) in &self.stored {
                                ui.selectable_value(
                                    &mut choice,
                                    k,
                                    format!("Program {k} · {count} steps"),
                                );
                            }
                            return;
                        }
                        for k in 1..=info.program_count {
                            ui.selectable_value(&mut choice, k, format!("Program {k}"));
                        }
                    })
                    .response
                    .on_hover_text("Choose a program to show, edit and run");
            },
        );
        if choice != n {
            self.switch_program(choice);
        }
        let (text, color) = self.editor_status();
        ui.label(RichText::new(text).color(color));
        // The controller holds another program, or Run is switching to it.
        let selected = self.latest.as_ref().and_then(|s| s.program);
        if let Some((p, _)) = self.pending_run {
            ui.label(
                RichText::new(format!("Switching to program {p}…"))
                    .small()
                    .color(AMBER),
            );
        } else if self.connected() && selected.is_some() && selected != Some(n as i32) {
            ui.label(
                RichText::new(format!(
                    "Controller: program {}",
                    selected.unwrap_or_default()
                ))
                .small()
                .color(AMBER),
            );
        }
    }

    /// Busy spinner or write progress after the program picker.
    fn busy_note(&self, ui: &mut egui::Ui) {
        if let Some((done, total, msg)) = &self.progress {
            ui.add(
                egui::ProgressBar::new(*done as f32 / (*total).max(1) as f32)
                    .text(msg.as_str())
                    .desired_width(180.0)
                    .desired_height(16.0),
            );
        } else if let Some(busy) = &self.busy {
            ui.spinner();
            ui.label(RichText::new(busy).small().color(MUTED));
        }
    }

    /// Recipe name and profile summary, then Save and Revert.
    fn program_details(&mut self, ui: &mut egui::Ui, info: &ControllerInfo) {
        let connected = self.connected();
        let idle = self.busy.is_none() && self.pending_run.is_none();
        let n = self.prefs.program;
        let saved = self.editor_matches(n);
        let write_block = self.write_block_reason();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Name").color(MUTED));
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.recipe.name)
                        .desired_width((ui.available_width() - 4.0).min(320.0))
                        .hint_text("Recipe name"),
                )
                .changed()
            {
                self.dirty = true;
                self.file_name.clear();
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(self.summary(info)).color(MUTED));
            if let Some(extra) = chain_note(&self.recipe) {
                ui.label(RichText::new(extra).color(AMBER));
            }
            if let Some(jump) = self.jump_note(info) {
                let size = info
                    .pv_start
                    .jump(&self.recipe, self.reset_pv(), SP_JUMP_WARN)
                    .unwrap_or_default();
                ui.label(RichText::new(format!("SP jump {size:+.0}")).color(AMBER))
                    .on_hover_text(jump);
            }
        });
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            // Always shown, enabled only with something to save, so the
            // card does not move while editing.
            let block = if saved {
                Some("Nothing to save".to_string())
            } else {
                write_block
            };
            let save = ui
                .add_enabled(block.is_none(), primary_button(&format!("Save to program {n}…")))
                .on_hover_text("Write the editor into this program on the controller, then read it back to verify");
            let save = match &block {
                Some(reason) => save.on_disabled_hover_text(reason.as_str()),
                None => save,
            };
            if save.clicked() {
                self.confirm = Some(Confirm::Write(n));
            }
            if self.prefs.es100 {
                self.save_as_menu(ui,connected && idle);
            }
            let can_revert = !saved && connected && idle && !(self.prefs.es100 && self.state().is_controlling());
            if ui
                .add_enabled(can_revert, egui::Button::new("Revert"))
                .on_hover_text(format!("Discard the edits and load program {n} again"))
                .on_disabled_hover_text(if connected { "No edits" } else { "Connect first" })
                .clicked()
            {
                self.worker.send(Request::ReadProgram(n));
            }
        });
    }

    /// Start or stop the CSV log; the folder and row count are in the tooltip.
    fn log_button(&mut self, ui: &mut egui::Ui) {
        let folder = self.prefs.log_dir.display().to_string();
        if let Some(path) = &self.logging {
            let tip = format!(
                "Recording {} · {} rows\nStop the CSV log",
                path.display(),
                self.log_rows
            );
            if ui
                .add(stop_button(&format!("● REC {}", self.log_rows)))
                .on_hover_text(tip)
                .clicked()
            {
                self.worker.send(Request::StopLog);
            }
        } else if ui
            .add_enabled(self.connected(), egui::Button::new("Start log"))
            .on_hover_text(format!(
                "Record a CSV row every {:.1} s to {folder}",
                self.prefs.interval_s
            ))
            .on_disabled_hover_text("Connect first")
            .clicked()
        {
            let now = OffsetDateTime::now_utc().to_offset(self.offset);
            let path = self.log_path(now);
            self.worker.send(Request::StartLog(path));
        }
    }

    /// Stop, Hold/Resume and Run (right to left).
    fn run_buttons(&mut self, ui: &mut egui::Ui) {
        let connected = self.connected();
        let state = self.state();
        let idle = self.busy.is_none() && self.pending_run.is_none();
        let n = self.prefs.program;
        let matches = self.editor_matches(n);
        let size = Vec2::new(
            ((ui.available_width() - 2. * ui.spacing().item_spacing.x) / 3.).clamp(65., 84.),
            28.0,
        );
        // Stop stays reachable whenever connected, even while busy.
        if ui
            .add_enabled(
                connected
                    && (self.prefs.es100 || state != RunState::Reset || self.pending_run.is_some()),
                stop_button("Stop").min_size(size),
            )
            .on_hover_text("Stop the program and the control output (controller Reset)")
            .clicked()
        {
            self.pending_run = None;
            self.worker.send(Request::Run(RunCommand::Reset));
        }
        let operating = connected && self.busy.is_none() && state.is_operating();
        // Hold pauses the program timer only; heating continues at the
        // current SP. Advance is not offered (a misclick could skip to a
        // later segment); the API and CLI still provide it.
        if state == RunState::Hold {
            if ui
                .add_enabled(operating, primary_button("Resume").min_size(size))
                .on_hover_text("Continue the program timer from where it was held")
                .clicked()
            {
                self.worker.send(Request::Run(RunCommand::ReleaseHold));
            }
        } else if ui
            .add_enabled(operating, egui::Button::new("Hold").min_size(size))
            .on_hover_text("Pause the program timer and keep the current SP. Heating continues; use Stop to turn it off.")
            .clicked()
        {
            self.worker.send(Request::Run(RunCommand::Hold));
        }
        let can_run =
            connected && idle && state == RunState::Reset && matches && self.run_block(n).is_none();
        let reason = if !connected {
            "Connect first".to_string()
        } else if state == RunState::End {
            "Program ended: Stop first, then Run".to_string()
        } else if state != RunState::Reset {
            "A program is already running".to_string()
        } else if !matches {
            format!("Save program {n} first: Run starts only what the editor shows")
        } else {
            self.run_block(n).unwrap_or_else(|| "Busy".into())
        };
        if ui
            .add_enabled(can_run, primary_button(&format!("Run {n}…")).min_size(size))
            .on_hover_text(format!("Start program {n} on the controller"))
            .on_disabled_hover_text(reason)
            .clicked()
        {
            self.confirm = Some(Confirm::Run(n, UNCHECKED));
        }
    }

    /// Show another program: load it now, or ask first when the editor holds
    /// edits or a file that would be lost.
    fn switch_program(&mut self, n: u8) {
        if self.dirty {
            self.confirm = Some(Confirm::Switch(n));
            return;
        }
        self.prefs.program = n;
        if self.connected() {
            self.worker.send(Request::ReadProgram(n));
        }
    }

    fn live_plot(&self, ui: &mut egui::Ui, height: f32) {
        if self.history.is_empty() {
            let (rect, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), height),
                egui::Sense::hover(),
            );
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                if self.connected() {
                    "Waiting for first reading"
                } else {
                    "Not connected"
                },
                egui::FontId::proportional(13.),
                MUTED,
            );
        } else {
            self.sparkline(ui, self.info().unit_label(), height, true);
        }
    }

    /// Show the current or last run, or recent readings for an idle furnace.
    fn trend_plot(&mut self, ui: &mut egui::Ui) {
        let info = self.info();
        let window = self
            .run_start
            .map(|start| (start, None))
            .or(self.last_run.map(|(start, end)| (start, Some(end))));
        let Some((start, end)) = window else {
            self.live_plot(ui, ui.available_height().max(40.));
            return;
        };
        let in_run = |t: f64| t >= start - 1e-6 && end.is_none_or(|e| t <= e + 1e-6);
        let x = |t: f64| (t - start) / 60.0;
        let pv: PlotPoints = self
            .history
            .iter()
            .filter(|s| in_run(s.t))
            .filter_map(|s| s.pv.map(|v| [x(s.t), v]))
            .collect();
        let sp: PlotPoints = self
            .history
            .iter()
            .filter(|s| in_run(s.t))
            .filter_map(|s| s.sp.map(|v| [x(s.t), v]))
            .collect();
        let show_profile = matches!(self.origin, Origin::Loaded(n) | Origin::Written(n)
                if self.latest.as_ref().and_then(|s| s.program) == Some(n as i32))
            && !self.dirty;
        let simulated = matches!(
            self.link,
            Link::Connected {
                simulated: true,
                ..
            }
        );
        let unit = info.unit_label().to_string();
        // IV rule: auto-fit until the user drags or box-zooms; double-click
        // restores it. The wheel never scrolls the plot.
        let plot = Plot::new(("trend", self.sel, start.to_bits()))
            .legend(Legend::default().background_alpha(0.45))
            .x_axis_label(if simulated {
                "Program time (min, simulated)"
            } else {
                "Program time (min)"
            })
            .y_axis_label(format!("Temperature ({unit})"))
            .show_background(false)
            .allow_scroll(false)
            .include_x(0.0)
            .include_y(0.0)
            .allow_drag(true)
            .allow_boxed_zoom(true)
            .auto_bounds(true)
            .height(ui.available_height());
        plot.show(ui, |p| {
            if show_profile {
                let pts: PlotPoints = self
                    .recipe
                    .profile(info.pv_start.start_sp(&self.recipe, self.run_start_pv))
                    .into_iter()
                    .map(|[t, v]| [t / 60.0, v])
                    .collect();
                p.line(
                    Line::new("Program", pts)
                        .color(PROFILE_COLOR)
                        .width(1.2_f32)
                        .style(LineStyle::dotted_dense()),
                );
            }
            p.line(
                Line::new("SP", sp)
                    .color(SP_COLOR)
                    .width(1.4_f32)
                    .style(LineStyle::dashed_loose()),
            );
            p.line(Line::new("PV", pv).color(PV_COLOR).width(2.0_f32));
        });
    }

    /// Height the segment editor needs: title, rows, add buttons, options
    /// and any messages.
    fn table_height(&self) -> f32 {
        let issues = self.recipe.validate(&self.info(), &self.limits()).len() as f32;
        34.0 + (self.recipe.segments.len() as f32 + 1.0) * 30.0 + 76.0 + issues * 18.0
    }

    /// Segment editor; `preview` draws the profile above the table.
    fn segments(&mut self, ui: &mut egui::Ui, preview: bool) {
        let info = self.info();
        let limits = self.limits();
        let issues = self.recipe.validate(&info, &limits);
        let full = self.recipe.segments.len() >= info.segments_per_program as usize;
        let full_text = format!("{} segments is the maximum", info.segments_per_program);
        ui.horizontal(|ui| {
            section_title(
                ui,
                if self.prefs.es100 {
                    "Steps · MILA-3000"
                } else {
                    "Segments"
                },
            );
            ui.label(
                RichText::new(format!(
                    "{} / {}",
                    self.recipe.segments.len(),
                    info.segments_per_program
                ))
                .small()
                .color(MUTED),
            );
        });
        ui.add_space(2.0);
        let es = self.prefs.es100;
        let issue_for = |n: usize| issues.iter().find(|i| i.segment == Some(n));
        // Start of segment 1 as the controller will see it (PV Start setting).
        let start = info.pv_start.start_sp(&self.recipe, self.reset_pv());
        let res = info.time_unit.resolution();
        let max_t = info.time_unit.max_seconds();
        // Row under the pointer or being edited: highlighted in the profile.
        let mut active: Option<usize> = None;
        // Profile preview on top at full width; the table below, as tall as its
        // rows. The plot space is reserved first and drawn after the table, so
        // it can highlight the row under the pointer in the same frame.
        ui.vertical(|ui| {
            let want = self.table_height() - 34.0;
            let table_h = if preview { want.clamp(110.0, (ui.available_height() * 0.6).max(110.0)) } else { ui.available_height() };
            let plot_h = ui.available_height() - table_h - 8.0;
            let plot_rect = (preview && plot_h >= 120.0)
                .then(|| ui.allocate_space(Vec2::new(ui.available_width(), plot_h)).1);
            if plot_rect.is_some() {
                ui.add_space(8.0);
            }
            let mut remove = None;
            let mut insert = None;
            let mut swap = None;
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), table_h),
                Layout::top_down(Align::Min),
                |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("segments")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let decimals = info.decimals as usize;
                            let unit = info.unit_label();
                            let count = self.recipe.segments.len();
                            let can_remove = count > 1;
                            let mut prev_sp = start;
                            let mut elapsed = 0.0;
                            egui::Grid::new("segment-grid")
                                .num_columns(6)
                                .striped(true)
                                .spacing([6.0, 4.0])
                                .min_row_height(26.0)
                                .show(ui, |ui| {
                                    for (h, tip) in [
                                        ("#", ""),
                                        ("Target", "Temperature at the end of this step"),
                                        ("Time", "Time from the previous target to this one"),
                                        ("Wait", "Wait at the end of this step until the PV reaches the target"),
                                        ("Rate / End", "Rate or Hold, and the time at the end of this step"),
                                        ("", ""),
                                    ] {
                                        let r = ui.label(RichText::new(h).small().color(MUTED));
                                        if !tip.is_empty() {
                                            r.on_hover_text(tip);
                                        }
                                    }
                                    ui.end_row();
                                    let mut edited = false;
                                    for (i, seg) in self.recipe.segments.iter_mut().enumerate() {
                                        let bad = issue_for(i + 1);
                                        let num = ui.label(
                                            RichText::new(format!("{:>2}", if es{i}else{i+1}))
                                                .monospace()
                                                .color(if bad.is_some() { ERROR } else { MUTED }),
                                        );
                                        let mut row = num.rect;
                                        let mut editing = false;
                                        let sp = ui.add_sized(
                                            [78.0, 24.0],
                                            egui::DragValue::new(&mut seg.sp).clamp_existing_to_range(false)
                                                .range(-200.0..=1300.0)
                                                .speed(1.0)
                                                .fixed_decimals(decimals)
                                                .suffix(format!(" {unit}")),
                                        );
                                        editing |= sp.has_focus() || sp.dragged();
                                        if sp.changed() {
                                            // DragValue only rounds the display; keep the value
                                            // at the controller's resolution so Write accepts it.
                                            seg.sp = round_to(seg.sp, info.scale());
                                            edited = true;
                                        }
                                        let time = time_editor(ui, info.time_unit, &mut seg.time_s);
                                        editing |= time.has_focus() || time.dragged();
                                        if time.changed() {
                                            edited = true;
                                        }
                                        if es{ui.weak("—");}else if ui
                                            .checkbox(&mut seg.wait, "")
                                            .on_hover_text("Wait: hold the segment end until PV enters the wait band")
                                            .changed()
                                        {
                                            edited = true;
                                        }
                                        // Rate (editable: sets Time), Hold or Step, then the end time.
                                        let delta = seg.sp - prev_sp;
                                        let label = ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            if let Some(issue) = bad {
                                                ui.add_sized(
                                                    [138.0, 22.0],
                                                    egui::Label::new(
                                                        RichText::new(&issue.message).small().color(ERROR),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(&issue.message);
                                                return;
                                            }
                                            if i == 0 && info.pv_start == e5ar::PvStart::Sp && seg.time_s > 0.0 {
                                                fixed_label(ui, 86.0, RichText::new("Start").color(TEAL))
                                                    .on_hover_text("SP start: sets SP to this target at Run and holds for Time");
                                            } else if seg.time_s <= 0.0 && delta.abs() >= 1e-6 {
                                                fixed_label(ui, 86.0, RichText::new("Step").color(MUTED))
                                                    .on_hover_text("Changes the SP at once (time 0)");
                                            } else if delta.abs() < 1e-6 {
                                                fixed_label(ui, 86.0, RichText::new("Hold").color(TEAL));
                                            } else {
                                                let mut rate = delta.abs() / (seg.time_s / 60.0);
                                                let color = if delta > 0.0 { AMBER } else { PLOT_BLUE };
                                                ui.visuals_mut().override_text_color = Some(color);
                                                let r = ui
                                                    .add_sized(
                                                        [86.0, 22.0],
                                                        egui::DragValue::new(&mut rate).clamp_existing_to_range(false)
                                                            .range(0.1..=999.0)
                                                            .speed(0.1)
                                                            .fixed_decimals(1)
                                                            .prefix(if delta > 0.0 { "+" } else { "−" })
                                                            .suffix(format!(" {unit}/min")),
                                                    )
                                                    .on_hover_text("Drag or type a rate; Time follows");
                                                ui.painter().rect_stroke(
                                                    r.rect,
                                                    4.0,
                                                    Stroke::new(1.0_f32, color.gamma_multiply(0.6)),
                                                    egui::StrokeKind::Inside,
                                                );
                                                ui.visuals_mut().override_text_color = None;
                                                editing |= r.has_focus() || r.dragged();
                                                // Only a real edit changes the time: a rate shown with
                                                // one decimal must not rewrite a loaded program.
                                                if r.changed() && rate > 0.0 {
                                                    let t = delta.abs() / rate * 60.0;
                                                    let t = ((t / res).round() * res).clamp(res, max_t);
                                                    if (t - seg.time_s).abs() > 1e-9 {
                                                        seg.time_s = t;
                                                        edited = true;
                                                    }
                                                }
                                            }
                                            ui.label(
                                                RichText::new(format!("@{}", e5ar::format_duration(elapsed + seg.time_s)))
                                                    .small()
                                                    .color(MUTED),
                                            );
                                        });
                                        let tools = ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 2.0;
                                            if ui
                                                .add_enabled(i > 0, egui::Button::new("↑").small())
                                                .on_hover_text("Move up")
                                                .clicked()
                                            {
                                                swap = Some((i, i - 1));
                                            }
                                            if ui
                                                .add_enabled(i + 1 < count, egui::Button::new("↓").small())
                                                .on_hover_text("Move down")
                                                .clicked()
                                            {
                                                swap = Some((i, i + 1));
                                            }
                                            if ui
                                                .add_enabled(!full, egui::Button::new("+").small())
                                                .on_hover_text("Insert a copy below")
                                                .clicked()
                                            {
                                                insert = Some(i + 1);
                                            }
                                            if ui
                                                .add_enabled(can_remove, egui::Button::new("−").small())
                                                .on_hover_text("Remove")
                                                .on_disabled_hover_text("At least one segment is required")
                                                .clicked()
                                            {
                                                remove = Some(i);
                                            }
                                        });
                                        row = row.union(label.response.rect).union(tools.response.rect);
                                        if editing || ui.rect_contains_pointer(row.expand2(Vec2::new(0.0, 2.0))) {
                                            active = Some(i);
                                        }
                                        prev_sp = seg.sp;
                                        elapsed += seg.time_s;
                                        ui.end_row();
                                    }
                                    if edited {
                                        self.dirty = true;
                                    }
                                });
                            // Add buttons right under the last row, where the next row goes.
                            ui.add_space(2.0);
                            ui.horizontal(|ui| {
                                let last = self.recipe.segments.last().cloned().unwrap_or(Segment {
                                    sp: 25.0,
                                    time_s: 60.0,
                                    rate: None,
                                    wait: false,
                                });
                                if ui
                                    .add_enabled(!full, egui::Button::new("+ Add segment"))
                                    .on_hover_text("Add a copy of the last step")
                                    .on_disabled_hover_text(&full_text)
                                    .clicked()
                                {
                                    self.recipe.segments.push(Segment { wait: false, ..last.clone() });
                                    self.dirty = true;
                                }
                                if ui
                                    .add_enabled(!full, egui::Button::new("+ 30m hold"))
                                    .on_hover_text("Add a step that keeps the last target for 30 min")
                                    .on_disabled_hover_text(&full_text)
                                    .clicked()
                                {
                                    let time_s = 1800.0_f64.min(info.time_unit.max_seconds());
                                    self.recipe.segments.push(Segment { time_s, wait: false, ..last });
                                    self.dirty = true;
                                }
                            });
                            for issue in &issues {
                                ui.label(RichText::new(issue.to_string()).small().color(ERROR));
                            }
                            ui.add_space(4.0);
                            if self.program_options(ui, &info) {
                                self.dirty = true;
                            }
                        });
                },
            );
            if let Some((a, b)) = swap {
                self.recipe.segments.swap(a, b);
                self.dirty = true;
            }
            if let Some(i) = remove
                && self.recipe.segments.len() > 1
            {
                self.recipe.segments.remove(i);
                self.dirty = true;
            }
            if let Some(i) = insert {
                let copy = self.recipe.segments[i - 1].clone();
                self.recipe.segments.insert(i, Segment { wait: false, ..copy });
                self.dirty = true;
            }
            let Some(plot_rect) = plot_rect else { return };
            // Demo capture of the editor shows the highlight on segment 2.
            if active.is_none() && self.capture.as_ref().is_some_and(|c| c.stage == "edit") {
                active = Some(1);
            }
            // Programmed profile preview from the current PV (in Reset) and the
            // controller's PV Start setting.
            let profile: Vec<[f64; 2]> =
                self.recipe.profile(start).into_iter().map(|[t, v]| [t / 60.0, v]).collect();
            let ends: Vec<[f64; 2]> = profile.iter().skip(1).copied().collect();
            let limit = limits.max_sp;
            let peak = self.recipe.segments.iter().map(|s| s.sp).fold(start, f64::max);
            let show_limit = limit <= peak * 1.5 + 20.0;
            let unit = info.unit_label().to_string();
            let decimals = info.decimals as usize;
            let labels = ends.clone();
            let mut plot_ui = ui.new_child(egui::UiBuilder::new().max_rect(plot_rect));
            Plot::new("profile")
                .height(plot_rect.height())
                .width(plot_rect.width())
                .show_background(false)
                .x_axis_label("Program time (min)")
                .allow_scroll(false)
                .allow_drag(false)
                .allow_zoom(false)
                .allow_boxed_zoom(false)
                .include_y(0.0)
                .label_formatter(move |name, value| {
                    if name != "Segment ends" {
                        return String::new();
                    }
                    let nearest = labels
                        .iter()
                        .enumerate()
                        .min_by(|a, b| (a.1[0] - value.x).abs().total_cmp(&(b.1[0] - value.x).abs()));
                    match nearest {
                        Some((k, [t, v])) => format!(
                            "Seg {}: {v:.decimals$} {unit} ({})",
                            k + 1,
                            e5ar::format_duration(t * 60.0)
                        ),
                        None => String::new(),
                    }
                })
                .show(&mut plot_ui, |p| {
                    let base = if active.is_some() { PROFILE_COLOR.gamma_multiply(0.6) } else { PROFILE_COLOR };
                    p.line(Line::new("Program", PlotPoints::from(profile.clone())).color(base).width(2.0_f32));
                    if let Some(i) = active
                        && i + 1 < profile.len()
                    {
                        p.line(
                            Line::new("Selected", PlotPoints::from(vec![profile[i], profile[i + 1]]))
                                .color(PROFILE_COLOR)
                                .width(3.5_f32),
                        );
                    }
                    p.points(Points::new("Segment ends", PlotPoints::from(ends)).color(PROFILE_COLOR).radius(3.0_f32));
                    if show_limit {
                        p.hline(
                            egui_plot::HLine::new("SP limit", limit)
                                .color(STOP)
                                .width(0.8_f32)
                                .style(LineStyle::dashed_dense()),
                        );
                    }
                });
        });
    }
}

// ------------------------------------------------------------ right rail

impl App {
    fn log_box(&mut self, ui: &mut egui::Ui) {
        egui::Frame::new()
            .stroke(Stroke::new(0.7_f32, BORDER))
            .corner_radius(10)
            .inner_margin(egui::Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(ui.available_height());
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        for m in &self.messages {
                            let color = match m.level {
                                Level::Info => TEXT,
                                Level::Warn => AMBER,
                                Level::Error => ERROR,
                            };
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(
                                    RichText::new(&m.time).size(10.5).monospace().color(MUTED),
                                );
                                if let Some((name, i)) = &m.station {
                                    ui.label(
                                        RichText::new(format!("[{name}]"))
                                            .strong()
                                            .color(station_color(*i)),
                                    );
                                }
                                ui.label(RichText::new(&m.text).color(color));
                            });
                        }
                    });
            });
    }

    fn field_table(&mut self, ui: &mut egui::Ui) {
        let s = self.latest.clone();
        let info = self.info();
        let prec = info.decimals as usize;
        let opt = |v: Option<f64>| v.map(|v| format!("{v:.prec$}")).unwrap_or("-".into());
        let mut rows: Vec<(&str, String)> = vec![
            (
                "timestamp",
                s.as_ref()
                    .map(|s| s.timestamp.get(..19).unwrap_or("").replace('T', " "))
                    .unwrap_or("-".into()),
            ),
            (
                "source",
                match &self.link {
                    Link::Connected {
                        simulated: true, ..
                    } => "simulation".into(),
                    Link::Connected { .. } => "controller".into(),
                    _ => "-".into(),
                },
            ),
            ("pv", opt(s.as_ref().and_then(|s| s.pv))),
            ("sp", opt(s.as_ref().and_then(|s| s.sp))),
            (
                "mv_percent",
                s.as_ref()
                    .and_then(|s| s.mv)
                    .map(|v| format!("{v:.1}"))
                    .unwrap_or("-".into()),
            ),
            ("unit", info.unit_label().to_string()),
            (
                "run_state",
                s.as_ref()
                    .map(|s| s.run_state.label().to_string())
                    .unwrap_or("-".into()),
            ),
            (
                "program",
                s.as_ref()
                    .and_then(|s| s.program)
                    .map(|v| v.to_string())
                    .unwrap_or("-".into()),
            ),
            (
                if self.prefs.es100 { "step" } else { "segment" },
                s.as_ref()
                    .and_then(Snapshot::panel_step)
                    .map(|v| v.to_string())
                    .unwrap_or("-".into()),
            ),
            (
                "segment_remaining",
                s.as_ref()
                    .and_then(|s| s.segment_remaining_s)
                    .map(e5ar::format_duration)
                    .unwrap_or("-".into()),
            ),
            (
                "program_elapsed",
                s.as_ref()
                    .and_then(|s| s.program_elapsed_s)
                    .map(e5ar::format_duration)
                    .unwrap_or("-".into()),
            ),
            (
                "status_word",
                s.as_ref()
                    .filter(|s| !s.es100)
                    .map(|s| format!("{:08X}", s.status))
                    .unwrap_or("-".into()),
            ),
            (
                "program_status",
                s.as_ref()
                    .filter(|s| !s.es100)
                    .map(|s| format!("{:08X}", s.program_status))
                    .unwrap_or("-".into()),
            ),
            (
                "heating_output",
                s.as_ref()
                    .map(|s| if s.heating() { "on" } else { "off" }.to_string())
                    .unwrap_or("-".into()),
            ),
            (
                if self.prefs.es100 {
                    "remote_setting"
                } else {
                    "comms_writing"
                },
                s.as_ref()
                    .map(|s| if s.comm_write() { "on" } else { "off" }.to_string())
                    .unwrap_or("-".into()),
            ),
            (
                "eeprom",
                s.as_ref()
                    .map(|s| {
                        if s.es100 {
                            "unavailable"
                        } else if s.ram_dirty() {
                            "RAM differs"
                        } else {
                            "saved"
                        }
                        .to_string()
                    })
                    .unwrap_or("-".into()),
            ),
            (
                "input",
                s.as_ref()
                    .map(|s| {
                        if s.input_error() {
                            "error"
                        } else if s.es100 {
                            "flags unavailable"
                        } else {
                            "ok"
                        }
                        .to_string()
                    })
                    .unwrap_or("-".into()),
            ),
            (
                "alarms_on",
                s.as_ref()
                    .map(|s| {
                        let t = s.alarms_text();
                        if t.is_empty() { "none".to_string() } else { t }
                    })
                    .unwrap_or("-".into()),
            ),
            (
                "auto_reset",
                if self.prefs.auto_reset { "on" } else { "off" }.into(),
            ),
            ("time_unit", info.time_unit.label().to_string()),
            ("samples", self.history.len().to_string()),
            (
                "log_rows",
                if self.logging.is_some() {
                    self.log_rows.to_string()
                } else {
                    "-".into()
                },
            ),
        ];
        if self.prefs.es100 {
            let d = s
                .as_ref()
                .filter(|v| v.es100)
                .map(|v| v.diagnostics)
                .unwrap_or_default();
            let flag = |v: Option<bool>| {
                match v {
                    Some(true) => "ON",
                    Some(false) => "off",
                    None => "unavailable",
                }
                .to_string()
            };
            rows.extend([
                ("waiting", flag(d.wait)),
                ("wait_alarm", flag(d.wait_alarm)),
                ("heater_burnout", flag(d.heater_burnout)),
                ("on_off_count", flag(d.count_alarm)),
                ("events_on", d.events_text()),
                ("error_groups", d.errors_text()),
            ]);
        }
        egui::Frame::new()
            .stroke(Stroke::new(0.7_f32, BORDER))
            .corner_radius(10)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("fields")
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        let half = ((ui.available_width() - 12.0) / 2.0).max(60.0);
                        egui::Grid::new("field-table")
                            .num_columns(2)
                            .striped(true)
                            .spacing([12.0, 6.0])
                            .min_col_width(half)
                            .show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.label(RichText::new("Field").strong())
                                });
                                ui.vertical_centered(|ui| {
                                    ui.label(RichText::new("Value").strong())
                                });
                                ui.end_row();
                                for (k, v) in rows {
                                    ui.label(RichText::new(k).color(MUTED));
                                    ui.add(
                                        egui::Label::new(RichText::new(&v).monospace()).truncate(),
                                    )
                                    .on_hover_text(v);
                                    ui.end_row();
                                }
                            });
                    });
            });
    }
}

fn sanitize(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_ .".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let s = s.trim().to_string();
    if s.is_empty() { "recipe".into() } else { s }
}

/// Edit a duration in the controller's time unit. Returns true when changed.
/// Split seconds into the editor fields (major, minor, tenths) for `unit`.
/// Tenths exist only in mm.ss.d; mm.ss drops any fraction.
fn split_time(unit: TimeUnit, seconds: f64) -> (i64, i64, i64) {
    match unit {
        TimeUnit::HoursMinutes => {
            let m = (seconds / 60.0).round() as i64;
            (m / 60, m % 60, 0)
        }
        TimeUnit::MinutesSeconds => {
            let s = seconds.round() as i64;
            (s / 60, s % 60, 0)
        }
        TimeUnit::MinutesSecondsTenths => {
            let d = (seconds * 10.0).round() as i64;
            let s = d / 10;
            (s / 60, s % 60, d % 10)
        }
    }
}

fn join_time(unit: TimeUnit, major: i64, minor: i64, tenth: i64) -> f64 {
    match unit {
        TimeUnit::HoursMinutes => ((major * 60 + minor) * 60) as f64,
        TimeUnit::MinutesSeconds => (major * 60 + minor) as f64,
        TimeUnit::MinutesSecondsTenths => (major * 60 + minor) as f64 + tenth as f64 / 10.0,
    }
}

/// A left-aligned label in a fixed-width cell.
fn fixed_label(ui: &mut egui::Ui, width: f32, text: RichText) -> egui::Response {
    ui.allocate_ui_with_layout(
        Vec2::new(width, 22.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.label(text)
        },
    )
    .inner
}

/// One compact duration field: shows 10:00 (min:s), 1h05 (h:min) or
/// 10:00.5; drag to change, or type "10", "10:30" or "1:05:00".
fn time_editor(ui: &mut egui::Ui, unit: TimeUnit, seconds: &mut f64) -> egui::Response {
    // Value in the controller's resolution: minutes, seconds or tenths.
    let per = match unit {
        TimeUnit::HoursMinutes => 60.0,
        TimeUnit::MinutesSeconds => 1.0,
        TimeUnit::MinutesSecondsTenths => 0.1,
    };
    let max = join_time(unit, 99, 59, 9) / per;
    let mut v = (*seconds / per).round();
    let response = ui
        .add_sized(
            [64.0, 22.0],
            egui::DragValue::new(&mut v)
                .clamp_existing_to_range(false)
                .range(0.0..=max)
                .speed(match unit {
                    TimeUnit::HoursMinutes => 1.0,
                    TimeUnit::MinutesSeconds => 5.0,
                    TimeUnit::MinutesSecondsTenths => 10.0,
                })
                .custom_formatter(move |v, _| {
                    let (a, b, t) = split_time(unit, v * per);
                    match unit {
                        TimeUnit::HoursMinutes => format!("{a}h{b:02}"),
                        TimeUnit::MinutesSeconds => format!("{a}:{b:02}"),
                        TimeUnit::MinutesSecondsTenths => format!("{a}:{b:02}.{t}"),
                    }
                })
                .custom_parser(move |text| parse_duration(text, unit).map(|s| (s / per).round())),
        )
        .on_hover_text(match unit {
            TimeUnit::HoursMinutes => "Hours and minutes; type 90 for 1h30 or 1:30",
            _ => "Minutes and seconds; type 10 for 10:00 or 10:30",
        });
    if response.changed() {
        *seconds = v * per;
    }
    response
}

/// Parse a typed duration: a bare number is minutes;
/// "a:b" is min:s (h:min); "a:b:c" is h:min:s.
fn parse_duration(text: &str, unit: TimeUnit) -> Option<f64> {
    let text = text.trim().replace('h', ":");
    let parts: Vec<f64> = text
        .split(':')
        .map(|p| p.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()?;
    let big = if unit == TimeUnit::HoursMinutes {
        3600.0
    } else {
        60.0
    };
    let secs = match parts.as_slice() {
        // A bare number is minutes in every unit.
        [a] => a * 60.0,
        [a, b] => a * big + b * big / 60.0,
        [h, m, s] => h * 3600.0 + m * 60.0 + s,
        _ => return None,
    };
    (secs >= 0.0).then_some(secs)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CenterMode {
    /// No run to show: the recipe editor fills the center.
    Edit,
    /// A program runs: progress, plot and read-only segment list.
    Run,
    /// The last run stays in view above the editor until Run or Close plot.
    Review,
}

/// State as shown in the GUI: the controller's Reset state reads "Stopped".
fn state_text(state: RunState) -> &'static str {
    match state {
        RunState::Reset => "Stopped",
        other => other.label(),
    }
}

/// What a segment does, from its target and the one before it.
#[derive(Clone, Copy)]
enum Step {
    Start,
    Up,
    Hold,
    Cool,
}

impl Step {
    fn label(&self) -> &'static str {
        match self {
            Step::Start => "Start",
            Step::Up => "Ramp up",
            Step::Hold => "Hold",
            Step::Cool => "Cool",
        }
    }
}

fn step_kinds(recipe: &Recipe) -> Vec<Step> {
    let mut prev = None::<f64>;
    recipe
        .segments
        .iter()
        .map(|seg| {
            let step = match prev {
                None => Step::Start,
                Some(p) if (seg.sp - p).abs() < 1e-6 => Step::Hold,
                Some(p) if seg.sp > p => Step::Up,
                Some(_) => Step::Cool,
            };
            prev = Some(seg.sp);
            step
        })
        .collect()
}

/// How long Run waits for the controller to report the program it switched to.
const PENDING_RUN_TIMEOUT: Duration = Duration::from_secs(15);

/// SP jump at Run (SP start) above which the editor warns.
const SP_JUMP_WARN: f64 = 20.0;

/// Keyboard shortcut for Emergency stop, as shown in tooltips.
const EMERGENCY_KEY: &str = if cfg!(target_os = "macos") {
    "⌘."
} else {
    "Ctrl+."
};

fn guard_request(prefs: &Prefs) -> Request {
    Request::SetGuard {
        auto_reset: prefs.auto_reset,
        sp_limit: prefs.max_sp,
    }
}

/// Round to the controller's resolution (`scale` = 10^decimals).
fn round_to(value: f64, scale: f64) -> f64 {
    (value * scale).round() / scale
}

/// Highest segment setpoint, or None for an empty program.
fn peak_sp(recipe: &Recipe) -> Option<f64> {
    recipe.segments.iter().map(|s| s.sp).reduce(f64::max)
}

/// Repeat/link settings that make a run longer than its own profile.
fn chain_note(recipe: &Recipe) -> Option<String> {
    let mut parts = Vec::new();
    if recipe.repetitions > 0 {
        parts.push(format!(
            "Repeats ×{} (runs {} times)",
            recipe.repetitions,
            recipe.repetitions + 1
        ));
    }
    if recipe.link > 0 {
        parts.push(format!("Links to program {}", recipe.link));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

impl App {
    fn run_block(&self, n: u8) -> Option<String> {
        if self.prefs.parked {
            return Some("Choose Use to enable this furnace".into());
        }
        if !self.fresh_reading() || self.latest.is_none() {
            return Some("Waiting for a live temperature reading".into());
        }
        if !self.editor_matches(n) || self.prefs.program != n {
            return Some("Reload and review the program".into());
        }
        if let Some(s) = &self.latest {
            if s.input_error() || s.pv.is_none() || s.mv != Some(0.) {
                return Some("Check the sensor and heater output".into());
            }
            if self.alarms.is_some_and(|alarms| {
                alarms
                    .iter()
                    .enumerate()
                    .any(|(i, a)| a.is_over_temperature() && s.alarm(i + 1))
            }) {
                return Some("Over-temperature alarm active".into());
            }
        }
        self.write_block_reason()
    }

    fn run_review(&self, ui: &mut egui::Ui, n: u8, checks: &mut RunChecks, start_log: &mut bool) {
        let info = self.info();
        let s = self.latest.as_ref();
        ui.horizontal(|ui| {
            station_dot(ui, self.sel);
            ui.heading(format!(
                "Furnace {}  ·  {}",
                self.prefs.name,
                self.prefs.model()
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let sim = matches!(
                    self.link,
                    Link::Connected {
                        simulated: true,
                        ..
                    }
                );
                ui.colored_label(
                    if sim { PLOT_BLUE } else { AMBER },
                    if sim { "SIMULATION" } else { "LAMP HEATING" },
                );
            });
        });
        if let Link::Connected { label, .. } = &self.link {
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{}  ·  {label}", self.title()))
                        .small()
                        .color(MUTED),
                )
                .truncate(),
            )
            .on_hover_text(label);
        }
        ui.add_space(6.);
        ui.strong(format!("Program {n}   ·   {}", self.summary(&info)));
        let sequence = self
            .recipe
            .segments
            .iter()
            .map(|step| {
                format!(
                    "{} {} / {}",
                    self.temp(step.sp),
                    info.unit_label(),
                    e5ar::format_duration(step.time_s)
                )
            })
            .collect::<Vec<_>>()
            .join("   →   ");
        if self.recipe.segments.len() <= 5 {
            ui.label(sequence);
        } else {
            egui::CollapsingHeader::new("Review targets and durations")
                .default_open(false)
                .show(ui, |ui| {
                    ui.label(sequence);
                });
        }
        if let Some(p) = s.and_then(|s| s.program)
            && p != n as i32
        {
            ui.colored_label(
                AMBER,
                format!("The controller will switch from program {p} to {n}."),
            );
        }
        if let Some(jump) = self.jump_note(&info) {
            ui.colored_label(AMBER, jump);
        }
        if let Some(extra) = chain_note(&self.recipe) {
            ui.colored_label(
                AMBER,
                format!("{extra} · Run continues beyond this profile."),
            );
        }
        if let Some(v) = s {
            let alarms = v.alarms_text();
            let text = if alarms.is_empty() { "none" } else { &alarms };
            let pv = v.pv.map(|v| self.temp(v)).unwrap_or_else(|| "—".into());
            ui.label(format!("PV {pv} {}   ·   Alarms {text}", info.unit_label()));
            if v.es100 {
                ui.colored_label(
                    AMBER,
                    format!(
                        "Experimental · Events {} · Errors {}",
                        v.diagnostics.events_text(),
                        v.diagnostics.errors_text()
                    ),
                );
                ui.label("Check mm:ss and protection on the panel. ES100 alarms are display only.");
            }
        }
        if !self.prefs.auto_reset {
            ui.colored_label(
                AMBER,
                "Auto-stop is OFF. The app will not stop heating on a trip.",
            );
        } else {
            let over = self
                .alarms
                .and_then(|a| a.into_iter().find(Alarm::is_over_temperature));
            if let Some(a) = over {
                ui.label(format!("Over-temperature alarm · {}", a.condition(&info)));
            } else if !self.prefs.es100 {
                ui.colored_label(
                    AMBER,
                    "No verified over-temperature alarm. Check the panel.",
                );
            }
            ui.weak(format!(
                "Auto-stop · PV above peak + {PEAK_MARGIN:.0} or {} {} · Output monitoring",
                self.temp(self.prefs.max_sp + OVERSHOOT_MARGIN),
                info.unit_label()
            ));
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.strong("Before starting");
            let count = checks.iter().filter(|&&v| v).count();
            ui.colored_label(
                if count == RUN_CHECKS.len() {
                    TEAL
                } else {
                    MUTED
                },
                format!("{count} / {}", RUN_CHECKS.len()),
            );
        });
        ui.spacing_mut().item_spacing.y = 6.;
        for (checked, label) in checks.iter_mut().zip(RUN_CHECKS) {
            ui.checkbox(checked, label);
        }
        ui.separator();
        if let Some(path) = &self.logging {
            ui.colored_label(TEAL, "CSV recording")
                .on_hover_text(path.display().to_string());
        } else {
            ui.checkbox(start_log, "Start CSV recording before Run");
        }
    }

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &self.confirm else { return };
        let info = self.info();
        let mut close = false;
        let mut accept = false;
        let mut start_log = self.start_log_on_run;
        // Write, Select and Run need Reset; a state change while the dialog is
        // open disables the action instead of sending it.
        let ready = self.connected() && self.busy.is_none() && self.state() == RunState::Reset;
        let mut checks = match confirm {
            Confirm::Run(_, v) => *v,
            _ => UNCHECKED,
        };
        let blocked = match confirm {
            Confirm::Run(n, _) => self.run_block(*n),
            _ => None,
        };
        let run = matches!(confirm, Confirm::Run(..));
        if blocked.is_some() {
            checks = UNCHECKED;
        }
        let mut allowed = match confirm {
            Confirm::New | Confirm::Switch(_) | Confirm::Open(_) => true,
            Confirm::Create(_) => ready && self.prefs.es100,
            Confirm::Write(_) => ready,
            // The editor must still show what program n holds.
            Confirm::Run(..) => ready && blocked.is_none(),
        };
        let mut stop_other = None;
        let can_stop = self.connected() && self.state().is_controlling();
        let mut stop = false;
        let selected = self.latest.as_ref().and_then(|s| s.program);
        let id = egui::Id::new(("confirm", self.sel));
        egui::Modal::new(id)
            .area(egui::Modal::default_area(id).fade_in(false))
            .frame(egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0_f32,BORDER)).inner_margin(16).corner_radius(12))
            .show(ctx, |ui| {
            ui.set_width((if run {500.0_f32}else{420.0}).min(ctx.content_rect().width()-40.));
            match confirm {
                Confirm::Create(n) => {
                    ui.heading(format!("Create program {n}{}?",self.on_furnace()));
                    ui.label(self.summary(&info));
                    ui.label("The app checks that the slot is empty, temporarily switches Local to Remote and verifies all targets and times.");
                    ui.colored_label(AMBER,"Check PID, events and program settings on the panel before Run. An interruption can leave a partial program.");
                }
                Confirm::Write(n) => {
                    ui.heading(format!("Save to program {n}{}?", self.on_furnace()));
                    if self.prefs.es100{ui.colored_label(AMBER,"ES100: back up and replace targets and times. Switch Local to Remote temporarily. Check the front panel after any interruption.");}
                    ui.add_space(4.0);
                    ui.label(format!("“{}” · {}", self.recipe.name, self.summary(&info)));
                    if let Some(extra) = chain_note(&self.recipe) {
                        ui.label(RichText::new(extra).color(AMBER));
                    }
                    if let Some(jump) = self.jump_note(&info) {
                        ui.label(RichText::new(jump).color(AMBER));
                    }
                    ui.label(
                        RichText::new(format!(
                            "This replaces program {n} on the controller. The app reads it back and compares afterwards."
                        ))
                        .color(MUTED),
                    );
                    if self.origin != Origin::Loaded(*n) && self.origin != Origin::Written(*n) {
                        ui.label(
                            RichText::new(format!("The editor was not read from program {n}."))
                                .color(AMBER),
                        );
                    }
                }
                Confirm::Switch(k) => {
                    ui.heading(format!("Discard your edits and open program {k}?"));
                    ui.label(
                        RichText::new(format!(
                            "The edits are not saved to program {}. Cancel and Save first to keep them.",
                            self.prefs.program
                        ))
                        .color(MUTED),
                    );
                }
                Confirm::Open(path) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    ui.heading(format!("Discard your edits and open {name}?"));
                    ui.label(RichText::new("The edits are not saved. Cancel and Save first to keep them.").color(MUTED));
                }
                Confirm::New => {
                    ui.heading("Discard your edits?");
                    ui.label(
                        RichText::new("The editor starts an empty recipe. Programs on the controller are not changed.")
                            .color(MUTED),
                    );
                }
                Confirm::Run(n,_) => {
                    egui::ScrollArea::vertical().max_height((ctx.content_rect().height()-170.).max(140.)).auto_shrink([false,true]).show(ui,|ui|{
                        ui.add_enabled_ui(blocked.is_none(), |ui|self.run_review(ui,*n,&mut checks,&mut start_log));
                    });
                    allowed = checklist_ready(allowed,&checks);
                }
            }
            ui.add_space(5.);
            if let Some(reason)=&blocked {
                ui.colored_label(ERROR,reason);
            } else if !allowed && !run {
                ui.colored_label(ERROR,format!("Controller is {}",state_text(self.state())));
            } else if run {
                ui.weak(if allowed {"Run starts heating after program verification."}else{"Complete all six checks to enable Run."});
            }
            ui.horizontal_wrapped(|ui|{
                for (i,st) in self.stations.iter().enumerate(){
                    if i!=self.sel && matches!(st.link,Link::Connected{..}) && ui.add(stop_button(&format!("Stop {}",st.prefs.name))).clicked(){
                        stop_other=Some(i);
                    }
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = match confirm {
                    Confirm::Write(_) | Confirm::Create(_) => "Save",
                    Confirm::Run(..) => "Start run",
                    Confirm::New | Confirm::Switch(_) | Confirm::Open(_) => "Discard",
                };
                if ui.add_enabled(allowed, primary_button(label)).clicked() {
                    accept = true;
                }
                if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    close = true;
                }
                // The dialog covers the run controls; keep Stop at hand.
                if can_stop {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        if ui
                            .add(stop_button("Stop program"))
                            .on_hover_text("Stop the program and the control output (controller Reset)")
                            .clicked()
                        {
                            stop = true;
                        }
                    });
                }
            });
        });
        if let Some(i) = stop_other {
            self.confirm = None;
            let previous = std::mem::replace(&mut self.sel, i);
            self.emergency_stop("dialog");
            self.sel = previous;
            return;
        }
        if let Some(Confirm::Run(_, values)) = &mut self.confirm {
            *values = checks;
        }
        if run && accept && allowed && !close {
            self.start_log_on_run = start_log;
        }
        if stop {
            self.pending_run = None;
            self.worker.send(Request::Run(RunCommand::Reset));
            self.confirm = None;
            return;
        }
        if accept && allowed && !close {
            match self.confirm.take() {
                Some(action @ (Confirm::Write(n) | Confirm::Create(n))) => {
                    self.worker.send(Request::WriteProgram {
                        create: matches!(action, Confirm::Create(_)),
                        number: n,
                        recipe: self.recipe.clone(),
                        limits: self.limits(),
                        select_after: false,
                    })
                }
                Some(Confirm::New) => self.new_recipe(),
                Some(Confirm::Open(path)) => {
                    self.dirty = false;
                    self.recipe_path = path.clone();
                    self.open_recipe(&path, &info);
                }
                Some(Confirm::Switch(k)) => {
                    self.prefs.program = k;
                    self.dirty = false;
                    self.origin = Origin::New;
                    if self.connected() {
                        self.worker.send(Request::ReadProgram(k));
                    }
                }
                Some(Confirm::Run(n, _)) => {
                    self.note(
                        Level::Info,
                        format!("Program {n} · All six operator checks confirmed"),
                    );
                    if self.logging.is_none() && self.start_log_on_run {
                        let now = OffsetDateTime::now_utc().to_offset(self.offset);
                        let path = self.log_path(now);
                        self.worker.send(Request::StartLog(path));
                    }
                    self.trip = None;
                    // A new Run starts a new plot.
                    self.last_run = None;
                    if self.prefs.es100 || selected == Some(n as i32) {
                        self.worker.send(self.run_request(n));
                    } else {
                        // Run only after the controller reports program n
                        // selected; a failed selection starts nothing.
                        self.worker.send(Request::SelectProgram(n));
                        self.pending_run = Some((n, std::time::Instant::now()));
                    }
                }
                None => {}
            }
        } else if close {
            self.confirm = None;
        }
    }
}

/// The window icon, embedded from `assets/icon.png`.
fn app_icon() -> egui::IconData {
    let image = image::load_from_memory(include_bytes!("../../../assets/icon.png"))
        .expect("embedded icon is a valid PNG")
        .into_rgba8();
    let (width, height) = image.dimensions();
    egui::IconData {
        rgba: image.into_raw(),
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn first_launch_preserves_existing_and_invalid_config() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config/config.json");
        let first = Prefs::multi_defaults();
        first.persist(&path, true).unwrap();
        Prefs::default().persist(&path, true).unwrap();
        assert_eq!(Prefs::read(&path).unwrap(), first);
        for bad in ["{", r#"{"version":999}"#, r#"{"interval_s":-1}"#] {
            std::fs::write(&path, bad).unwrap();
            Prefs::default().persist(&path, true).unwrap();
            assert!(Prefs::read(&path).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), bad);
        }
    }

    use super::*;
    #[test]
    fn group_actions_skip_parked_and_protect_running_or_logging_stations() {
        let mut app = App::from_prefs(
            egui::Context::default(),
            UtcOffset::UTC,
            true,
            Prefs::multi_defaults(),
        );
        assert!(app.group_connectable());
        app.sel = 2;
        assert!(!app.group_connectable());
        app.sel = 0;
        app.reconnecting = Some("retry".into());
        assert!(!app.group_connectable());
        app.reconnecting = None;
        app.link = Link::Connected {
            label: "demo".into(),
            simulated: true,
        };
        assert!(!app.group_disconnectable());
        app.latest = Some(Snapshot {
            run_state: RunState::Reset,
            mv: Some(0.),
            ..Default::default()
        });
        app.latest_at = Some(std::time::Instant::now());
        assert!(app.group_disconnectable());
        app.logging = Some("log.csv".into());
        assert!(!app.group_disconnectable());
        app.logging = None;
        app.latest.as_mut().unwrap().run_state = RunState::Hold;
        assert!(!app.group_disconnectable());
        app.latest.as_mut().unwrap().run_state = RunState::Reset;
        app.pending_run = Some((1, std::time::Instant::now()));
        assert!(!app.group_disconnectable());
    }
    #[test]
    fn each_run_needs_all_checks_and_live_eligibility() {
        let mut checks = UNCHECKED;
        assert!(!checklist_ready(true, &checks));
        checks.fill(true);
        assert!(checklist_ready(true, &checks));
        assert!(!checklist_ready(false, &checks));
        for i in 0..checks.len() {
            let mut missing = checks;
            missing[i] = false;
            assert!(!checklist_ready(true, &missing));
        }
    }
    #[test]
    fn stale_or_heating_samples_block_review() {
        let mut app = App::from_prefs(
            egui::Context::default(),
            UtcOffset::UTC,
            true,
            Prefs::default(),
        );
        app.link = Link::Connected {
            label: "Test".into(),
            simulated: true,
        };
        let n = app.prefs.program;
        app.origin = Origin::Loaded(n);
        app.recipe.segments.push(Segment {
            sp: 25.,
            time_s: 10.,
            rate: None,
            wait: false,
        });
        app.latest = Some(Snapshot {
            mv: Some(0.),
            pv: Some(23.),
            run_state: RunState::Reset,
            ..Default::default()
        });
        app.latest_at = Some(std::time::Instant::now());
        assert_eq!(app.run_block(n), None);
        app.latest_at = Some(std::time::Instant::now() - Duration::from_secs(5));
        assert!(app.run_block(n).is_some());
        app.latest_at = Some(std::time::Instant::now());
        app.latest.as_mut().unwrap().mv = Some(1.);
        assert!(app.run_block(n).is_some());
    }
    #[test]
    fn three_furnaces_keep_assignments_and_skip_parked_slots() {
        let ctx = egui::Context::default();
        let mut app = App::from_prefs(ctx.clone(), UtcOffset::UTC, false, Prefs::multi_defaults());
        assert_eq!(app.active_indices(), [0, 1]);
        assert_eq!(app.stations[1].prefs.model(), "MILA-3000");
        assert!(
            app.stations
                .iter()
                .all(|s| matches!(s.link, Link::Disconnected))
        );
        let configs: Vec<_> = ["A", "B", "C"]
            .into_iter()
            .map(|name| Prefs {
                name: name.into(),
                parked: name == "C",
                es100: name == "B",
                serial_port: "COM4".into(),
                port: "1-2".into(),
                ..Default::default()
            })
            .collect();
        let encoded = serde_json::to_string(&configs).unwrap();
        let saved: Vec<Prefs> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(configs, saved);
        app.stations = saved
            .into_iter()
            .map(|p| Station::new(&ctx, UtcOffset::UTC, p))
            .collect();
        app.sel = 0;
        assert_eq!(app.active_indices(), [0, 1]);
        app.link = Link::Connecting;
        app.sel = 1;
        assert!(app.connection_problem(false).is_none());
        app.sel = 2;
        assert!(app.connection_problem(false).is_some());
        app.prefs.parked = false;
        assert!(app.connection_problem(false).is_some());
        app.prefs.port.clear();
        assert!(app.connection_problem(false).is_some());
        app.prefs.port = "1-3".into();
        assert!(app.connection_problem(false).is_none());
        app.confirm = Some(Confirm::Run(1, [true; 6]));
        app.saved_prefs = app.prefs.clone();
        app.select_station(0);
        assert!(app.stations[2].confirm.is_none());
        assert!(!serde_json::from_str::<Prefs>("{}").unwrap().parked);
    }
    #[test]
    fn legacy_default_folders_move_custom_ones_stay() {
        let old = std::path::Path::new("/home/lab/Documents/KohdaLab Anneal");
        let defaults = super::Prefs {
            log_dir: "/home/lab/.kohdalab/anneal/results".into(),
            recipe_dir: "/home/lab/.kohdalab/anneal/recipes".into(),
            ..super::Prefs::default()
        };
        let imported = super::Prefs {
            log_dir: old.join("logs"),
            recipe_dir: "/data/recipes".into(),
            max_sp: 600.0,
            ..super::Prefs::default()
        }
        .migrated(old, &defaults);
        assert_eq!(imported.log_dir, defaults.log_dir);
        assert_eq!(
            imported.recipe_dir,
            std::path::PathBuf::from("/data/recipes")
        );
        assert_eq!(imported.max_sp, 600.0);
    }

    #[test]
    fn embedded_icon_decodes() {
        let icon = super::app_icon();
        assert!(icon.width >= 16 && icon.width == icon.height);
        assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
        // Transparent corners outside the rounded tile.
        assert_eq!(icon.rgba[3], 0);
    }

    #[test]
    fn typed_durations() {
        assert_eq!(parse_duration("10", TimeUnit::MinutesSeconds), Some(600.0));
        assert_eq!(
            parse_duration("10:30", TimeUnit::MinutesSeconds),
            Some(630.0)
        );
        assert_eq!(
            parse_duration("1:05:00", TimeUnit::MinutesSeconds),
            Some(3900.0)
        );
        assert_eq!(parse_duration("1h30", TimeUnit::HoursMinutes), Some(5400.0));
        assert_eq!(parse_duration("90", TimeUnit::HoursMinutes), Some(5400.0));
        assert_eq!(parse_duration("x", TimeUnit::MinutesSeconds), None);
    }

    #[test]
    fn minutes_seconds_drops_fractions() {
        let unit = TimeUnit::MinutesSeconds;
        let (major, minor, tenth) = split_time(unit, 10.5);
        assert_eq!(tenth, 0);
        // Editing minutes on a 10.5 s segment writes whole seconds.
        assert_eq!(join_time(unit, major + 1, minor, tenth), 71.0);
        assert_eq!(split_time(unit, 630.0), (10, 30, 0));
    }

    #[test]
    fn tenths_round_trip() {
        let unit = TimeUnit::MinutesSecondsTenths;
        let (a, b, c) = split_time(unit, 75.3);
        assert_eq!((a, b, c), (1, 15, 3));
        assert!((join_time(unit, a, b, c) - 75.3).abs() < 1e-9);
        assert_eq!(join_time(TimeUnit::HoursMinutes, 1, 30, 0), 5400.0);
    }

    #[test]
    fn rounding_matches_resolution() {
        let info = assumed_info();
        let v = round_to(300.14, info.scale());
        assert_eq!(v, 300.1);
        assert!(info.from_eu(v).is_ok());
        assert!(info.from_eu(300.14).is_err());
    }

    #[test]
    fn peak_of_empty_program_is_none() {
        let mut recipe = Recipe::default();
        recipe.segments.clear();
        assert_eq!(peak_sp(&recipe), None);
        recipe.segments.push(Segment {
            sp: 250.0,
            time_s: 60.0,
            rate: None,
            wait: false,
        });
        recipe.segments.push(Segment {
            sp: 400.0,
            time_s: 60.0,
            rate: None,
            wait: false,
        });
        assert_eq!(peak_sp(&recipe), Some(400.0));
    }

    #[test]
    fn chain_note_names_repeats_and_links() {
        let mut recipe = Recipe::default();
        assert_eq!(chain_note(&recipe), None);
        recipe.repetitions = 2;
        recipe.link = 5;
        assert_eq!(
            chain_note(&recipe).as_deref(),
            Some("Repeats ×2 (runs 3 times) · Links to program 5")
        );
    }
}
