//! Safety checks on live samples: automatic stop (controller Reset)
//! conditions, a warning when the controller asks for heat but the
//! temperature does not respond, and runaway heating with output at 0 %.
//!
//! What the controller cannot report: the furnace's HEAT switch, cooling
//! water, gas and door interlocks are not wired to its event inputs, so they
//! are not observed here. The stall warning is the indirect sign of missing
//! lamp power.

use std::collections::VecDeque;

use crate::e5ar::Alarm;
use crate::monitor::Snapshot;

/// PV this far above the app's SP limit stops a running program.
pub const OVERSHOOT_MARGIN: f64 = 20.0;

/// PV this far above the highest SP of the running program stops it.
pub const PEAK_MARGIN: f64 = 30.0;

/// Highest SP of the running program so far (from live samples, so no
/// program read is needed). Joining a program already running starts from
/// max(SP, PV) so a cooling PV above the SP does not trip.
#[derive(Debug, Clone, Default)]
pub struct PeakGuard {
    peak: Option<f64>,
    over: u32,
}

impl PeakGuard {
    /// Feed one sample; returns a reason after two samples in a row above
    /// the peak + `PEAK_MARGIN` while a program runs.
    pub fn push(&mut self, s: &Snapshot) -> Option<String> {
        if !s.run_state.is_controlling() {
            self.peak = None;
            self.over = 0;
            return None;
        }
        let (Some(pv), Some(sp)) = (s.pv, s.sp) else {
            return None;
        };
        let peak = match self.peak {
            Some(peak) => peak.max(sp),
            None => sp.max(pv),
        };
        self.peak = Some(peak);
        if pv > peak + PEAK_MARGIN {
            self.over += 1;
        } else {
            self.over = 0;
        }
        (self.over >= 2).then(|| {
            format!(
                "PV {pv:.1} is more than {PEAK_MARGIN:.0} above the program's highest SP {peak:.1}"
            )
        })
    }

    pub fn peak(&self) -> Option<f64> {
        self.peak
    }
}

/// Detects heating that the controller is not asking for: output at 0 %
/// (and the heat output bit off) while PV keeps rising by `rise_min` over
/// `window_s` seconds. A stuck lamp relay or SSR does this; stopping the
/// program does not cut that power, the furnace's main power does.
#[derive(Debug, Clone)]
pub struct RunawayDetector {
    pub window_s: f64,
    pub rise_min: f64,
    samples: VecDeque<(f64, f64)>,
}

impl Default for RunawayDetector {
    fn default() -> Self {
        Self {
            window_s: 60.0,
            rise_min: 5.0,
            samples: VecDeque::new(),
        }
    }
}

impl RunawayDetector {
    pub fn push(&mut self, s: &Snapshot) -> Option<String> {
        let off = s.mv.is_some_and(|mv| mv <= 0.0) && !s.heating();
        let (true, Some(pv)) = (off, s.pv) else {
            self.samples.clear();
            return None;
        };
        self.samples.push_back((s.t, pv));
        while self.samples.len() > 1 && s.t - self.samples[1].0 >= self.window_s {
            self.samples.pop_front();
        }
        let &(t0, _) = self.samples.front()?;
        if s.t - t0 < self.window_s {
            return None;
        }
        // Rising throughout, not one noisy sample: the lowest PV in the
        // window must be near its start.
        let low = self
            .samples
            .iter()
            .map(|&(_, p)| p)
            .fold(f64::INFINITY, f64::min);
        let rise = pv - low;
        (rise >= self.rise_min && self.samples.front().is_some_and(|&(_, p0)| p0 - low < 1.0)).then(|| {
            format!(
                "PV rose {rise:.1} in {:.0} s with output at 0 %: the lamps may be stuck on. Cut the furnace's main power.",
                s.t - t0
            )
        })
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }
}

/// Why a running program must be stopped now, or None.
///
/// Deviation alarms (PV above SP) are not trips: on this furnace alarms 2–4
/// are upper-deviation alarms with value 0, which turn ON at every overshoot.
pub fn trip_reason(s: &Snapshot, alarms: Option<&[Alarm; 4]>, sp_limit: f64) -> Option<String> {
    if !s.run_state.is_controlling() {
        return None;
    }
    if s.input_error() {
        return Some("thermocouple input error".into());
    }
    if let Some(alarms) = alarms {
        for (i, alarm) in alarms.iter().enumerate() {
            if alarm.is_over_temperature() && s.alarm(i + 1) {
                return Some(format!(
                    "over-temperature alarm {} (PV above {:.1})",
                    i + 1,
                    alarm.value
                ));
            }
        }
    }
    match s.pv {
        Some(pv) if pv > sp_limit + OVERSHOOT_MARGIN => Some(format!(
            "PV {pv:.1} is more than {OVERSHOOT_MARGIN:.0} above the SP limit {sp_limit:.1}"
        )),
        _ => None,
    }
}

