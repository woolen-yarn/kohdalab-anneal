//! Frame-level E5AR-T simulator for demos and tests. It answers the same
//! CompoWay/F commands the real controller does, with a simple thermal model.
//! Nothing here touches hardware.

use std::time::{Duration, Instant};

use crate::compoway::{self, ETX, STX};
use crate::e5ar::TimeUnit;
use crate::transport::{Link, LinkError};

const SEGMENTS: usize = 16;
const PROGRAMS: usize = 16;
const AMBIENT: f64 = 25.0;

#[derive(Clone, Default)]
struct Program {
    used: i32,
    head: [i32; 6],      // pid set, alarm set, wait hi, wait lo, repetitions, link
    segs: Vec<[i32; 4]>, // sp, rate, time, wait
}

pub struct SimLink {
    programs: Vec<Program>,
    prog_edit: i32,
    seg_edit: i32,
    selected: i32,
    comm_write: bool,
    reset: bool,
    hold: bool,
    end: bool,
    segment: usize,
    seg_elapsed: f64,
    seg_start_sp: f64,
    pv: f64,
    sp: f64,
    mv: f64,
    elapsed: f64,
    last: Instant,
    /// Simulated seconds per real second.
    pub speed: f64,
    /// Manual clock for tests; when set, `advance` drives time instead of Instant.
    manual_clock: bool,
    /// Alarm 1 (absolute upper limit) value, as configured on the MILA-5000.
    pub alarm1_limit: f64,
    /// Lamp power available (the furnace HEAT switch); off = no heating.
    pub lamp_power: bool,
}

impl Default for SimLink {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl SimLink {
    pub fn new(speed: f64) -> Self {
        let mut programs = vec![
            Program {
                used: 1,
                head: [0, 1, 0, 0, 0, 0],
                segs: vec![[0; 4]; SEGMENTS]
            };
            PROGRAMS
        ];
        // Program 1: a short demo anneal (mm.ss times, 0.1 degC units).
        let demo = [(3000, 500), (3000, 1000), (250, 1000)];
        programs[0].used = demo.len() as i32;
        for (i, (sp, time)) in demo.iter().enumerate() {
            programs[0].segs[i] = [*sp, 0, *time, 0];
        }
        Self {
            programs,
            prog_edit: 1,
            seg_edit: 0,
            selected: 1,
            comm_write: false,
            reset: true,
            hold: false,
            end: false,
            segment: 0,
            seg_elapsed: 0.0,
            seg_start_sp: AMBIENT,
            pv: AMBIENT,
            sp: AMBIENT,
            mv: 0.0,
            elapsed: 0.0,
            last: Instant::now(),
            speed,
            manual_clock: false,
            alarm1_limit: 1000.0,
            lamp_power: true,
        }
    }

    /// Use a manual clock (tests).
    pub fn manual() -> Self {
        Self {
            manual_clock: true,
            ..Self::new(1.0)
        }
    }

