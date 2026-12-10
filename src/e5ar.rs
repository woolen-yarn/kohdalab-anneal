//! OMRON E5AR-T variable map and program (recipe) access, channel 1.
//!
//! Addresses and rules come from OMRON H201 (E5AR-T/E5ER-T User's Manual):
//! section 6 (CompoWay/F) and Appendix A setting lists. Page references are
//! manual pages. Values are 4-byte two's complement with the decimal point
//! removed. Program times are the display digits read as a decimal integer
//! (mm.ss 10.30 -> 1030 -> H'00000406); confirmed on hardware 2026-12-10,
//! where a 10-second segment read back as H'0000000A.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::client::{Client, ClientError, Result, Var};

// Monitors (A-7..A-13).
pub const PV: Var = Var::new(0xC0, 0x0000);
pub const STATUS: Var = Var::new(0xC0, 0x0001);
pub const INTERNAL_SP: Var = Var::new(0xC0, 0x0002);
pub const MV_HEAT: Var = Var::new(0xC0, 0x0004);
pub const PRESENT_SP: Var = Var::new(0xC1, 0x0003);
pub const VERSION: Var = Var::new(0xC4, 0x0000);
pub const PROGRAM_STATUS: Var = Var::new(0xC4, 0x0007);
/// Selected program number; writable only in Reset (8-10).
pub const PROGRAM_NO: Var = Var::new(0xC6, 0x0008);
pub const SEGMENT_NO: Var = Var::new(0xC6, 0x0009);
pub const STANDBY_REMAINING: Var = Var::new(0xC6, 0x000A);
pub const PROGRAM_ELAPSED: Var = Var::new(0xC6, 0x000B);
pub const SEGMENT_ELAPSED: Var = Var::new(0xC6, 0x000C);
pub const SEGMENT_REMAINING: Var = Var::new(0xC6, 0x000D);
pub const REPETITION_MONITOR: Var = Var::new(0xC6, 0x000E);

// Input initial setting (setting area 1 type, readable in area 0).
pub const INPUT_TYPE: Var = Var::new(0xCC, 0x0000);
pub const TEMP_UNIT: Var = Var::new(0xCC, 0x0001);
pub const DECIMAL_POINT: Var = Var::new(0xCC, 0x000F);

// Control initial setting (A-25).
pub const SEGMENT_CAPACITY: Var = Var::new(0xCD, 0x0015);

// Program setting level D8 (A-14/A-15). Selector based: set program, then segment.
pub const PROG_EDIT: Var = Var::new(0xD8, 0x0000);
pub const PROG_SEGMENTS_USED: Var = Var::new(0xD8, 0x0001);
pub const PROG_SEGMENT_EDIT: Var = Var::new(0xD8, 0x0002);
pub const PROG_PID_SET: Var = Var::new(0xD8, 0x0003);
pub const PROG_ALARM_SET: Var = Var::new(0xD8, 0x0004);
pub const PROG_WAIT_HIGH: Var = Var::new(0xD8, 0x0005);
pub const PROG_WAIT_LOW: Var = Var::new(0xD8, 0x0006);
pub const PROG_REPETITIONS: Var = Var::new(0xD8, 0x0007);
pub const PROG_LINK: Var = Var::new(0xD8, 0x0008);
pub const SEG_SP: Var = Var::new(0xD8, 0x0010);
pub const SEG_RATE: Var = Var::new(0xD8, 0x0011);
pub const SEG_TIME: Var = Var::new(0xD8, 0x0012);
pub const SEG_WAIT: Var = Var::new(0xD8, 0x0013);

// Operation command codes (3005, 6-24..6-36). Related info: CH1 = 0x0n.
pub const OP_RUN_RESET: u8 = 0x01;
pub const OP_HOLD: u8 = 0x12;
pub const OP_ADVANCE: u8 = 0x13;