/// Detects "heating requested, temperature not rising": MV at least
/// `mv_min` %, SP at least `gap_min` above PV, and PV rising less than
/// `rise_min` over `window_s` seconds of program time.
#[derive(Debug, Clone)]
pub struct StallDetector {
    pub window_s: f64,
    pub mv_min: f64,
    pub gap_min: f64,
    pub rise_min: f64,
    samples: VecDeque<(f64, f64, f64)>,
}

impl Default for StallDetector {
    fn default() -> Self {
        Self {
            window_s: 60.0,
            mv_min: 30.0,
            gap_min: 5.0,
            rise_min: 2.0,
            samples: VecDeque::new(),
        }
    }
}

impl StallDetector {
    /// Feed one sample; returns a message while the stall condition holds.
    pub fn push(&mut self, s: &Snapshot) -> Option<String> {
        let heating = match (s.pv, s.sp, s.mv) {
            (Some(pv), Some(sp), Some(mv))
                if s.run_state.is_operating() && mv >= self.mv_min && sp - pv >= self.gap_min =>
            {
                Some((s.t, pv, mv))
            }
            _ => None,
        };
        let Some(sample) = heating else {
            self.samples.clear();
            return None;
        };
        self.samples.push_back(sample);
        while let Some(&(t0, _, _)) = self.samples.front() {
            // Keep exactly one sample at or before the window start.
            if self
                .samples
                .get(1)
                .is_some_and(|&(t1, _, _)| sample.0 - t1 >= self.window_s)
            {
                self.samples.pop_front();
            } else {
                let _ = t0;
                break;
            }
        }
        let &(t0, pv0, _) = self.samples.front()?;
        let span = sample.0 - t0;
        let rise = sample.1 - pv0;
        if span >= self.window_s && rise < self.rise_min {
            let mv_low = self
                .samples
                .iter()
                .map(|&(_, _, mv)| mv)
                .fold(f64::INFINITY, f64::min);
            Some(format!(
                "Heating not responding: MV ≥ {mv_low:.0} % for {span:.0} s but PV rose {rise:+.1}. Check the HEAT switch and lamp power."
            ))
        } else {
            None
        }
    }