    pub fn advance(&mut self, dt: f64) {
        let prog = self.programs[(self.selected - 1) as usize].clone();
        if !self.reset && !self.end {
            self.elapsed += dt;
            if !self.hold {
                self.seg_elapsed += dt;
            }
            loop {
                let seg = prog.segs[self.segment];
                let target = seg[0] as f64 / 10.0;
                let duration = TimeUnit::MinutesSeconds.decode(seg[2]).unwrap_or(0.0);
                if self.seg_elapsed < duration {
                    let f = if duration > 0.0 {
                        self.seg_elapsed / duration
                    } else {
                        1.0
                    };
                    self.sp = self.seg_start_sp + (target - self.seg_start_sp) * f;
                    break;
                }
                self.sp = target;
                if self.segment + 1 >= prog.used as usize {
                    self.end = true;
                    break;
                }
                self.seg_elapsed -= duration;
                self.segment += 1;
                self.seg_start_sp = target;
            }
        }
        let controlling = !self.reset;
        self.mv = if controlling {
            ((self.sp - self.pv) * 2.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let heat = if self.lamp_power {
            self.mv / 100.0 * 1100.0
        } else {
            0.0
        };
        let target = AMBIENT + heat;
        let tau = if heat > 0.0 { 25.0 } else { 180.0 };
        self.pv += (target - self.pv)
            * (1.0 - (-dt / tau).exp()).min(1.0)
            * if controlling { 0.5 } else { 1.0 };
    }

    fn tick(&mut self) {
        if self.manual_clock {
            return;
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f64() * self.speed;
        self.last = now;
        let mut left = dt;
        while left > 0.0 {
            let step = left.min(0.5);
            self.advance(step);
            left -= step;
        }
    }

    fn status(&self) -> u32 {
        let mut s = 1u32 << 30; // heating output type
        if self.reset {
            s |= 1 << 24;
        }
        if self.comm_write {
            s |= 1 << 25;
        }
        if self.mv > 0.0 {
            s |= 1 << 8;
        }
        // As on the MILA-5000: alarm 1 absolute upper, alarms 2–4 upper deviation 0.
        if self.pv > self.alarm1_limit {
            s |= 1 << 12;
        }
        if self.pv > self.sp {
            s |= 0b111 << 13;
        }
        s
    }

    fn program_status(&self) -> u32 {
        let mut s = 0;
        if self.hold {
            s |= 1 << 16;
        }
        if self.end {
            s |= 1 << 22;
        }
        s
    }

    fn time_digits(seconds: f64) -> i32 {
        TimeUnit::MinutesSeconds
            .encode(seconds.floor().min(5999.0))
            .unwrap_or(0)
    }

    fn read_var(&self, area: u8, addr: u16) -> Result<i32, &'static str> {
        let p = &self.programs[(self.prog_edit - 1) as usize];
        let running_seg = self.programs[(self.selected - 1) as usize].segs[self.segment];
        let seg_total = TimeUnit::MinutesSeconds
            .decode(running_seg[2])
            .unwrap_or(0.0);
        Ok(match (area, addr) {
            (0xC0, 0x0000) | (0xC4, 0x0002) => (self.pv * 10.0).round() as i32,
            (0xC0, 0x0001) | (0xC4, 0x0006) => self.status() as i32,
            (0xC0, 0x0002) | (0xC1, 0x0003) | (0xC4, 0x0003) | (0xC6, 0x0001) => {
                (self.sp * 10.0).round() as i32
            }
            (0xC0, 0x0004) => (self.mv * 10.0).round() as i32,
            (0xC4, 0x0000) => 0x103,
            (0xC4, 0x0005) => 1,
            (0xC4, 0x0007) => self.program_status() as i32,
            (0xC6, 0x0008) => self.selected,
            (0xC6, 0x0009) => {
                if self.reset {
                    0
                } else {
                    self.segment as i32 + 1
                }
            }
            (0xC6, 0x000B) => {
                if self.reset {
                    0
                } else {
                    Self::time_digits(self.elapsed)
                }
            }
            (0xC6, 0x000C) => {
                if self.reset {
                    0
                } else {
                    Self::time_digits(self.seg_elapsed)
                }
            }
            (0xC6, 0x000D) => {
                if self.reset || self.end {
                    0
                } else {
                    Self::time_digits((seg_total - self.seg_elapsed).max(0.0))
                }
            }
            (0xCC, 0x0000) => 2,
            (0xCC, 0x0001) => 0,
            (0xCC, 0x000F) => 1,
            (0xCD, 0x0015) => 2,
            (0xCD, 0x0016) => 1,
            (0xCD, 0x0017) => 0,
            (0xCD, 0x0018) => 2,
            (0xCD, 0x0019) => 0, // SP start, as on the MILA-5000
            (0xD8, 0x0000) => self.prog_edit,
            (0xD8, 0x0001) => p.used,
            (0xD8, 0x0002) => self.seg_edit,
            (0xD8, a @ 0x0003..=0x0008) => p.head[(a - 3) as usize],
            (0xD8, a @ 0x0010..=0x0013) => {
                if self.seg_edit == 0 {
                    return Err("2203");
                }
                p.segs[(self.seg_edit - 1) as usize][(a - 0x10) as usize]
            }
            (0xCF, 0x0000) => 8,
            (0xCF, 0x0003 | 0x0006 | 0x0009) => 2,
            (0xCF, 0x0002 | 0x0005 | 0x0008 | 0x000B) => 2,
            (0xC1, 0x0004) => (self.alarm1_limit * 10.0).round() as i32,
            (0xC0..=0xD9, _) => 0,
            _ => return Err("1101"),
        })
    }

    fn write_var(&mut self, area: u8, addr: u16, v: i32) -> Result<(), &'static str> {
        if !self.comm_write {
            return Err("2203");
        }
        match (area, addr) {
            (0xC6, 0x0008) => {
                if !self.reset {
                    return Err("2203");
                }
                if !(1..=PROGRAMS as i32).contains(&v) {
                    return Err("1100");
                }
                self.selected = v;
            }
            (0xD8, 0x0000) => {
                if !(1..=PROGRAMS as i32).contains(&v) {
                    return Err("1100");
                }
                self.prog_edit = v;
                self.seg_edit = 0;
            }
            (0xD8, 0x0001) => {
                if !(1..=SEGMENTS as i32).contains(&v) {
                    return Err("1100");
                }
                self.programs[(self.prog_edit - 1) as usize].used = v;
            }
            (0xD8, 0x0002) => {
                let used = self.programs[(self.prog_edit - 1) as usize].used;
                if !(0..=used).contains(&v) {
                    return Err("1100");
                }
                self.seg_edit = v;
            }
            (0xD8, a @ 0x0003..=0x0008) => {
                self.programs[(self.prog_edit - 1) as usize].head[(a - 3) as usize] = v;
            }
            (0xD8, a @ 0x0010..=0x0013) => {
                if self.seg_edit == 0 {
                    return Err("2203");
                }
                if a == 0x0010 && !(-2000..=13000).contains(&v) {
                    return Err("1100");
                }
                if a == 0x0012 && TimeUnit::MinutesSeconds.decode(v).is_err() {
                    return Err("1100");
                }
                let p = (self.prog_edit - 1) as usize;
                let s = (self.seg_edit - 1) as usize;
                self.programs[p].segs[s][(a - 0x10) as usize] = v;
            }
            _ => return Err("3003"),
        }
        Ok(())
    }

    fn operation(&mut self, code: u8, info: u8) -> Result<(), &'static str> {
        if code != 0 && !self.comm_write {
            return Err("2203");
        }
        match (code, info) {
            (0x00, 0) => self.comm_write = false,
            (0x00, 1) => self.comm_write = true,
            (0x01, 0x00) => {
                if self.reset {
                    self.reset = false;
                    self.end = false;
                    self.hold = false;
                    self.segment = 0;
                    self.seg_elapsed = 0.0;
                    self.elapsed = 0.0;
                    // SP start (CD:0019 = 0, as on the MILA-5000): the SP
                    // jumps to the segment 1 SP.
                    let first = self.programs[(self.selected - 1) as usize].segs[0][0];
                    self.seg_start_sp = first as f64 / 10.0;
                }
            }
            (0x01, 0x01) => {
                self.reset = true;
                self.hold = false;
                self.end = false;
                self.sp = AMBIENT;
            }
            (0x12, h) => {
                if self.reset {
                    return Err("2203");
                }
                self.hold = h == 1;
            }
            (0x13, 0) => {
                if self.reset || self.end {
                    return Err("2203");
                }
                self.seg_elapsed = 1e9;
            }
            _ => return Err("1100"),
        }
        Ok(())
    }