// C0:0001 status bits (A-8/A-9).
pub const ST_INPUT_ERROR: u32 = 1 << 6;
pub const ST_DISPLAY_RANGE: u32 = 1 << 5;
pub const ST_OUTPUT_HEAT: u32 = 1 << 8;
pub const ST_RAM_MODE: u32 = 1 << 20;
pub const ST_RAM_DIRTY: u32 = 1 << 21;
pub const ST_AREA1: u32 = 1 << 22;
pub const ST_AT: u32 = 1 << 23;
pub const ST_RESET: u32 = 1 << 24;
pub const ST_COMM_WRITE: u32 = 1 << 25;
pub const ST_MANUAL: u32 = 1 << 26;

/// Alarm 1–4 ON bits (C0:0001 bits 12–15); alarm n is `ST_ALARM_1 << (n - 1)`.
pub const ST_ALARM_1: u32 = 1 << 12;

// Alarm settings (A-7, alarm setting level CF). Alarm n type is at
// CF:0000 + 3(n-1); its present alarm value at C1:0004 + 3(n-1).
pub const ALARM_TYPE_1: Var = Var::new(0xCF, 0x0000);
pub const ALARM_VALUE_1: Var = Var::new(0xC1, 0x0004);

// C4:0007 program status bits (A-10/A-11).
pub const PS_HOLD: u32 = 1 << 16;
pub const PS_WAIT: u32 = 1 << 17;
pub const PS_RAMP: u32 = 1 << 21;
pub const PS_END: u32 = 1 << 22;
pub const PS_STANDBY: u32 = 1 << 23;

/// Program time unit (CD:0016).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeUnit {
    HoursMinutes,
    MinutesSeconds,
    MinutesSecondsTenths,
}

impl TimeUnit {
    pub fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::HoursMinutes),
            1 => Some(Self::MinutesSeconds),
            2 => Some(Self::MinutesSecondsTenths),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::HoursMinutes => "hh.mm",
            Self::MinutesSeconds => "mm.ss",
            Self::MinutesSecondsTenths => "mm.ss.d",
        }
    }

    /// Longest segment time the controller accepts, in seconds.
    pub fn max_seconds(self) -> f64 {
        match self {
            Self::HoursMinutes => (99 * 60 + 59) as f64 * 60.0,
            Self::MinutesSeconds => (99 * 60 + 59) as f64,
            Self::MinutesSecondsTenths => (99 * 60 + 59) as f64 + 0.9,
        }
    }

    /// Smallest step, in seconds.
    pub fn resolution(self) -> f64 {
        match self {
            Self::HoursMinutes => 60.0,
            Self::MinutesSeconds => 1.0,
            Self::MinutesSecondsTenths => 0.1,
        }
    }

    /// Encode seconds as display digits read as decimal, e.g. 630 s in mm.ss -> 1030.
    pub fn encode(self, seconds: f64) -> std::result::Result<i32, String> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(format!("time {seconds} s is not valid"));
        }
        if seconds > self.max_seconds() + 1e-9 {
            return Err(format!(
                "time {} exceeds the controller limit {}",
                format_duration(seconds),
                format_duration(self.max_seconds())
            ));
        }
        let steps = (seconds / self.resolution()).round() as u64;
        if ((steps as f64) * self.resolution() - seconds).abs() > 1e-6 {
            return Err(format!(
                "time {seconds} s is not a multiple of {} s",
                self.resolution()
            ));
        }
        let value = match self {
            Self::HoursMinutes | Self::MinutesSeconds => (steps / 60) * 100 + steps % 60,
            Self::MinutesSecondsTenths => {
                let s = steps / 10;
                (s / 60) * 1000 + (s % 60) * 10 + steps % 10
            }
        };
        Ok(value as i32)
    }

    pub fn decode(self, raw: i32) -> std::result::Result<f64, String> {
        if !(0..=99_599).contains(&raw) {
            return Err(format!("time value {raw} is out of range"));
        }
        let n = raw as u64;
        let (major, minor, tenth) = match self {
            Self::MinutesSecondsTenths => (n / 1000, (n / 10) % 100, n % 10),
            _ => (n / 100, n % 100, 0),
        };
        if minor > 59 {
            return Err(format!("time value {raw} has {minor} in the 0-59 field"));
        }
        Ok(match self {
            Self::HoursMinutes => (major * 3600 + minor * 60) as f64,
            Self::MinutesSeconds => (major * 60 + minor) as f64,
            Self::MinutesSecondsTenths => (major * 60 + minor) as f64 + tenth as f64 / 10.0,
        })
    }
}

