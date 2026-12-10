//! One poll of the live values shown in the GUI and written to the CSV log.

use crate::client::{Client, Result};
use crate::e5ar::{self, ControllerInfo, RunState};

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// RFC 3339 local timestamp at the moment the PV was read.
    pub timestamp: String,
    /// Seconds since the worker started (monotonic), for plotting.
    pub t: f64,
    pub pv: Option<f64>,
    pub sp: Option<f64>,
    pub mv: Option<f64>,
    pub status: u32,
    pub program_status: u32,
    pub run_state: RunState,
    pub program: Option<i32>,
    pub segment: Option<i32>,
    pub segment_remaining_s: Option<f64>,
    pub program_elapsed_s: Option<f64>,
    pub simulated: bool,
}

impl Snapshot {
    pub fn input_error(&self) -> bool {
        self.status & (e5ar::ST_INPUT_ERROR | e5ar::ST_DISPLAY_RANGE) != 0
    }
    pub fn comm_write(&self) -> bool {
        self.status & e5ar::ST_COMM_WRITE != 0
    }
    pub fn ram_dirty(&self) -> bool {
        self.status & e5ar::ST_RAM_DIRTY != 0
    }
    pub fn heating(&self) -> bool {
        self.status & e5ar::ST_OUTPUT_HEAT != 0
    }
    /// Alarm `n` (1–4) output ON.
    pub fn alarm(&self, n: usize) -> bool {
        (1..=4).contains(&n) && self.status & (e5ar::ST_ALARM_1 << (n - 1)) != 0
    }
    /// Alarms that are ON, e.g. "2+3"; empty when none.
    pub fn alarms_text(&self) -> String {
        (1..=4)
            .filter(|&n| self.alarm(n))
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("+")
    }
}

pub fn poll(c: &mut Client, info: &ControllerInfo, t: f64, timestamp: String) -> Result<Snapshot> {
    // C0:0000-0004 in one request: PV, status, internal SP, (reserved), MV heat.
    let c0 = c.read(e5ar::PV, 5)?;
    let program_status = c.read_one(e5ar::PROGRAM_STATUS)? as u32;
    // C6:0008-000D: program no., segment no., standby, elapsed program/segment, remaining.
    let c6 = c.read(e5ar::PROGRAM_NO, 6)?;
    let status = c0[1] as u32;
    let run_state = RunState::from_status(status, program_status);
    let input_bad = status & (e5ar::ST_INPUT_ERROR | e5ar::ST_DISPLAY_RANGE) != 0;
    let time = |raw: i32| info.time_unit.decode(raw).ok();
    Ok(Snapshot {
        timestamp,
        t,
        pv: (!input_bad).then(|| info.to_eu(c0[0])),
        sp: Some(info.to_eu(c0[2])),
        mv: Some(c0[4] as f64 / 10.0),
        status,
        program_status,
        run_state,
        program: Some(c6[0]),
        segment: Some(c6[1]),
        program_elapsed_s: time(c6[3]),
        segment_remaining_s: time(c6[5]),
        simulated: c.is_simulated(),
    })
}