    fn handle(&mut self, pdu: &str) -> (String, String) {
        let cmd = pdu.get(0..4).unwrap_or("");
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        let result: Result<String, &str> = (|| match cmd {
            "0101" => {
                let area = hex(&pdu[4..6]).ok_or("1100")? as u8;
                let addr = hex(&pdu[6..10]).ok_or("1100")? as u16;
                let count = hex(&pdu[12..16]).ok_or("1100")? as u16;
                if count == 0 || count > 25 {
                    return Err("1100");
                }
                let mut out = String::new();
                for i in 0..count {
                    out.push_str(&format!("{:08X}", self.read_var(area, addr + i)? as u32));
                }
                Ok(out)
            }
            "0102" => {
                let area = hex(&pdu[4..6]).ok_or("1100")? as u8;
                let addr = hex(&pdu[6..10]).ok_or("1100")? as u16;
                let count = hex(&pdu[12..16]).ok_or("1100")? as usize;
                let data = &pdu[16..];
                if data.len() != count * 8 {
                    return Err("1003");
                }
                for i in 0..count {
                    let v = hex(&data[i * 8..i * 8 + 8]).ok_or("1100")? as i32;
                    self.write_var(area, addr + i as u16, v)?;
                }
                Ok(String::new())
            }
            "0503" => Ok("E5AR-T    00D9".into()),
            "0601" => Ok(if self.reset {
                "AA00".into()
            } else {
                "A800".into()
            }),
            "3005" => {
                let code = hex(&pdu[4..6]).ok_or("1100")? as u8;
                let info = hex(&pdu[6..8]).ok_or("1100")? as u8;
                self.operation(code, info)?;
                Ok(String::new())
            }
            _ => Err("0401"),
        })();
        match result {
            Ok(data) => ("0000".into(), data),
            Err(code) => (code.into(), String::new()),
        }
    }
}

impl Link for SimLink {
    fn transact(&mut self, request: &[u8], _timeout: Duration) -> Result<Vec<u8>, LinkError> {
        self.tick();
        if request.len() < 9 || request[0] != STX {
            return Err(LinkError::Timeout);
        }
        let len = compoway::complete_len(request).ok_or(LinkError::Timeout)?;
        let body = std::str::from_utf8(&request[1..len - 2]).map_err(|_| LinkError::Timeout)?;
        let node = &body[0..2];
        let pdu = &body[5..];
        let (code, data) = self.handle(pdu);
        let mut out = vec![STX];
        out.extend_from_slice(
            format!("{node}0000{}{code}{data}", &pdu[..4.min(pdu.len())]).as_bytes(),
        );
        out.push(ETX);
        out.push(compoway::bcc(&out[1..]));
        Ok(out)
    }