pub fn format_duration(seconds: f64) -> String {
    let total = seconds.round() as u64;
    let (h, m, s) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Segment capacity code (CD:0015) -> segments per program.
pub fn segments_per_program(code: i32) -> Option<u8> {
    match code {
        0 => Some(8),
        1 => Some(12),
        2 => Some(16),
        3 => Some(20),
        4 => Some(32),
        _ => None,
    }
}

/// Programs available for a given segments-per-program (total 256 segments).
pub fn program_count(segments: u8) -> u8 {
    match segments {
        8 => 32,
        12 => 20,
        16 => 16,
        20 => 12,
        32 => 8,
        _ => 1,
    }
}

/// Fixed controller configuration read once after connecting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControllerInfo {
    pub model: String,
    pub version: i32,
    pub input_type: i32,
    pub fahrenheit: bool,
    pub decimals: u8,
    pub segments_per_program: u8,
    pub program_count: u8,
    pub time_unit: TimeUnit,
    /// true when CD:0017 selects rate-of-rise programming.
    pub rate_mode: bool,
    pub ramp_time_unit: i32,
    /// CD:0019 PV Start: how segment 1 begins (manual 5-37).
    #[serde(default)]
    pub pv_start: PvStart,
}

/// Operation at program start (CD:0019).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PvStart {
    /// SP start: the SP jumps to the segment 1 SP at Run (MILA-5000 setting).
    #[default]
    Sp,
    /// PV start, slope priority: starts where the program first meets the PV.
    PvSlope,
    /// PV start, time priority: SP starts at the PV and ramps over segment 1.
    PvTime,
}

impl PvStart {
    pub fn from_code(code: i32) -> Self {
        match code {
            1 => Self::PvSlope,
            2 => Self::PvTime,
            _ => Self::Sp,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Sp => "SP start",
            Self::PvSlope => "PV start (slope priority)",
            Self::PvTime => "PV start (time priority)",
        }
    }

    /// SP at the beginning of segment 1, for a program started at `pv`.
    pub fn start_sp(&self, recipe: &Recipe, pv: f64) -> f64 {
        match self {
            Self::Sp => recipe.segments.first().map(|s| s.sp).unwrap_or(pv),
            Self::PvSlope | Self::PvTime => pv,
        }
    }

    /// With SP start, a first segment far from the PV makes the SP jump.
    /// Returns the jump size when it exceeds `threshold`.
    pub fn jump(&self, recipe: &Recipe, pv: f64, threshold: f64) -> Option<f64> {
        let first = recipe.segments.first()?.sp;
        (*self == Self::Sp && first - pv > threshold).then_some(first - pv)
    }
}

impl ControllerInfo {
    pub fn unit_label(&self) -> &'static str {
        if self.fahrenheit { "°F" } else { "°C" }
    }

    pub fn scale(&self) -> f64 {
        10f64.powi(self.decimals as i32)
    }

    pub fn to_eu(&self, raw: i32) -> f64 {
        raw as f64 / self.scale()
    }

    pub fn from_eu(&self, value: f64) -> std::result::Result<i32, String> {
        if !value.is_finite() {
            return Err("temperature is not a number".into());
        }
        let raw = (value * self.scale()).round();
        if ((raw / self.scale()) - value).abs() > 1e-6 {
            return Err(format!(
                "{value} has more than {} decimal place(s)",
                self.decimals
            ));
        }
        Ok(raw as i32)
    }
}

