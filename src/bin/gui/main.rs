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
use kohdalab_anneal::logger;
use kohdalab_anneal::monitor::Snapshot;
use kohdalab_anneal::recipe_file;
use kohdalab_anneal::safety::{OVERSHOOT_MARGIN, PEAK_MARGIN};
use kohdalab_anneal::worker::{self, Event, Level, Request, Source, WorkerHandle};
use serde::{Deserialize, Serialize};
use theme::*;
use time::{OffsetDateTime, UtcOffset};

const HISTORY_LIMIT: usize = 200_000;
const PREFS_SETTLE: Duration = Duration::from_millis(400);
const LEFT_WIDTH: f32 = 312.0;
const RIGHT_WIDTH: f32 = 320.0;
const TOGGLE_WIDTH: f32 = 34.0;
/// Below this inner width the Program card stacks Run and Log under the form.
const NARROW_CARD: f32 = 620.0;
/// Below this window width the right rail starts hidden (its toggle still opens it).
const AUTO_HIDE_RIGHT: f32 = 1320.0;

fn main() -> eframe::Result<()> {
    // Read the local offset before any thread starts (required on Linux).
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let args: Vec<String> = std::env::args().collect();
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
            let mut app = App::new(cc.egui_ctx.clone(), offset, simulate || demo);
            if let Some((path, usb)) = capture.clone() {
                app.start_capture(path, usb);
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

// ------------------------------------------------------------ preferences

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Prefs {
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
    app_root().join("config").join("config.json")
}

impl Prefs {
    fn read(path: &Path) -> Option<Self> {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    /// Settings from `~/.kohdalab/anneal/config/config.json`. When that file
    /// does not exist yet, 0.1.0 settings are imported once and saved there;
    /// the old file and the old log and recipe folders are left as they are.
    fn load() -> Self {
        let path = prefs_path();
        if path.exists() {
            return Self::read(&path).unwrap_or_default();
        }
        match Self::read(&legacy_prefs_path()) {
            Some(old) => {
                let prefs = old.migrated(&legacy_documents(), &Self::default());
                prefs.save();
                prefs
            }
            None => Self::default(),
        }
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

    /// Write atomically: a temporary file in the same folder, then rename.
    fn save(&self) {
        let path = prefs_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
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

enum Confirm {
    Write(u8),
    /// Run this program; the controller is switched to it first if needed.
    Run(u8),
    /// Discard unsaved editor changes for an empty recipe.
    New,
    /// Discard unsaved editor changes and show this program.
    Switch(u8),
    /// Discard unsaved editor changes and open this recipe file.
    Open(PathBuf),
}

struct Message {
    time: String,
    level: Level,
    text: String,
}

struct App {
    worker: WorkerHandle,
    offset: UtcOffset,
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
    messages: VecDeque<Message>,
    recipe: Recipe,
    origin: Origin,
    dirty: bool,
    confirm: Option<Confirm>,
    /// Runtime-only simulation from --simulate or --demo-capture; never saved.
    force_simulation: bool,
    /// KohdaLab Control Protocol 1 server (`--gui-api`).
    api: Option<control::Api>,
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
    /// One-shot open/close of the Device section on connect/disconnect.
    device_toggle: Option<bool>,
    /// Recipe folder the recipe path last followed (see `follow_recipe_dir`).
    recipe_dir_seen: PathBuf,
    follow: bool,
    file_name: String,
    recipe_path: PathBuf,
    start_log_on_run: bool,
    left_collapsed: bool,
    /// None follows the window width; a click on the toggle makes it explicit.
    right_collapsed: Option<bool>,
    capture: Option<Capture>,
}

struct Capture {
    path: PathBuf,
    started: std::time::Instant,
    step: u8,
    usb: bool,
    stage: String,
}

impl App {
    fn new(ctx: egui::Context, offset: UtcOffset, simulate: bool) -> Self {
        // --simulate / --demo-capture force simulation for this run only; the
        // saved source preference is left as it is.
        let prefs = Prefs::load();
        let repaint = ctx.clone();
        let worker = worker::spawn(offset, move || repaint.request_repaint());
        worker.send(Request::SetInterval(Duration::from_secs_f64(
            prefs.interval_s,
        )));
        worker.send(guard_request(&prefs));
        let recipe_path = prefs.recipe_dir.join("recipe.anneal.json");
        let mut app = Self {
            worker,
            offset,
            saved_prefs: prefs.clone(),
            prefs,
            link: Link::Disconnected,
            info: None,
            busy: None,
            progress: None,
            latest: None,
            history: VecDeque::new(),
            run_start: None,
            last_run: None,
            last_run_note: None,
            run_start_pv: 25.0,
            logging: None,
            log_rows: 0,
            messages: VecDeque::new(),
            recipe: Recipe {
                name: "New recipe".into(),
                ..Recipe::default()
            },
            origin: Origin::New,
            dirty: false,
            confirm: None,
            force_simulation: simulate,
            api: None,
            alarms: None,
            trip: None,
            stall: None,
            runaway: None,
            reconnecting: None,
            pending_run: None,
            prefs_changed_at: None,
            device_toggle: None,
            recipe_dir_seen: PathBuf::new(),
            follow: true,
            file_name: String::new(),
            recipe_path,
            start_log_on_run: true,
            left_collapsed: false,
            right_collapsed: None,
            capture: None,
        };
        app.note(
            Level::Info,
            "Ready. Connect to read the controller; nothing is opened automatically.",
        );
        app
    }

    fn start_capture(&mut self, path: PathBuf, usb: bool) {
        let source = if usb {
            Source::Usb
        } else {
            self.worker
                .send(Request::SetInterval(Duration::from_millis(250)));
            Source::Simulation { speed: 60.0 }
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
        let Some(cap) = self.capture.as_mut() else {
            return;
        };
        let t = cap.started.elapsed().as_secs_f64();
        ctx.request_repaint_after(Duration::from_millis(100));
        if cap.step == 0 && t > 1.5 {
            cap.step = 1;
            let program = if cap.usb {
                self.latest
                    .as_ref()
                    .and_then(|s| s.program)
                    .unwrap_or(1)
                    .clamp(1, 32) as u8
            } else {
                1
            };
            self.prefs.program = program;
            self.worker.send(Request::ReadProgram(program));
        } else if cap.step == 1 && t > 2.5 {
            cap.step = 2;
            if !cap.usb && cap.stage != "edit" {
                self.worker.send(Request::Run(RunCommand::Run));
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
        } else if (cap.step == 2 || cap.step == 20) && t > 12.0 {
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
            self.prefs.save();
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
        if !self.connected() {
            self.note(
                Level::Error,
                "Emergency stop: not connected. Stop the program on the controller's front panel.",
            );
            return;
        }
        self.note(Level::Warn, format!("Emergency stop ({via})"));
        if self.api.is_some() {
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
        self.messages.push_back(Message {
            time,
            level,
            text: text.into(),
        });
        while self.messages.len() > 500 {
            self.messages.pop_front();
        }
    }

    fn info(&self) -> ControllerInfo {
        self.info.clone().unwrap_or_else(assumed_info)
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

    fn drain_events(&mut self) {
        while let Ok(event) = self.worker.rx.try_recv() {
            match event {
                Event::Connected {
                    label,
                    info,
                    simulated,
                    alarms,
                    reconnected,
                } => {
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
                    self.device_toggle = Some(false);
                    // Show the chosen program unless the editor holds work.
                    if !self.dirty && !matches!(self.origin, Origin::File(_)) {
                        self.worker.send(Request::ReadProgram(self.prefs.program));
                    }
                }
                Event::Disconnected { reason } => {
                    self.api_disconnected();
                    self.link = Link::Disconnected;
                    self.stall = None;
                    self.pending_run = None;
                    // A pending Write/Run/Select no longer applies.
                    self.confirm = None;
                    self.device_toggle = Some(true);
                    self.latest = None;
                    self.busy = None;
                    self.progress = None;
                    if let Some(r) = reason {
                        self.note(Level::Error, format!("Disconnected: {r}"));
                    } else {
                        self.note(Level::Info, "Disconnected");
                    }
                }
                Event::Sample(s) => {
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
                    self.start_pending_run();
                    self.api_sample();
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
                Event::Done { tag, error } => self.api_done(tag, error),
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
        self.drain_events();
        let ctx = root.ctx().clone();
        self.serve_api(&ctx);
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

        if !self.left_collapsed {
            egui::Panel::left("left-rail")
                .exact_size(LEFT_WIDTH)
                .resizable(false)
                .frame(rail)
                .show_inside(root, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            ui.add_enabled_ui(!locked, |ui| self.config_card(ui));
                            ui.add_space(10.0);
                            self.furnace_card(ui);
                            ui.add_space(10.0);
                            ui.add_enabled_ui(!locked, |ui| self.settings_card(ui));
                        });
                });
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
            .show_inside(root, |ui| self.center(ui));

        self.confirm_dialog(&ctx);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Keep a change that had not settled when the window closed.
        self.commit_prefs();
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

// ------------------------------------------------------------ left rail

impl App {
    fn config_card(&mut self, ui: &mut egui::Ui) {
        let info = self.info();
        card(ui, |ui| {
            section_title(ui, "Config");
            ui.add_space(4.0);
            let half = ((ui.available_width() - 8.0) / 2.0).max(60.0);
            ui.horizontal(|ui| {
                let shown = short_path(&self.recipe_path, 24);
                // Read-only: Browse picks or names the file.
                egui::Frame::new()
                    .fill(INPUT)
                    .stroke(Stroke::new(0.7_f32, BORDER))
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_width(half + 34.0 - 16.0);
                        ui.add(egui::Label::new(RichText::new(shown).color(TEXT)).truncate());
                    })
                    .response
                    .on_hover_text(format!("Recipe file\n{}", self.recipe_path.display()));
                self.browse_menu(ui, &info);
            });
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
            ui.horizontal(|ui| {
                let disconnected = matches!(self.link, Link::Disconnected);
                let reconnecting = disconnected && self.reconnecting.is_some();
                if ui
                    .add_enabled(
                        disconnected && !reconnecting,
                        egui::Button::new("Connect").min_size(Vec2::new(half, 26.0)),
                    )
                    .on_disabled_hover_text(if reconnecting {
                        "Reconnecting automatically"
                    } else {
                        "Already connected"
                    })
                    .clicked()
                {
                    self.connect();
                }
                if ui
                    .add_enabled(
                        self.connected() || reconnecting,
                        egui::Button::new("Disconnect").min_size(Vec2::new(half, 26.0)),
                    )
                    .on_hover_text(if reconnecting {
                        "Stop reconnecting"
                    } else {
                        "Close the connection"
                    })
                    .clicked()
                {
                    self.worker.send(Request::Disconnect);
                }
            });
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

    fn connect(&mut self) {
        let source = if self.simulation() {
            Source::Simulation {
                speed: self.prefs.sim_speed,
            }
        } else {
            Source::Usb
        };
        self.link = Link::Connecting;
        self.worker.send(Request::Connect {
            source,
            node: self.prefs.node,
        });
    }

    fn browse_menu(&mut self, ui: &mut egui::Ui, info: &ControllerInfo) {
        let dir = self.prefs.recipe_dir.clone();
        ui.menu_button("Browse", |ui| {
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

    fn furnace_card(&mut self, ui: &mut egui::Ui) {
        let info = self.info();
        let unit = info.unit_label();
        let connected = self.connected();
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_title(ui, "Furnace");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (text, color) = match &self.link {
                        Link::Connected {
                            simulated: true, ..
                        } => ("Simulation", PURPLE),
                        Link::Connected { .. } => ("Connected", TEAL),
                        Link::Connecting => ("Connecting…", MUTED),
                        Link::Disconnected => ("Not connected", MUTED),
                    };
                    ui.label(RichText::new(text).color(color));
                });
            });
            let source = if self.simulation() {
                "Simulation"
            } else {
                "Rear USB"
            };
            let dot = if connected { "●" } else { "○" };
            let forced = self.force_simulation;
            // Closed once when a connection is made; the user can reopen it.
            egui::CollapsingHeader::new(format!("Device · {source}  {dot}"))
                .id_salt("device")
                .default_open(!connected)
                .open(self.device_toggle.take())
                .show(ui, |ui| {
                    if connected {
                        ui.label(
                            RichText::new("Disconnect to change these")
                                .small()
                                .color(MUTED),
                        );
                    }
                    ui.add_enabled_ui(!connected, |ui| {
                        egui::Grid::new("device-grid")
                            .num_columns(2)
                            .spacing([8.0, 6.0])
                            .show(ui, |ui| {
                                form_label(ui, "Source", 64.0);
                                ui.add_enabled_ui(!forced, |ui| {
                                    egui::ComboBox::from_id_salt("source")
                                        .width(150.0)
                                        .selected_text(source)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut self.prefs.simulation,
                                                false,
                                                "Rear USB",
                                            )
                                            .on_hover_text(
                                                "OMRON K3SC USB-RS485 bridge, 0590:001C",
                                            );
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
                                ui.add(egui::DragValue::new(&mut self.prefs.node).range(0..=99));
                                ui.end_row();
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
                    });
                });
            if let Link::Connected { label, .. } = &self.link {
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
            ui.separator();

            // Primary live readout: PV (measured), with origin and freshness tags.
            let s = self.latest.clone();
            let simulated = matches!(
                self.link,
                Link::Connected {
                    simulated: true,
                    ..
                }
            );
            ui.horizontal(|ui| {
                ui.label(RichText::new("PV").strong().color(PV_COLOR));
                if connected {
                    tag(ui, if simulated { "SIM" } else { "USB" }, MUTED);
                    tag(ui, "LIVE", PLOT_BLUE);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let state = s.as_ref().map(|s| s.run_state);
                    let (text, color) = match state {
                        Some(RunState::Running | RunState::Wait | RunState::Standby) => {
                            ("Running", AMBER)
                        }
                        Some(RunState::Hold) => ("Hold", AMBER),
                        Some(RunState::End) => ("End", PLOT_BLUE),
                        Some(RunState::Reset) => ("Stopped", MUTED),
                        Some(other) => (other.label(), ERROR),
                        None => ("—", MUTED),
                    };
                    egui::Frame::new()
                        .fill(BUTTON)
                        .corner_radius(6)
                        .inner_margin(egui::Margin::symmetric(8, 2))
                        .show(ui, |ui| ui.label(RichText::new(text).small().color(color)));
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
                Vec2::new(ui.available_width(), 38.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    if input_error {
                        ui.label(RichText::new(pv_text).size(22.0).color(ERROR))
                            .on_hover_text("The thermocouple input is out of range or open");
                    } else {
                        let color = if s.is_some() { PV_COLOR } else { MUTED };
                        ui.label(RichText::new(pv_text).size(30.0).monospace().color(color));
                        ui.label(RichText::new(unit).size(20.0).monospace().color(color));
                    }
                },
            );
            self.sparkline(ui, unit);
            ui.add_space(4.0);
            ui.columns(2, |cols| {
                let sp = s
                    .as_ref()
                    .and_then(|s| s.sp)
                    .map(|v| format!("{} {unit}", self.temp(v)));
                let mv = s.as_ref().and_then(|s| s.mv).map(|v| format!("{v:.1} %"));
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
            ui.add_space(4.0);
            egui::Grid::new("live-grid")
                .num_columns(2)
                .spacing([10.0, 2.0])
                .show(ui, |ui| {
                    let operating = s.as_ref().is_some_and(|s| s.run_state.is_operating());
                    let row = |ui: &mut egui::Ui, k: &str, v: String| {
                        ui.label(RichText::new(k).small().color(MUTED));
                        ui.label(RichText::new(v).small().monospace());
                        ui.end_row();
                    };
                    row(
                        ui,
                        "Program",
                        s.as_ref()
                            .and_then(|s| s.program)
                            .map(|p| p.to_string())
                            .unwrap_or("—".into()),
                    );
                    row(
                        ui,
                        "Segment",
                        s.as_ref()
                            .filter(|_| operating)
                            .and_then(|s| s.segment)
                            .map(|p| p.to_string())
                            .unwrap_or("—".into()),
                    );
                    row(
                        ui,
                        "Remaining",
                        s.as_ref()
                            .filter(|_| operating)
                            .and_then(|s| s.segment_remaining_s)
                            .map(e5ar::format_duration)
                            .unwrap_or("—".into()),
                    );
                });
            ui.add_space(4.0);
            self.alarm_row(ui, &info, s.as_ref());
        });
    }

    /// Alarm 1–4 chips and one reserved line for an automatic Reset or a
    /// heating warning. Over-temperature alarms are red when ON; deviation
    /// alarms (ON whenever PV is above SP on this furnace) are amber.
    fn alarm_row(&self, ui: &mut egui::Ui, info: &ControllerInfo, s: Option<&Snapshot>) {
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

    /// Last ten minutes of PV and SP under the live value (family live trend).
    fn sparkline(&self, ui: &mut egui::Ui, unit: &str) {
        let now = self.history.back().map(|s| s.t).unwrap_or(0.0);
        let window = 600.0;
        let recent = || {
            self.history
                .iter()
                .rev()
                .take_while(move |s| now - s.t <= window)
        };
        let pv: PlotPoints = recent()
            .filter_map(|s| s.pv.map(|v| [(s.t - now) / 60.0, v]))
            .collect();
        let sp: PlotPoints = recent()
            .filter_map(|s| s.sp.map(|v| [(s.t - now) / 60.0, v]))
            .collect();
        Plot::new("sparkline")
            .height(64.0)
            .show_background(false)
            .allow_drag(false)
            .allow_zoom(false)
            .allow_scroll(false)
            .allow_boxed_zoom(false)
            .include_x(-10.0)
            .include_x(0.0)
            .label_formatter(|_, _| String::new())
            .show(ui, |p| {
                p.line(
                    Line::new("SP", sp)
                        .color(SP_COLOR)
                        .width(1.0_f32)
                        .style(LineStyle::dashed_dense()),
                );
                p.line(Line::new("PV", pv).color(PV_COLOR).width(1.5_f32));
            });
        let age = self
            .latest
            .as_ref()
            .map(|_| "updated each poll".to_string())
            .unwrap_or("no data".into());
        ui.label(
            RichText::new(format!("Time · min ago · {unit} · {age}"))
                .size(10.5)
                .color(MUTED),
        );
    }

    fn settings_card(&mut self, ui: &mut egui::Ui) {
        let temp_unit = self.info().unit_label();
        card(ui, |ui| {
            section_title(ui, "Settings");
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
        self.alert_banners(ui);
        let locked = self.api.as_ref().is_some_and(control::Api::owned);
        if locked {
            self.api_banner(ui);
            ui.add_space(6.0);
        }
        ui.add_enabled_ui(!locked, |ui| self.program_card(ui));
        // Reads and writes replace the editor, and a pending Run starts what
        // the controller holds: no edits until they finish.
        let locked = locked || self.busy.is_some() || self.pending_run.is_some();
        ui.add_space(8.0);
        let mode = self.center_mode();
        self.status_row(ui, mode != CenterMode::Edit);
        match mode {
            CenterMode::Edit => {
                ui.separator();
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), ui.available_height()),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.add_enabled_ui(!locked, |ui| self.segments(ui, true))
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

    fn center_mode(&self) -> CenterMode {
        if self.state().is_operating() && self.run_start.is_some() {
            CenterMode::Run
        } else if self.last_run.is_some() {
            CenterMode::Review
        } else {
            CenterMode::Edit
        }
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
        let mut text = format!("Segment {seg}");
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
                "{seg}/{} · {kind} · {} left · ends {:02}:{:02}",
                r.segments.len(),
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
            section_title(ui, "Segments");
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
                            ui.label(cell(format!("{n:>2}")).monospace());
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
        } else if s.program == Some(n as i32) && self.busy.is_none() {
            self.pending_run = None;
            self.worker.send(Request::Run(RunCommand::Run));
        } else if since.elapsed() > PENDING_RUN_TIMEOUT {
            self.pending_run = None;
            self.note(
                Level::Error,
                format!("Program {n} was not selected on the controller; nothing was started"),
            );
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
        let issues = self.recipe.validate(&self.info(), &self.limits());
        issues.first().map(|i| format!("Fix: {i}"))
    }

    fn program_card(&mut self, ui: &mut egui::Ui) {
        let info = self.info();
        egui::Frame::new()
            .stroke(Stroke::new(0.7_f32, BORDER))
            .corner_radius(10)
            .inner_margin(egui::Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                // Narrow center (minimum window): stack Program above Log/Run so
                // every Run button, Reset included, stays visible.
                if ui.available_width() < NARROW_CARD {
                    section_title(ui, "Program");
                    ui.add_space(6.0);
                    self.program_form(ui, &info);
                    ui.add_space(4.0);
                    self.run_group(ui);
                    ui.add_space(6.0);
                    self.log_group(ui);
                    return;
                }
                ui.horizontal_top(|ui| {
                    let form_w = (ui.available_width() * 0.48).max(330.0);
                    ui.vertical(|ui| {
                        ui.set_width(form_w);
                        ui.set_min_height(140.0);
                        section_title(ui, "Program");
                        ui.add_space(6.0);
                        self.program_form(ui, &info);
                    });
                    ui.add_space(8.0);
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.set_min_height(140.0);
                        self.log_group(ui);
                        ui.add_space(8.0);
                        self.run_group(ui);
                    });
                });
            });
    }

    /// The program number works like an open document: choosing a number
    /// loads that program, edits are saved back to it with Save.
    fn program_form(&mut self, ui: &mut egui::Ui, info: &ControllerInfo) {
        let connected = self.connected();
        let idle = self.busy.is_none() && self.pending_run.is_none();
        let n = self.prefs.program;
        let saved = self.editor_matches(n);
        let write_block = self.write_block_reason();
        egui::Grid::new("program-form")
            .num_columns(2)
            .spacing([10.0, 8.0])
            .show(ui, |ui| {
                form_label(ui, "Program", 64.0);
                ui.horizontal(|ui| {
                    let mut choice = n;
                    ui.add_enabled_ui(idle, |ui| {
                    egui::ComboBox::from_id_salt("program-no")
                        .width(64.0)
                        .selected_text(format!("{n}"))
                        .show_ui(ui, |ui| {
                            for k in 1..=info.program_count {
                                ui.selectable_value(&mut choice, k, format!("Program {k}"));
                            }
                        })
                        .response
                        .on_hover_text("Choose a program to show, edit and run");
                    });
                    if choice != n {
                        self.switch_program(choice);
                    }
                    let (text, color) = self.editor_status();
                    ui.label(RichText::new(text).color(color));
                });
                ui.end_row();
                form_label(ui, "Name", 64.0);
                if ui
                    .add(egui::TextEdit::singleline(&mut self.recipe.name).desired_width(230.0).hint_text("Recipe name"))
                    .changed()
                {
                    self.dirty = true;
                    self.file_name.clear();
                }
                ui.end_row();
                form_label(ui, "Profile", 64.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(self.summary(info));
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
                ui.end_row();
                ui.label("");
                ui.horizontal(|ui| {
                    // Always shown, enabled only with something to save, so the
                    // card does not move while editing.
                    let block = if saved { Some("Nothing to save".to_string()) } else { write_block.clone() };
                    let save = ui
                        .add_enabled(
                            block.is_none(),
                            primary_button(&format!("Save to program {n}…")).min_size(Vec2::new(150.0, 24.0)),
                        )
                        .on_hover_text("Write the editor into this program on the controller, then read it back to verify");
                    let save = match &block {
                        Some(reason) => save.on_disabled_hover_text(reason.as_str()),
                        None => save,
                    };
                    if save.clicked() {
                        self.confirm = Some(Confirm::Write(n));
                    }
                    let can_revert = !saved && connected && idle;
                    if ui
                        .add_enabled(can_revert, egui::Button::new("Revert").min_size(Vec2::new(72.0, 24.0)))
                        .on_hover_text(format!("Discard the edits and load program {n} again"))
                        .on_disabled_hover_text(if connected { "No edits" } else { "Connect first" })
                        .clicked()
                    {
                        self.worker.send(Request::ReadProgram(n));
                    }
                });
                ui.end_row();
            });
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

    fn group<R>(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
        egui::Frame::new()
            .stroke(Stroke::new(0.7_f32, BORDER))
            .corner_radius(10)
            .inner_margin(egui::Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical(|ui| {
                    ui.label(RichText::new(title).size(13.0));
                    add(ui)
                })
                .inner
            })
            .inner
    }

    fn log_group(&mut self, ui: &mut egui::Ui) {
        let connected = self.connected();
        Self::group(ui, "Log", |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Directory").color(MUTED));
                ui.add_sized(
                    [(ui.available_width() - 108.0).max(40.0), 24.0],
                    egui::Label::new(
                        RichText::new(short_path(&self.prefs.log_dir, 30))
                            .monospace()
                            .small(),
                    )
                    .truncate(),
                )
                .on_hover_text(self.prefs.log_dir.display().to_string());
                if self.logging.is_some() {
                    if ui
                        .add_sized([100.0, 24.0], stop_button("Stop log"))
                        .clicked()
                    {
                        self.worker.send(Request::StopLog);
                    }
                } else if ui
                    .add_enabled(
                        connected,
                        primary_button("Start log").min_size(Vec2::new(100.0, 24.0)),
                    )
                    .on_disabled_hover_text("Connect first")
                    .clicked()
                {
                    let now = OffsetDateTime::now_utc().to_offset(self.offset);
                    let path = self.prefs.log_dir.join(logger::default_file_name(now));
                    self.worker.send(Request::StartLog(path));
                }
            });
            let text = match &self.logging {
                Some(path) => format!(
                    "Recording {} · {} rows",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    self.log_rows
                ),
                None => format!(
                    "Not recording · saves CSV every {:.1} s",
                    self.prefs.interval_s
                ),
            };
            ui.horizontal(|ui| {
                // Reserved slot: the REC badge never shifts the text.
                if self.logging.is_some() {
                    badge(ui, "REC", STOP);
                } else {
                    ui.add_space(0.0);
                }
                ui.label(
                    RichText::new(text)
                        .small()
                        .color(if self.logging.is_some() { TEXT } else { MUTED }),
                );
            });
        });
    }

    fn run_group(&mut self, ui: &mut egui::Ui) {
        let connected = self.connected();
        let state = self.state();
        let idle = self.busy.is_none() && self.pending_run.is_none();
        let selected = self.latest.as_ref().and_then(|s| s.program);
        let n = self.prefs.program;
        let matches = self.editor_matches(n);
        Self::group(ui, "Run", |ui| {
            let w = ((ui.available_width() - 16.0) / 3.0).clamp(48.0, 160.0);
            let size = Vec2::new(w, 26.0);
            ui.horizontal(|ui| {
                let can_run = connected && idle && state == RunState::Reset && matches;
                let reason = if !connected {
                    "Connect first".to_string()
                } else if state == RunState::End {
                    "Program ended: Stop first, then Run".to_string()
                } else if state != RunState::Reset {
                    "A program is already running".to_string()
                } else if !matches {
                    format!("Save program {n} first: Run starts only what the editor shows")
                } else {
                    "Busy".to_string()
                };
                if ui
                    .add_enabled(can_run, primary_button(&format!("Run {n}…")).min_size(size))
                    .on_hover_text(format!("Start program {n} on the controller"))
                    .on_disabled_hover_text(reason)
                    .clicked()
                {
                    self.confirm = Some(Confirm::Run(n));
                }
                let operating = connected && self.busy.is_none() && state.is_operating();
                // Hold pauses the program timer only; heating continues at the
                // current SP. Advance is not offered (a misclick could skip to
                // a later segment); the API and CLI still provide it.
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
                // Stop stays reachable whenever connected, even while busy.
                if ui
                    .add_enabled(connected && (state != RunState::Reset || self.pending_run.is_some()), stop_button("Stop").min_size(size))
                    .on_hover_text("Stop the program and the control output (controller Reset)")
                    .clicked()
                {
                    self.pending_run = None;
                    self.worker.send(Request::Run(RunCommand::Reset));
                }
            });
            let sel = selected.map(|p| p.to_string()).unwrap_or("—".into());
            let (text, color) = if let Some((p, _)) = self.pending_run {
                (format!("Switching to program {p}…"), AMBER)
            } else if connected && selected.is_some() && selected != Some(n as i32) {
                (format!("Controller: program {sel}"), AMBER)
            } else {
                (String::new(), MUTED)
            };
            ui.label(RichText::new(text).small().color(color));
        });
    }

    /// One-line measurement status (family status row) with plot controls.
    fn status_row(&mut self, ui: &mut egui::Ui, plot_controls: bool) {
        let s = self.latest.clone();
        // Plot controls are laid out first so a narrow window clips the status
        // text, never the controls.
        ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 26.0), Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add_enabled(self.connected(), stop_button("Emergency stop"))
                .on_hover_text(format!("Stop the program and the control output now ({EMERGENCY_KEY}). Always available while connected, also under API control."))
                .on_disabled_hover_text("Not connected: stop the program on the controller's front panel")
                .clicked()
            {
                self.emergency_stop("button");
            }
            ui.add_space(8.0);
            if plot_controls {
                ui.checkbox(&mut self.follow, "Follow")
                    .on_hover_text("Keep the whole run in view; dragging the plot turns this off, double-click turns it on");
                ui.add_space(8.0);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            let item = |ui: &mut egui::Ui, k: &str, v: String| {
                ui.label(RichText::new(k).color(MUTED));
                ui.label(v);
                ui.add_space(14.0);
            };
            item(ui, "Status", s.as_ref().map(|s| state_text(s.run_state).to_string()).unwrap_or("Idle".into()));
            let operating = s.as_ref().is_some_and(|s| s.run_state.is_operating());
            item(
                ui,
                "Segment",
                match (s.as_ref().and_then(|s| s.segment), operating) {
                    (Some(seg), true) => format!("{seg}"),
                    _ => "—".into(),
                },
            );
            item(
                ui,
                "Elapsed",
                s.as_ref()
                    .filter(|_| operating)
                    .and_then(|s| s.program_elapsed_s)
                    .map(e5ar::format_duration)
                    .unwrap_or("—".into()),
            );
            if let Some((done, total, msg)) = &self.progress {
                ui.add(
                    egui::ProgressBar::new(*done as f32 / (*total).max(1) as f32)
                        .text(msg.as_str())
                        .desired_width(220.0)
                        .desired_height(16.0),
                );
            } else if let Some(busy) = &self.busy {
                ui.spinner();
                ui.label(RichText::new(busy).color(MUTED));
            }
            });
        });
    }

    /// Center plot: the current program run, or the last finished one.
    /// Live values outside a run are in the Furnace panel's sparkline.
    fn trend_plot(&mut self, ui: &mut egui::Ui) {
        let info = self.info();
        let window = self
            .run_start
            .map(|start| (start, None))
            .or(self.last_run.map(|(start, end)| (start, Some(end))));
        let Some((start, end)) = window else {
            let rect = ui.available_rect_before_wrap();
            ui.allocate_rect(rect, egui::Sense::hover());
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "The plot shows a program run from Run to its end.\nLive values are in the Furnace panel.",
                egui::FontId::proportional(14.0),
                MUTED,
            );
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
        let mut plot = Plot::new("trend")
            .legend(Legend::default().position(egui_plot::Corner::RightTop))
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
            .height(ui.available_height());
        if self.follow {
            plot = plot.auto_bounds(true);
        }
        let response = plot.show(ui, |p| {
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
        if response.response.dragged() {
            self.follow = false;
        }
        if response.response.double_clicked() {
            self.follow = true;
        }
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
            section_title(ui, "Segments");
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
            let table_h = if preview { want.clamp(110.0, ui.available_height() * 0.6) } else { ui.available_height() };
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
                                    for (i, seg) in self.recipe.segments.iter_mut().enumerate() {
                                        let bad = issue_for(i + 1);
                                        let num = ui.label(
                                            RichText::new(format!("{:>2}", i + 1))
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
                                            self.dirty = true;
                                        }
                                        let time = time_editor(ui, info.time_unit, &mut seg.time_s);
                                        editing |= time.has_focus() || time.dragged();
                                        if time.changed() {
                                            self.dirty = true;
                                        }
                                        if ui
                                            .checkbox(&mut seg.wait, "")
                                            .on_hover_text("Wait: hold the segment end until PV enters the wait band")
                                            .changed()
                                        {
                                            self.dirty = true;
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
                                                        self.dirty = true;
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
        let rows: Vec<(&str, String)> = vec![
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
                "segment",
                s.as_ref()
                    .and_then(|s| s.segment)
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
                    .map(|s| format!("{:08X}", s.status))
                    .unwrap_or("-".into()),
            ),
            (
                "program_status",
                s.as_ref()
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
                "comms_writing",
                s.as_ref()
                    .map(|s| if s.comm_write() { "on" } else { "off" }.to_string())
                    .unwrap_or("-".into()),
            ),
            (
                "eeprom",
                s.as_ref()
                    .map(|s| {
                        if s.ram_dirty() {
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
                    .map(|s| if s.input_error() { "error" } else { "ok" }.to_string())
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
                                        egui::Label::new(RichText::new(v).monospace()).truncate(),
                                    );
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
    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &self.confirm else { return };
        let info = self.info();
        let mut close = false;
        let mut accept = false;
        let mut start_log = self.start_log_on_run;
        // Write, Select and Run need Reset; a state change while the dialog is
        // open disables the action instead of sending it.
        let ready = self.connected() && self.busy.is_none() && self.state() == RunState::Reset;
        let allowed = match confirm {
            Confirm::New | Confirm::Switch(_) | Confirm::Open(_) => true,
            Confirm::Write(_) => ready,
            // The editor must still show what program n holds.
            Confirm::Run(n) => ready && self.editor_matches(*n),
        };
        let edited = matches!(confirm, Confirm::Run(n) if !self.editor_matches(*n));
        let can_stop = self.connected() && self.state().is_controlling();
        let mut stop = false;
        let selected = self.latest.as_ref().and_then(|s| s.program);
        egui::Modal::new(egui::Id::new("confirm")).show(ctx, |ui| {
            ui.set_width(420.0);
            match confirm {
                Confirm::Write(n) => {
                    ui.heading(format!("Save to program {n}?"));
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
                Confirm::Run(n) => {
                    let p = *n as i32;
                    ui.heading(format!("Run program {p}?"));
                    ui.add_space(4.0);
                    if selected != Some(p) {
                        ui.label(format!(
                            "The controller is set to program {}. It is switched to program {p} first, then started.",
                            selected.map(|s| s.to_string()).unwrap_or("—".into())
                        ));
                    }
                    ui.label(
                        RichText::new(
                            "The lamps heat the chamber. Check cooling water, gas flow, the sample and the over-temperature protection before starting.",
                        )
                        .color(AMBER),
                    );
                    match &self.logging {
                        Some(path) => ui.label(
                            RichText::new(format!(
                                "CSV log: recording {}",
                                path.file_name().unwrap_or_default().to_string_lossy()
                            ))
                            .color(TEAL),
                        ),
                        None => ui.checkbox(&mut start_log, "Start CSV log when Run starts"),
                    };
                    let over = self
                        .alarms
                        .and_then(|a| a.into_iter().find(Alarm::is_over_temperature));
                    match (over, self.prefs.auto_reset) {
                        (Some(a), true) => ui.label(format!(
                            "Auto-stop on: over-temperature alarm ({}), input error, PV over the program's highest SP + {PEAK_MARGIN:.0}, PV over {} {}, or PV rising with output at 0 %",
                            a.condition(&info),
                            self.temp(self.prefs.max_sp + OVERSHOOT_MARGIN),
                            info.unit_label()
                        )),
                        (None, true) => ui.label(
                            RichText::new(format!(
                                "Auto-stop on, but the controller has no over-temperature alarm: input error, PV over the program's highest SP + {PEAK_MARGIN:.0}, and PV over {} {} are watched",
                                self.temp(self.prefs.max_sp + OVERSHOOT_MARGIN),
                                info.unit_label()
                            ))
                            .color(AMBER),
                        ),
                        (_, false) => ui.label(
                            RichText::new("Auto-stop is OFF (Settings): the app will not stop the program by itself")
                                .color(AMBER),
                        ),
                    };
                    ui.label(
                        RichText::new("HEAT, cooling water and gas are not visible to the app; check them at the furnace.")
                            .color(MUTED),
                    );
                    if matches!(self.origin, Origin::Loaded(n) | Origin::Written(n) if n as i32 == p) && !self.dirty {
                        ui.label(format!("Program {p}: {}", self.summary(&info)));
                        if let Some(extra) = chain_note(&self.recipe) {
                            ui.label(
                                RichText::new(format!("{extra}: the run continues past the profile shown"))
                                    .color(AMBER),
                            );
                        }
                    } else {
                        ui.label(
                            RichText::new(format!("Program {p} is not shown in the editor; choose it under Program to review its profile."))
                                .color(MUTED),
                        );
                    }
                }
            }
            ui.add_space(10.0);
            // Reserved line so the buttons do not move when the state changes.
            ui.label(
                RichText::new(if allowed {
                    " ".to_string()
                } else {
                    if edited {
                        "Not available now: the editor changed".to_string()
                    } else {
                        format!("Not available now: the controller is {}", state_text(self.state()))
                    }
                })
                .color(ERROR),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = match confirm {
                    Confirm::Write(_) => "Save",
                    Confirm::Run(_) => "Run",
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
        self.start_log_on_run = start_log;
        if stop {
            self.pending_run = None;
            self.worker.send(Request::Run(RunCommand::Reset));
            self.confirm = None;
            return;
        }
        if accept && allowed {
            match self.confirm.take() {
                Some(Confirm::Write(n)) => self.worker.send(Request::WriteProgram {
                    number: n,
                    recipe: self.recipe.clone(),
                    limits: self.limits(),
                    select_after: false,
                }),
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
                Some(Confirm::Run(n)) => {
                    if self.logging.is_none() && self.start_log_on_run {
                        let now = OffsetDateTime::now_utc().to_offset(self.offset);
                        let path = self.prefs.log_dir.join(logger::default_file_name(now));
                        self.worker.send(Request::StartLog(path));
                    }
                    self.trip = None;
                    // A new Run starts a new plot.
                    self.last_run = None;
                    if selected == Some(n as i32) {
                        self.worker.send(Request::Run(RunCommand::Run));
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

    use super::*;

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