    fn describe(&self) -> String {
        format!("Simulation · E5AR-T model ({}×)", self.speed)
    }

    fn is_simulated(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Client;
    use crate::e5ar::{self, Recipe, RunCommand, SafetyLimits, Segment};

    fn client() -> Client {
        Client::new(Box::new(SimLink::manual()), 1)
    }

    #[test]
    fn info_and_program_roundtrip() {
        let mut c = client();
        let info = e5ar::read_info(&mut c).unwrap();
        assert_eq!(info.model, "E5AR-T    00D9");
        assert_eq!(info.segments_per_program, 16);
        assert_eq!(info.time_unit, TimeUnit::MinutesSeconds);
        let demo = e5ar::read_program(&mut c, &info, 1, &mut |_, _, _| {}).unwrap();
        assert_eq!(demo.segments.len(), 3);
        assert_eq!(demo.segments[0].sp, 300.0);
        assert_eq!(demo.segments[0].time_s, 300.0);

        let recipe = Recipe {
            name: "test".into(),
            segments: vec![
                Segment {
                    sp: 450.5,
                    time_s: 630.0,
                    rate: None,
                    wait: false,
                },
                Segment {
                    sp: 450.5,
                    time_s: 5999.0,
                    rate: None,
                    wait: true,
                },
                Segment {
                    sp: 30.0,
                    time_s: 1200.0,
                    rate: None,
                    wait: false,
                },
            ],
            repetitions: 2,
            link: 0,
            ..Recipe::default()
        };
        let back = e5ar::write_program(
            &mut c,
            &info,
            5,
            &recipe,
            &SafetyLimits::default(),
            &mut |_, _, _| {},
        )
        .unwrap();
        assert!(e5ar::same_program(&back, &recipe, &info));
        // Comms writing was restored to OFF.
        assert_eq!(
            c.read_one(e5ar::STATUS).unwrap() as u32 & e5ar::ST_COMM_WRITE,
            0
        );
    }

    #[test]
    fn write_refused_while_running_and_over_limit() {
        let mut c = client();
        let info = e5ar::read_info(&mut c).unwrap();
        let hot = Recipe {
            segments: vec![Segment {
                sp: 1500.0,
                time_s: 60.0,
                rate: None,
                wait: false,
            }],
            ..Recipe::default()
        };
        assert!(
            e5ar::write_program(
                &mut c,
                &info,
                2,
                &hot,
                &SafetyLimits::default(),
                &mut |_, _, _| {}
            )
            .is_err()
        );
        e5ar::run_command(&mut c, RunCommand::Run).unwrap();
        let ok = Recipe::default();
        let err = e5ar::write_program(
            &mut c,
            &info,
            2,
            &ok,
            &SafetyLimits::default(),
            &mut |_, _, _| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("Reset"));
        e5ar::run_command(&mut c, RunCommand::Reset).unwrap();
    }

    /// A controller left with communications writing ON (interrupted session)
    /// must not lock out a fresh client.
    #[test]
    fn comm_write_left_on_does_not_lock_out() {
        let mut link = SimLink::manual();
        link.comm_write = true;
        let mut c = Client::new(Box::new(link), 1);
        assert!(!c.write_unlocked());
        let info = e5ar::read_info(&mut c).unwrap();
        let demo = e5ar::read_program(&mut c, &info, 1, &mut |_, _, _| {}).unwrap();
        assert_eq!(demo.segments.len(), 3);
        e5ar::write_program(
            &mut c,
            &info,
            2,
            &demo,
            &SafetyLimits::default(),
            &mut |_, _, _| {},
        )
        .unwrap();
        e5ar::select_program(&mut c, &info, 2).unwrap();
        e5ar::run_command(&mut c, RunCommand::Run).unwrap();
        e5ar::run_command(&mut c, RunCommand::Reset).unwrap();
    }

    #[test]
    fn read_stops_when_aborted() {
        use std::sync::atomic::AtomicBool;
        let mut c = client();
        let info = e5ar::read_info(&mut c).unwrap();
        let abort = AtomicBool::new(true);
        let err = e5ar::read_program_cancellable(&mut c, &info, 1, &mut |_, _, _| {}, &abort)
            .unwrap_err();
        assert!(err.to_string().contains(e5ar::READ_ABORTED));
        // Writing was switched back off, and Reset still goes through.
        e5ar::run_command(&mut c, RunCommand::Reset).unwrap();
        let status = c.read_one(e5ar::STATUS).unwrap() as u32;
        assert_eq!(status & e5ar::ST_COMM_WRITE, 0);
    }

    #[test]
    fn wait_band_is_validated() {
        let mut c = client();
        let info = e5ar::read_info(&mut c).unwrap();
        let limits = SafetyLimits::default();
        let mut recipe = Recipe::default();
        assert!(recipe.validate(&info, &limits).is_empty());
        for (high, low) in [(-1.0, 0.0), (0.0, 5000.0), (2.25, 0.0), (f64::NAN, 0.0)] {
            recipe.wait_band_high = high;
            recipe.wait_band_low = low;
            let issues = recipe.validate(&info, &limits);
            assert!(
                issues
                    .iter()
                    .any(|i| i.segment.is_none() && i.message.contains("wait band")),
                "{high} {low}: {issues:?}"
            );
        }
        recipe.wait_band_high = 5.0;
        recipe.wait_band_low = 2.5;
        assert!(recipe.validate(&info, &limits).is_empty());
    }

    /// Alarm settings read like the hardware's, and an over-temperature alarm
    /// during Run is a trip while deviation alarms are not.
    #[test]
    fn alarms_and_trip_on_hardware_like_settings() {
        use crate::monitor;
        use crate::safety;
        let mut link = SimLink::manual();
        link.alarm1_limit = 60.0;
        link.comm_write = true;
        link.operation(1, 0).unwrap(); // Run
        link.comm_write = false;
        link.advance(1.0);
        let mut c = Client::new(Box::new(link), 1);
        let info = e5ar::read_info(&mut c).unwrap();
        let alarms = e5ar::read_alarms(&mut c, &info).unwrap();
        assert_eq!(alarms[0].kind, 8);
        assert_eq!(alarms[0].value, 60.0);
        assert!(alarms[0].is_over_temperature());
        assert!(
            alarms[1..]
                .iter()
                .all(|a| a.kind == 2 && !a.is_over_temperature())
        );
        // Below the limit: running, no trip.
        let s = monitor::poll(&mut c, &info, 1.0, String::new()).unwrap();
        assert!(s.run_state.is_operating());
        assert_eq!(safety::trip_reason(&s, Some(&alarms), 1000.0), None);

        let mut hot = SimLink::manual();
        hot.alarm1_limit = 60.0;
        hot.comm_write = true;
        hot.operation(1, 0).unwrap();
        hot.comm_write = false;
        hot.pv = 70.0;
        let mut c = Client::new(Box::new(hot), 1);
        let s = monitor::poll(&mut c, &info, 2.0, String::new()).unwrap();
        assert!(s.alarm(1));
        let reason = safety::trip_reason(&s, Some(&alarms), 1000.0).unwrap();
        assert!(reason.contains("over-temperature alarm 1"), "{reason}");
    }

    #[test]
    fn program_runs_to_end() {
        let mut link = SimLink::manual();
        link.comm_write = true;
        link.operation(1, 0).unwrap();
        for _ in 0..(2000 * 2) {
            link.advance(0.5);
        }
        assert!(link.end);
        assert!((link.sp - 25.0).abs() < 1e-9);
    }
}