pub fn read_info(c: &mut Client) -> Result<ControllerInfo> {
    let model = c.read_model()?;
    let version = c.read_one(VERSION)?;
    let input = c.read(INPUT_TYPE, 2)?;
    let decimals = c.read_one(DECIMAL_POINT)?;
    let program = c.read(SEGMENT_CAPACITY, 5)?;
    let segments = segments_per_program(program[0])
        .ok_or_else(|| ClientError::Data(format!("segment capacity code {}", program[0])))?;
    let time_unit = TimeUnit::from_code(program[1])
        .ok_or_else(|| ClientError::Data(format!("time unit code {}", program[1])))?;
    if !(0..=3).contains(&decimals) {
        return Err(ClientError::Data(format!("decimal point {decimals}")));
    }
    Ok(ControllerInfo {
        model,
        version,
        input_type: input[0],
        fahrenheit: input[1] == 1,
        decimals: decimals as u8,
        segments_per_program: segments,
        program_count: program_count(segments),
        time_unit,
        rate_mode: program[2] == 1,
        ramp_time_unit: program[3],
        pv_start: PvStart::from_code(program[4]),
    })
}

/// Run state derived from C0:0001 and C4:0007.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunState {
    #[default]
    Unknown,
    Reset,
    Standby,
    Running,
    Hold,
    Wait,
    End,
    Manual,
    SettingArea1,
}

impl RunState {
    pub fn from_status(status: u32, program_status: u32) -> Self {
        if status & ST_AREA1 != 0 {
            Self::SettingArea1
        } else if status & ST_RESET != 0 {
            Self::Reset
        } else if status & ST_MANUAL != 0 {
            Self::Manual
        } else if program_status & PS_END != 0 {
            Self::End
        } else if program_status & PS_STANDBY != 0 {
            Self::Standby
        } else if program_status & PS_HOLD != 0 {
            Self::Hold
        } else if program_status & PS_WAIT != 0 {
            Self::Wait
        } else {
            Self::Running
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Reset => "Reset",
            Self::Standby => "Standby",
            Self::Running => "Run",
            Self::Hold => "Hold",
            Self::Wait => "Wait",
            Self::End => "End",
            Self::Manual => "Manual",
            Self::SettingArea1 => "Setting area 1",
        }
    }

    pub fn is_operating(self) -> bool {
        matches!(
            self,
            Self::Running | Self::Hold | Self::Wait | Self::Standby | Self::Manual
        )
    }

    /// The controller may still drive the heater: operating, or End, where
    /// it keeps controlling at the last segment's SP until Reset. Safety
    /// checks use this, so a program that ends hot stays protected.
    pub fn is_controlling(self) -> bool {
        self.is_operating() || self == Self::End
    }
}

impl fmt::Display for RunState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

// ---------------------------------------------------------------- recipes

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    /// Target set point at the end of the segment, in engineering units.
    pub sp: f64,
    /// Segment time in seconds (ramp/soak time; soak time in rate mode).
    pub time_s: f64,
    /// Rate of rise in EU per ramp-time unit (rate-of-rise mode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<f64>,
    #[serde(default)]
    pub wait: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recipe {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub note: String,
    pub segments: Vec<Segment>,
    /// 0 = automatic PID set selection.
    #[serde(default)]
    pub pid_set: i32,
    #[serde(default = "one")]
    pub alarm_set: i32,
    /// Wait band (EU); 0 = OFF.
    #[serde(default)]
    pub wait_band_high: f64,
    #[serde(default)]
    pub wait_band_low: f64,
    /// Extra repetitions (runs = value + 1).
    #[serde(default)]
    pub repetitions: i32,
    /// Program to run next; 0 = none.
    #[serde(default)]
    pub link: i32,
}

fn one() -> i32 {
    1
}

impl Default for Recipe {
    fn default() -> Self {
        Self {
            name: String::new(),
            note: String::new(),
            segments: vec![Segment {
                sp: 25.0,
                time_s: 60.0,
                rate: None,
                wait: false,
            }],
            pid_set: 0,
            alarm_set: 1,
            wait_band_high: 0.0,
            wait_band_low: 0.0,
            repetitions: 0,
            link: 0,
        }
    }
}

/// Software limits applied before any write, in addition to the controller's own checks.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SafetyLimits {
    pub max_sp: f64,
    pub min_sp: f64,
}