    pub fn reset(&mut self) {
        self.samples.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e5ar::RunState;

    fn sample(t: f64, pv: f64, sp: f64, mv: f64, status: u32, state: RunState) -> Snapshot {
        Snapshot {
            t,
            pv: Some(pv),
            sp: Some(sp),
            mv: Some(mv),
            status,
            run_state: state,
            ..Snapshot::default()
        }
    }

    const ALARMS: [Alarm; 4] = [
        Alarm {
            kind: 8,
            value: 1000.0,
        },
        Alarm {
            kind: 2,
            value: 0.0,
        },
        Alarm {
            kind: 2,
            value: 0.0,
        },
        Alarm {
            kind: 2,
            value: 0.0,
        },
    ];

    #[test]
    fn only_over_temperature_alarms_trip() {
        let a2_to_4 = 0b1110 << 12;
        let s = sample(0.0, 81.0, 80.0, 10.0, a2_to_4, RunState::Running);
        assert_eq!(trip_reason(&s, Some(&ALARMS), 1000.0), None);
        let a1 = 1 << 12;
        let s = sample(0.0, 1001.0, 900.0, 10.0, a1, RunState::Running);
        assert!(
            trip_reason(&s, Some(&ALARMS), 1000.0)
                .unwrap()
                .contains("alarm 1")
        );
        // Never in Reset: there is nothing to stop.
        let s = sample(0.0, 1001.0, 900.0, 0.0, a1, RunState::Reset);
        assert_eq!(trip_reason(&s, Some(&ALARMS), 1000.0), None); // End keeps controlling at the last SP, so it is still protected.
        let s = sample(0.0, 1001.0, 800.0, 10.0, a1, RunState::End);
        assert!(
            trip_reason(&s, Some(&ALARMS), 1000.0)
                .unwrap()
                .contains("alarm 1")
        );
        let s = sample(
            0.0,
            0.0,
            800.0,
            10.0,
            crate::e5ar::ST_INPUT_ERROR,
            RunState::End,
        );
        assert!(
            trip_reason(&s, None, 1000.0)
                .unwrap()
                .contains("input error")
        );
    }

    #[test]
    fn input_error_and_limit_trip() {
        let s = sample(
            0.0,
            0.0,
            80.0,
            10.0,
            crate::e5ar::ST_INPUT_ERROR,
            RunState::Running,
        );
        assert!(
            trip_reason(&s, None, 1000.0)
                .unwrap()
                .contains("input error")
        );
        let s = sample(0.0, 125.0, 100.0, 10.0, 0, RunState::Running);
        assert!(trip_reason(&s, None, 100.0).unwrap().contains("SP limit"));
        let s = sample(0.0, 115.0, 100.0, 10.0, 0, RunState::Running);
        assert_eq!(trip_reason(&s, None, 100.0), None);
    }

    #[test]
    fn peak_guard_follows_the_program_sp() {
        let mut g = PeakGuard::default();
        let run = RunState::Running;
        // Ramp to 80 with overshoot 9: fine.
        for (i, (pv, sp)) in [(30.0, 80.0), (60.0, 80.0), (89.0, 80.0), (80.0, 80.0)]
            .iter()
            .enumerate()
        {
            assert!(g.push(&sample(i as f64, *pv, *sp, 10.0, 0, run)).is_none());
        }
        // Cooling segment: SP far below PV but under the peak.
        assert!(g.push(&sample(5.0, 79.0, 50.0, 0.0, 0, run)).is_none());
        // Runaway above 80 + 30 for two samples.
        assert!(g.push(&sample(6.0, 115.0, 50.0, 0.0, 0, run)).is_none());
        assert!(
            g.push(&sample(7.0, 118.0, 50.0, 0.0, 0, run))
                .unwrap()
                .contains("highest SP 80.0")
        );
        // Joining a running program while PV is above SP does not trip.
        let mut g = PeakGuard::default();
        assert!(g.push(&sample(0.0, 600.0, 400.0, 0.0, 0, run)).is_none());
        assert!(g.push(&sample(1.0, 598.0, 398.0, 0.0, 0, run)).is_none());
        assert!(g.push(&sample(2.0, 596.0, 396.0, 0.0, 0, run)).is_none());
    }

    #[test]
    fn runaway_needs_output_off_and_steady_rise() {
        let mut d = RunawayDetector::default();
        // Output 0 %, PV rising 0.1 °C/s for 60 s: runaway.
        let mut warn = None;
        for i in 0..=60 {
            warn = d.push(&sample(
                i as f64,
                40.0 + 0.1 * i as f64,
                20.0,
                0.0,
                0,
                RunState::Reset,
            ));
        }
        assert!(warn.unwrap().contains("main power"));
        // Normal cooling with output 0 %: nothing.
        let mut d = RunawayDetector::default();
        for i in 0..=120 {
            assert!(
                d.push(&sample(
                    i as f64,
                    80.0 - 0.05 * i as f64,
                    50.0,
                    0.0,
                    0,
                    RunState::Running
                ))
                .is_none()
            );
        }
        // Controller heating (MV > 0): not a runaway.
        let mut d = RunawayDetector::default();
        for i in 0..=120 {
            assert!(
                d.push(&sample(
                    i as f64,
                    40.0 + 0.2 * i as f64,
                    80.0,
                    30.0,
                    0,
                    RunState::Running
                ))
                .is_none()
            );
        }
        // Lag right after the output drops: PV peaks and falls, no warning.
        let mut d = RunawayDetector::default();
        for i in 0..=90 {
            let t = i as f64;
            let pv = if t < 10.0 {
                80.0 + 0.8 * t
            } else {
                88.0 - 0.1 * (t - 10.0)
            };
            assert!(
                d.push(&sample(t, pv, 80.0, 0.0, 0, RunState::Running))
                    .is_none(),
                "{i}"
            );
        }
    }

    #[test]
    fn stall_needs_a_full_window_without_rise() {
        let mut d = StallDetector::default();
        for i in 0..=60 {
            let warn = d.push(&sample(
                i as f64,
                48.0 + 0.01 * i as f64,
                80.0,
                50.0,
                0,
                RunState::Running,
            ));
            if i < 60 {
                assert!(warn.is_none(), "{i}");
            } else {
                assert!(warn.unwrap().contains("HEAT"));
            }
        }
        // A normal heat-up does not warn.
        let mut d = StallDetector::default();
        for i in 0..=120 {
            let pv = 48.0 + 0.3 * i as f64;
            assert!(
                d.push(&sample(i as f64, pv, pv + 10.0, 50.0, 0, RunState::Running))
                    .is_none()
            );
        }
        // Holding at temperature (PV close to SP) is not a stall.
        let mut d = StallDetector::default();
        for i in 0..=120 {
            assert!(
                d.push(&sample(i as f64, 450.0, 451.0, 45.0, 0, RunState::Running))
                    .is_none()
            );
        }
    }
}
