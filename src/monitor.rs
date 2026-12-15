//! One poll of the live values shown in the GUI and written to the CSV log.

use crate::client::{Client, Result};
use crate::e5ar::{self, ControllerInfo, RunState};

/// One ES100 sample. Missing blocks are unknown, never carried forward.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Es100Diagnostics {
    pub wait: Option<bool>,
    pub wait_alarm: Option<bool>,
    pub heater_burnout: Option<bool>,
    pub count_alarm: Option<bool>,
    pub events: Option<[bool; 10]>,
    pub error_groups: Option<[u8; 16]>,
}

impl Es100Diagnostics {
    pub fn flags(self) -> [Option<bool>; 3] {
        [self.wait_alarm, self.heater_burnout, self.count_alarm]
    }
    pub fn events_text(self) -> String {
        let Some(events) = self.events else {
            return "unavailable".into();
        };
        let active: Vec<_> = events
            .iter()
            .enumerate()
            .filter(|(_, v)| **v)
            .map(|(i, _)| (i + 1).to_string())
            .collect();
        if active.is_empty() {
            "none".into()
        } else {
            active.join("+")
        }
    }
    pub fn errors_text(self) -> String {
        let Some(groups) = self.error_groups else {
            return "unavailable".into();
        };
        let active: Vec<_> = groups
            .iter()
            .enumerate()
            .filter(|(_, v)| **v != 0)
            .map(|(i, v)| format!("G{i} 0x{v:02X}"))
            .collect();
        if active.is_empty() {
            "none".into()
        } else {
            active.join(" · ")
        }
    }
}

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
    pub es100: bool,
    pub diagnostics: Es100Diagnostics,
}

impl Snapshot {
    /// Internally segments are one-based for the common profile math.
    pub fn panel_step(&self) -> Option<i32> {
        self.segment.map(|i| i - i32::from(self.es100))
    }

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
        if self.es100 {
            let d = self.diagnostics;
            let mut on: Vec<_> = ["wait", "heater_burnout", "on_off_count"]
                .into_iter()
                .zip(d.flags())
                .filter_map(|(name, v)| (v == Some(true)).then_some(name))
                .collect();
            if d.flags().contains(&None) {
                on.push("unavailable");
            }
            return on.join("+");
        }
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
        es100: false,
        diagnostics: Default::default(),
    })
}