impl Default for SafetyLimits {
    fn default() -> Self {
        Self {
            max_sp: 1000.0,
            min_sp: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    /// 1-based segment, or None for program-level issues.
    pub segment: Option<usize>,
    pub message: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.segment {
            Some(n) => write!(f, "Segment {n}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl Recipe {
    pub fn validate(&self, info: &ControllerInfo, limits: &SafetyLimits) -> Vec<Issue> {
        let mut issues = Vec::new();
        let mut push = |segment, message: String| issues.push(Issue { segment, message });
        if self.segments.is_empty() {
            push(None, "a program needs at least one segment".into());
        }
        if self.segments.len() > info.segments_per_program as usize {
            push(
                None,
                format!(
                    "{} segments; this controller allows {} per program",
                    self.segments.len(),
                    info.segments_per_program
                ),
            );
        }
        for (i, seg) in self.segments.iter().enumerate() {
            let n = Some(i + 1);
            if let Err(e) = info.from_eu(seg.sp) {
                push(n, e);
            }
            if seg.sp > limits.max_sp || seg.sp < limits.min_sp {
                push(
                    n,
                    format!(
                        "SP {} {} is outside the safety limit {}–{} {}",
                        seg.sp,
                        info.unit_label(),
                        limits.min_sp,
                        limits.max_sp,
                        info.unit_label()
                    ),
                );
            }
            if let Err(e) = info.time_unit.encode(seg.time_s) {
                push(n, e);
            }
            if info.rate_mode && seg.rate.is_none() {
                push(n, "rate of rise is required in rate-of-rise mode".into());
            }
        }
        for (label, band) in [
            ("upper wait band", self.wait_band_high),
            ("lower wait band", self.wait_band_low),
        ] {
            if !(0.0..=WAIT_BAND_MAX).contains(&band) {
                push(
                    None,
                    format!(
                        "{label} must be 0–{WAIT_BAND_MAX} {} (0 = OFF)",
                        info.unit_label()
                    ),
                );
            } else if let Err(e) = info.from_eu(band) {
                push(None, format!("{label}: {e}"));
            }
        }
        if !(0..=8).contains(&self.pid_set) {
            push(None, "PID set must be 0–8".into());
        }
        if !(1..=4).contains(&self.alarm_set) {
            push(None, "alarm set must be 1–4".into());
        }
        if !(0..=9999).contains(&self.repetitions) {
            push(None, "repetitions must be 0–9999".into());
        }
        if !(0..=info.program_count as i32).contains(&self.link) {
            push(None, format!("link must be 0–{}", info.program_count));
        }
        issues
    }

    /// Profile as (time_s, sp) points, starting at `start_sp`
    /// (see `PvStart::start_sp`).
    pub fn profile(&self, start_sp: f64) -> Vec<[f64; 2]> {
        let mut t = 0.0;
        let mut points = vec![[0.0, start_sp]];
        for seg in &self.segments {
            t += seg.time_s;
            points.push([t, seg.sp]);
        }
        points
    }

    pub fn total_seconds(&self) -> f64 {
        self.segments.iter().map(|s| s.time_s).sum()
    }
}

/// Progress callback: (done, total, message).
pub type Progress<'a> = &'a mut dyn FnMut(usize, usize, &str);

/// Turns communications writing on for the duration of a closure, then restores it.
fn with_comm_write<T>(c: &mut Client, f: impl FnOnce(&mut Client) -> Result<T>) -> Result<T> {
    let was_enabled = c.read_one(STATUS)? as u32 & ST_COMM_WRITE != 0;
    if was_enabled {
        // Left on by an interrupted session: a new Client still believes it is
        // locked, so sync it instead of refusing every later write.
        c.sync_write_unlocked(true);
    } else {
        c.set_comm_write(true)?;
    }
    let result = f(c);
    if !was_enabled {
        let restore = c.set_comm_write(false);
        if result.is_ok() {
            restore?;
        }
    }
    result
}

fn check_area0(c: &mut Client) -> Result<u32> {
    let status = c.read_one(STATUS)? as u32;
    if status & ST_AREA1 != 0 {
        return Err(ClientError::Data(
            "controller is in setting area 1; finish or software-reset it first".into(),
        ));
    }
    Ok(status)
}

/// Read program `number` (1-based). Needs communications writing only to move
/// the D8 edit selectors; no program data is changed.
/// One of the controller's four alarms: type (0–11, manual 4-38) and value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Alarm {
    pub kind: i32,
    /// Alarm value X in EU (absolute or deviation from SP, by type).
    pub value: f64,
}

impl Alarm {
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            0 => "off",
            1 => "upper/lower deviation",
            2 => "upper deviation",
            3 => "lower deviation",
            4 => "deviation range",
            5 => "upper/lower deviation, standby",
            6 => "upper deviation, standby",
            7 => "lower deviation, standby",
            8 => "absolute upper limit",
            9 => "absolute lower limit",
            10 => "absolute upper limit, standby",
            11 => "absolute lower limit, standby",
            _ => "unknown type",
        }
    }

    /// An absolute upper-limit alarm: ON when PV exceeds a fixed temperature.
    pub fn is_over_temperature(&self) -> bool {
        matches!(self.kind, 8 | 10)
    }

    /// Short condition, e.g. "PV > 1000.0 °C" or "PV > SP + 0.0".
    pub fn condition(&self, info: &ControllerInfo) -> String {
        let prec = info.decimals as usize;
        let v = self.value;
        let u = info.unit_label();
        match self.kind {
            0 => "off".into(),
            8 | 10 => format!("PV > {v:.prec$} {u}"),
            9 | 11 => format!("PV < {v:.prec$} {u}"),
            2 | 6 => format!("PV > SP + {v:.prec$}"),
            3 | 7 => format!("PV < SP − {v:.prec$}"),
            _ => self.kind_label().into(),
        }
    }
}

/// Read the four alarm types and present alarm values (read-only).
pub fn read_alarms(c: &mut Client, info: &ControllerInfo) -> Result<[Alarm; 4]> {
    let kinds = c.read(ALARM_TYPE_1, 10)?;
    let values = c.read(ALARM_VALUE_1, 10)?;
    Ok(std::array::from_fn(|i| Alarm {
        kind: kinds[3 * i],
        value: info.to_eu(values[3 * i]),
    }))
}

/// Largest wait band accepted by `Recipe::validate` (EU).
pub const WAIT_BAND_MAX: f64 = 1300.0;

pub fn read_program(
    c: &mut Client,
    info: &ControllerInfo,
    number: u8,
    progress: Progress,
) -> Result<Recipe> {
    read_program_cancellable(c, info, number, progress, &AtomicBool::new(false))
}

/// Message of the error returned when `abort` stops a read.
pub const READ_ABORTED: &str = "program read stopped for Reset";

/// `read_program` that stops between segments once `abort` is set, so a
/// queued Reset is not held up by a long read.
pub fn read_program_cancellable(
    c: &mut Client,
    info: &ControllerInfo,
    number: u8,
    progress: Progress,
    abort: &AtomicBool,
) -> Result<Recipe> {
    if number == 0 || number > info.program_count {
        return Err(ClientError::Data(format!(
            "program {number} does not exist"
        )));
    }
    check_area0(c)?;
    with_comm_write(c, |c| {
        c.write(PROG_EDIT, &[number as i32])?;
        let head = c.read(PROG_SEGMENTS_USED, 8)?;
        let used = head[0].clamp(0, info.segments_per_program as i32) as usize;
        let mut recipe = Recipe {
            name: format!("Program {number}"),
            note: String::new(),
            segments: Vec::with_capacity(used),
            pid_set: head[2],
            alarm_set: head[3],
            wait_band_high: info.to_eu(head[4]),
            wait_band_low: info.to_eu(head[5]),
            repetitions: head[6],
            link: head[7],
        };
        for s in 1..=used {
            if abort.load(Ordering::Relaxed) {
                return Err(ClientError::Data(READ_ABORTED.into()));
            }
            progress(s, used, &format!("Reading segment {s}/{used}"));
            c.write(PROG_SEGMENT_EDIT, &[s as i32])?;
            let v = c.read(SEG_SP, 4)?;
            let time_s = info
                .time_unit
                .decode(v[2])
                .map_err(|e| ClientError::Data(format!("segment {s}: {e}")))?;
            recipe.segments.push(Segment {
                sp: info.to_eu(v[0]),
                time_s,
                rate: info.rate_mode.then(|| info.to_eu(v[1])),
                wait: v[3] != 0,
            });
        }
        c.write(PROG_SEGMENT_EDIT, &[0])?;
        Ok(recipe)
    })
}

/// Write `recipe` into program `number`, then read it back and compare.
/// Requires the controller to be in Reset.
pub fn write_program(
    c: &mut Client,
    info: &ControllerInfo,
    number: u8,
    recipe: &Recipe,
    limits: &SafetyLimits,
    progress: Progress,
) -> Result<Recipe> {
    let issues = recipe.validate(info, limits);
    if let Some(first) = issues.first() {
        return Err(ClientError::Data(format!("recipe is not valid: {first}")));
    }
    if number == 0 || number > info.program_count {
        return Err(ClientError::Data(format!(
            "program {number} does not exist"
        )));
    }
    let status = check_area0(c)?;
    if status & ST_RESET == 0 {
        return Err(ClientError::Data(
            "controller must be in Reset to write a program".into(),
        ));
    }
    let total = recipe.segments.len();
    with_comm_write(c, |c| {
        c.write(PROG_EDIT, &[number as i32])?;
        c.write(PROG_SEGMENTS_USED, &[total as i32])?;
        for (i, seg) in recipe.segments.iter().enumerate() {
            let s = i + 1;
            progress(s, total, &format!("Writing segment {s}/{total}"));
            c.write(PROG_SEGMENT_EDIT, &[s as i32])?;
            let sp = info.from_eu(seg.sp).map_err(ClientError::Data)?;
            let time = info
                .time_unit
                .encode(seg.time_s)
                .map_err(ClientError::Data)?;
            c.write(SEG_SP, &[sp])?;
            if info.rate_mode {
                let rate = info
                    .from_eu(seg.rate.unwrap_or(0.0))
                    .map_err(ClientError::Data)?;
                c.write(SEG_RATE, &[rate])?;
            }
            c.write(SEG_TIME, &[time])?;
            c.write(SEG_WAIT, &[i32::from(seg.wait)])?;
        }
        c.write(PROG_SEGMENT_EDIT, &[0])?;
        let wait_high = info
            .from_eu(recipe.wait_band_high)
            .map_err(ClientError::Data)?;
        let wait_low = info
            .from_eu(recipe.wait_band_low)
            .map_err(ClientError::Data)?;
        c.write(
            PROG_PID_SET,
            &[
                recipe.pid_set,
                recipe.alarm_set,
                wait_high,
                wait_low,
                recipe.repetitions,
                recipe.link,
            ],
        )?;
        Ok(())
    })?;
    progress(total, total, "Verifying");
    let mut readback = read_program(c, info, number, &mut |_, _, _| {})?;
    readback.name = recipe.name.clone();
    readback.note = recipe.note.clone();
    if !same_program(&readback, recipe, info) {
        return Err(ClientError::Data(
            "read-back does not match what was written; check the program on the controller".into(),
        ));
    }
    Ok(readback)
}

pub fn same_program(a: &Recipe, b: &Recipe, info: &ControllerInfo) -> bool {
    let eq = |x: f64, y: f64| info.from_eu(x).ok() == info.from_eu(y).ok();
    a.segments.len() == b.segments.len()
        && a.segments.iter().zip(&b.segments).all(|(x, y)| {
            eq(x.sp, y.sp)
                && info.time_unit.encode(x.time_s).ok() == info.time_unit.encode(y.time_s).ok()
                && x.wait == y.wait
                && (!info.rate_mode || eq(x.rate.unwrap_or(0.0), y.rate.unwrap_or(0.0)))
        })
        && a.pid_set == b.pid_set
        && a.alarm_set == b.alarm_set
        && eq(a.wait_band_high, b.wait_band_high)
        && eq(a.wait_band_low, b.wait_band_low)
        && a.repetitions == b.repetitions
        && a.link == b.link
}

/// Select the program that Run will start. Only valid in Reset.
pub fn select_program(c: &mut Client, info: &ControllerInfo, number: u8) -> Result<()> {
    if number == 0 || number > info.program_count {
        return Err(ClientError::Data(format!(
            "program {number} does not exist"
        )));
    }
    let status = check_area0(c)?;
    if status & ST_RESET == 0 {
        return Err(ClientError::Data(
            "program can be selected only in Reset".into(),
        ));
    }
    with_comm_write(c, |c| c.write(PROGRAM_NO, &[number as i32]))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunCommand {
    Run,
    Reset,
    Hold,
    ReleaseHold,
    Advance,
}

impl RunCommand {
    pub fn label(self) -> &'static str {
        match self {
            Self::Run => "Run",
            Self::Reset => "Reset",
            Self::Hold => "Hold",
            Self::ReleaseHold => "Release hold",
            Self::Advance => "Advance",
        }
    }
}

pub fn run_command(c: &mut Client, cmd: RunCommand) -> Result<()> {
    check_area0(c)?;
    let (code, info) = match cmd {
        RunCommand::Run => (OP_RUN_RESET, 0x00),
        RunCommand::Reset => (OP_RUN_RESET, 0x01),
        RunCommand::Hold => (OP_HOLD, 0x01),
        RunCommand::ReleaseHold => (OP_HOLD, 0x00),
        RunCommand::Advance => (OP_ADVANCE, 0x00),
    };
    with_comm_write(c, |c| c.operation(code, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SP start (the MILA-5000 setting): the profile starts at the segment 1
    /// SP, and a first segment far above the PV is reported as a jump.
    #[test]
    fn sp_start_jumps_to_segment_one() {
        let seg = |sp, time_s| Segment {
            sp,
            time_s,
            rate: None,
            wait: false,
        };
        let step = Recipe {
            segments: vec![seg(80.0, 120.0), seg(80.0, 120.0)],
            ..Recipe::default()
        };
        assert_eq!(PvStart::Sp.start_sp(&step, 20.0), 80.0);
        assert_eq!(PvStart::PvTime.start_sp(&step, 20.0), 20.0);
        assert_eq!(PvStart::Sp.jump(&step, 20.0, 20.0), Some(60.0));
        assert_eq!(PvStart::PvTime.jump(&step, 20.0, 20.0), None);
        let ramped = Recipe {
            segments: vec![seg(25.0, 10.0), seg(80.0, 120.0)],
            ..Recipe::default()
        };
        assert_eq!(PvStart::Sp.jump(&ramped, 20.0, 20.0), None);
        assert_eq!(
            ramped.profile(PvStart::Sp.start_sp(&ramped, 20.0))[0],
            [0.0, 25.0]
        );
    }

    #[test]
    fn mm_ss_encoding_matches_display_digits() {
        let u = TimeUnit::MinutesSeconds;
        assert_eq!(u.encode(630.0).unwrap(), 1030);
        assert_eq!(u.encode(5999.0).unwrap(), 9959);
        assert_eq!(u.decode(1030).unwrap(), 630.0);
        // Observed on the MILA-5000: H'0000000A is a 10-second segment.
        assert_eq!(u.decode(0x0A).unwrap(), 10.0);
        assert!(u.encode(6000.0).is_err());
        assert!(u.encode(1.5).is_err());
        assert!(u.decode(60).is_err());
    }

    #[test]
    fn hh_mm_and_tenths() {
        assert_eq!(TimeUnit::HoursMinutes.encode(3600.0 + 120.0).unwrap(), 102);
        assert_eq!(TimeUnit::HoursMinutes.decode(102).unwrap(), 3720.0);
        let t = TimeUnit::MinutesSecondsTenths;
        assert_eq!(t.encode(61.5).unwrap(), 1015);
        assert_eq!(t.decode(1015).unwrap(), 61.5);
    }

    #[test]
    fn run_state_from_bits() {
        assert_eq!(RunState::from_status(0x4100_E000, 0), RunState::Reset);
        assert_eq!(RunState::from_status(0x4000_0000, PS_HOLD), RunState::Hold);
        assert_eq!(RunState::from_status(0x4000_0000, 0), RunState::Running);
    }
}
