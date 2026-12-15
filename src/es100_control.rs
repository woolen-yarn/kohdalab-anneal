//! ES100 front port. The worker owns the port for one session.
use crate::e5ar::{
    self, ControllerInfo, Recipe, RunCommand, RunState, SafetyLimits, Segment, TimeUnit,
};
use crate::es100::{self, Query};
use crate::monitor::{Es100Diagnostics, Snapshot};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
struct Step {
    pub target: f64,
    pub seconds: u32,
}

#[derive(Clone, Debug)]
struct Sample {
    held: bool,
    waiting: bool,
    manual: bool,
    remote: bool,
    remaining: Option<f64>,
    elapsed: Option<f64>,
    pub pv: f64,
    pub sp: f64,
    pub mv: f64,
    pub running: bool,
    pub program: u8,
    pub step: u8,
}

fn decode(bytes: &[u8], command: &str) -> Result<String, String> {
    if !bytes.is_ascii() || !bytes.starts_with(b"@00FB") || !bytes.ends_with(b"*\r") {
        return Err("Invalid ES100 frame or unit".into());
    }
    let r = es100::parse(bytes)?;
    if r.end_code != "00" || r.response_code != "0000" || r.command != command {
        return Err(format!(
            "ES100 {command}: end {}, command {}, response {}",
            r.end_code, r.command, r.response_code
        ));
    }
    Ok(r.data)
}

fn directory(data: &str) -> Result<Vec<(u8, u8)>, String> {
    if data.len() != 202 || !data.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid ES100 program directory".into());
    }
    let mut entries = vec![];
    let mut used = 0;
    for i in 0..99 {
        let n = u8::from_str_radix(&data[4 + i * 2..6 + i * 2], 16).unwrap();
        if n > 100 {
            return Err("Invalid step count".into());
        }
        if n > 0 {
            entries.push((i as u8 + 1, n));
            used += n as usize;
        }
    }
    if used + usize::from_str_radix(&data[..4], 16).unwrap() != 400 {
        return Err("Invalid program capacity".into());
    }
    Ok(entries)
}

fn number(s: &str) -> Result<f64, String> {
    if !s.is_ascii() || !s.as_bytes().iter().skip(1).all(u8::is_ascii_digit) {
        return Err(format!("Invalid ES100 number: {s}"));
    }
    es100::numeric(s).ok_or_else(|| format!("Invalid ES100 number: {s}"))
}

fn step(data: &str, address: &str) -> Result<Step, String> {
    let fields = data
        .strip_prefix(address)
        .filter(|s| s.len() == 16 && s.is_ascii())
        .ok_or("Wrong ES100 step address or length")?;
    let target = number(&fields[..8])?;
    // On this MILA-3000 the last three digits encode SS0, not decimal minutes.
    let time = &fields[8..];
    if !time.bytes().all(|b| b.is_ascii_digit()) || !time.ends_with('0') {
        return Err(format!("Invalid step time: {time}"));
    }
    let t = time.parse::<u32>().unwrap() / 10;
    if t % 100 >= 60 || t > 9959 {
        return Err(format!("Invalid mm:ss value: {time}"));
    }
    Ok(Step {
        target,
        seconds: t / 100 * 60 + t % 100,
    })
}

fn sample(m: &str, s: &str, p: &str) -> Result<Sample, String> {
    if m.len() != 24
        || s.len() != 20
        || p.len() != 96
        || !m.is_ascii()
        || !s.bytes().all(|b| b.is_ascii_hexdigit())
        || !p.is_ascii()
    {
        return Err("Invalid ES100 monitor response".into());
    }
    let index = |v: &str| -> Result<u8, String> {
        let n = number(v)?;
        if n.fract() != 0. || !(0.0..=99.0).contains(&n) {
            return Err("Invalid program or step".into());
        }
        Ok(n as u8)
    };
    let program = index(&p[..8])?;
    if u8::from_str_radix(&s[10..12], 16).ok() != Some(program) {
        return Err("Program changed during poll".into());
    }
    Ok(Sample {
        held: &s[2..4] == "01",
        manual: &s[4..6] == "01",
        remote: &s[8..10] == "01",
        waiting: &s[16..18] != "00",
        remaining: live_time(&p[32..40]),
        elapsed: live_time(&p[40..48]),
        sp: number(&m[..8])?,
        pv: number(&m[8..16])?,
        mv: number(&m[16..])?,
        running: match &s[..2] {
            "00" => false,
            "01" => true,
            _ => return Err("Unknown control state".into()),
        },
        program,
        step: index(&p[8..16])?,
    })
}

struct Reader(Box<dyn serialport::SerialPort>, Arc<AtomicBool>);

impl Reader {
    fn open(name: &str, stop: Arc<AtomicBool>) -> Result<Self, String> {
        let mut p = serialport::new(name, 9600)
            .data_bits(serialport::DataBits::Eight)
            .parity(serialport::Parity::Even)
            .stop_bits(serialport::StopBits::Two)
            .flow_control(serialport::FlowControl::None)
            .timeout(Duration::from_millis(100))
            .open()
            .map_err(|e| format!("{name}: {e}"))?;
        p.write_request_to_send(false)
            .and_then(|_| p.write_data_terminal_ready(false))
            .map_err(|e| e.to_string())?;
        p.clear(serialport::ClearBuffer::Input)
            .map_err(|e| e.to_string())?;
        Ok(Self(p, stop))
    }
}
impl Link for Reader {
    fn request(&mut self, cmd: &str) -> Result<String, String> {
        if self.1.load(Ordering::SeqCst) && cmd != "3005080000" {
            return Err("Interrupted by Stop".into());
        }
        let body = format!("@00FB0{cmd}");
        let frame = format!("{body}{}*\r", es100::fcs(&body));
        self.0
            .write_all(frame.as_bytes())
            .map_err(|e| e.to_string())?;
        self.0.flush().map_err(|e| e.to_string())?;
        let start = Instant::now();
        let mut reply = Vec::new();
        let mut buf = [0; 256];
        while start.elapsed() < Duration::from_secs(2) && reply.len() < 512 {
            match self.0.read(&mut buf) {
                Ok(n) => {
                    reply.extend_from_slice(&buf[..n]);
                    if reply.contains(&b'\r') {
                        return decode(&reply, &cmd[..4]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => (),
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("Incomplete ES100 reply. Check the port and cable.".into())
    }
}
trait Link: Send {
    fn request(&mut self, cmd: &str) -> Result<String, String>;
    fn live(&mut self) -> Result<Sample, String> {
        sample(
            &self.request(&Query::Monitor.command())?,
            &self.request(&Query::Status.command())?,
            &self.request(&Query::Program.command())?,
        )
    }
}

// H072, variable areas 40 and 42. Each element occupies two hex digits.
fn codes<const N: usize>(data: &str) -> Option<[u8; N]> {
    if data.len() != N * 2 || !data.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(std::array::from_fn(|i| {
        u8::from_str_radix(&data[2 * i..2 * i + 2], 16).unwrap()
    }))
}
fn bits<const N: usize>(data: &str) -> Option<[bool; N]> {
    let raw = codes::<N>(data)?;
    raw.iter().all(|v| *v <= 1).then(|| raw.map(|v| v == 1))
}
fn diagnostics(link: &mut dyn Link) -> Es100Diagnostics {
    let mut d = Es100Diagnostics::default();
    // After a transport error, don't stack additional timeouts before the next PV poll.
    let Ok(raw) = link.request("010140005B000004") else {
        return d;
    };
    if let Some([waiting, wait, heater, count]) = bits(&raw) {
        d.wait = Some(waiting);
        d.wait_alarm = Some(wait);
        d.heater_burnout = Some(heater);
        d.count_alarm = Some(count);
    }
    let Ok(events) = link.request("010140001500000A") else {
        return d;
    };
    d.events = bits(&events);
    d.error_groups = link
        .request("0101420000000010")
        .ok()
        .and_then(|s| codes(&s));
    d
}

fn validate(steps: &[Step], limit: f64) -> Result<(), String> {
    if steps.is_empty()
        || steps.len() > 100
        || !limit.is_finite()
        || !(0.0..=1000.0).contains(&limit)
    {
        return Err("Invalid program length or SP limit".into());
    }
    for (i, s) in steps.iter().enumerate() {
        if !(0.0..=limit).contains(&s.target)
            || (s.target * 1000.).round() / 1000. != s.target
            || s.seconds > 5999
        {
            return Err(format!("Step {i}: use 0–{limit} °C and 00:00–99:59"));
        }
    }
    Ok(())
}

fn address(n: u8, i: usize) -> String {
    format!("{n:02X}{i:02X}00000002")
}

fn read_step(link: &mut (impl Link + ?Sized), n: u8, i: usize) -> Result<Step, String> {
    let a = address(n, i);
    step(&link.request(&format!("3001{a}"))?, &a)
}

fn verify(link: &mut (impl Link + ?Sized), n: u8, expected: &[Step]) -> Result<(), String> {
    let entries = directory(&link.request("300400")?)?;
    if expected.is_empty() {
        if entries.iter().any(|&(id, _)| id == n) {
            return Err("Program is already occupied".into());
        }
        return Ok(());
    }
    if !entries.contains(&(n, expected.len() as u8)) {
        return Err("Program length changed. Reload it.".into());
    }
    for (i, s) in expected.iter().enumerate() {
        if read_step(link, n, i)? != *s {
            return Err(format!("Program {n} step {i} differs. Reload and review."));
        }
    }
    Ok(())
}

fn status(link: &mut (impl Link + ?Sized)) -> Result<String, String> {
    let s = link.request(&Query::Status.command())?;
    if s.len() != 20 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid controller status".into());
    }
    Ok(s)
}

// H072 §1-4: Reset, automatic control, local SP, no AT, no external control.
fn ready(link: &mut (impl Link + ?Sized)) -> Result<String, String> {
    let s = status(link)?;
    if &s[..8] != "00000000"
        || !matches!(&s[8..10], "00" | "01")
        || &s[12..14] != "00"
        || &s[16..18] != "00"
    {
        return Err("Requires Reset, automatic control, local SP and no tuning or wait".into());
    }
    Ok(s)
}
fn ack(link: &mut (impl Link + ?Sized), cmd: &str) -> Result<(), String> {
    if !link.request(cmd)?.is_empty() {
        return Err("Unexpected acknowledgement data".into());
    }
    Ok(())
}

fn restore_local(link: &mut (impl Link + ?Sized)) -> Result<(), String> {
    if &ready(link)?[8..10] == "01" {
        ack(link, "3005050000")?;
    }
    if &status(link)?[8..10] != "00" {
        return Err("Local mode not confirmed".into());
    }
    Ok(())
}

fn save(
    link: &mut (impl Link + ?Sized),
    n: u8,
    original: &[Step],
    edited: &[Step],
    limit: f64,
) -> Result<(), String> {
    validate(edited, limit)?;
    if !(1..=99).contains(&n) || (!original.is_empty() && original.len() != edited.len()) {
        return Err("Invalid edit".into());
    }
    ready(link)?;
    if original.is_empty() {
        let used: usize = directory(&link.request("300400")?)?
            .iter()
            .map(|&(_, k)| k as usize)
            .sum();
        if used + edited.len() > 400 {
            return Err("Insufficient free steps".into());
        }
    }
    verify(link, n, original)?;
    if original == edited {
        return Ok(());
    }
    let local = &ready(link)?[8..10] == "00";
    let result = (|| {
        if local {
            ack(link, "3005040000")?;
        }
        for (i, s) in edited.iter().enumerate() {
            if original.get(i) == Some(s) {
                continue;
            }
            let t = (s.seconds / 60 * 100 + s.seconds % 60) * 10;
            let sp = (s.target * 1000.).round() as u32;
            if &ready(link)?[8..10] != "01" {
                return Err("Remote mode not confirmed".into());
            }
            let cmd = format!("3002{}{:08}{:08}", address(n, i), sp, t);
            // A lost acknowledgement can still mean the write reached the furnace.
            let sent = ack(link, &cmd);
            let back = read_step(link, n, i);
            sent?;
            if back? != *s {
                return Err(format!("Step {i} readback mismatch"));
            }
        }
        verify(link, n, edited)?;
        ready(link)?;
        Ok(())
    })();
    if local && let Err(e) = restore_local(link) {
        return Err(format!(
            "{} Check setting mode at the panel: {e}",
            result.err().unwrap_or_default()
        ));
    }
    result
}

fn reset(link: &mut (impl Link + ?Sized)) -> Result<(), String> {
    let reply = ack(link, "3005080000");
    let s = status(link)?;
    if !s.starts_with("00") {
        reply?;
        return Err("Reset not confirmed".into());
    }
    Ok(())
}

fn run(link: &mut (impl Link + ?Sized), n: u8, saved: &[Step], limit: f64) -> Result<(), String> {
    validate(saved, limit)?;
    if !(1..=99).contains(&n) || saved.iter().all(|s| s.seconds == 0) {
        return Err("Invalid program or zero duration".into());
    }
    ready(link)?;
    verify(link, n, saved)?;
    // Refuse hidden transitions, repeats and end behavior outside the preview.
    let a = format!("{n:02X}FF00000005");
    let metadata = link.request(&format!("3001{a}"))?;
    let m = metadata
        .strip_prefix(&a)
        .filter(|v| v.len() == 40 && v.is_ascii())
        .ok_or("Invalid program settings")?;
    let end = number(&m[16..24])?;
    if &m[..16] != "0000000000000000"
        || (end != 99. && end != (saved.len() - 1) as f64)
        || &m[24..] != "0000000000000000"
    {
        return Err("Check PV start, end condition, end step, repeat or link on the panel".into());
    }
    let before = link.live()?;
    if before.running || before.mv != 0. || !(0.0..=limit).contains(&before.pv) {
        return Err("Check PV, output and Reset before Run".into());
    }
    let id = format!("{n:02X}");
    if ready(link)?[10..12] != id {
        ack(link, &format!("30053700{id}"))?;
    }
    if ready(link)?[10..12] != id {
        return Err("Selected program not confirmed".into());
    }
    let started = ack(link, &format!("30050700{id}")).and_then(|_| status(link));
    match started {
        Ok(s) if &s[..2] == "01" && s[10..12] == id => Ok(()),
        other => {
            let reason = other
                .err()
                .unwrap_or_else(|| "Wrong run state or program".into());
            let outcome = match reset(link) {
                Ok(()) => "Reset confirmed".to_string(),
                Err(e) => format!("Reset unconfirmed: {e}. Stop at the panel!"),
            };
            Err(format!("Run unconfirmed: {reason}. {outcome}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_panel_readings() {
        let m = decode(b"@00FB000101000000020000000211590000000048*\r", "0101").unwrap();
        let s = decode(b"@00FB000601000000000000000E0001000136*\r", "0601").unwrap();
        let p=decode(b"@00FB000101000000014000000000000000100000000000000000000000000000014000000000000006009900000000000000000000000043*\r","0101").unwrap();
        let v = sample(&m, &s, &p).unwrap();
        assert_eq!((v.program, v.step, v.running), (14, 0, false));
        assert_eq!((v.sp, v.pv, v.mv), (20., 21.159, 0.));
        assert!(sample(&p, &s, &m).is_err());
    }

    #[test]
    fn captured_alarm_blocks_and_partial_reads() {
        struct Replay(Vec<(&'static str, &'static [u8])>);
        impl Link for Replay {
            fn request(&mut self, c: &str) -> Result<String, String> {
                let (cmd, frame) = self.0.remove(0);
                assert_eq!(cmd, c);
                decode(frame, "0101")
            }
        }
        let frames: Vec<(&str, &[u8])> = vec![
            ("010140005B000004", b"@00FB00010100000000000145*\r"),
            (
                "010140001500000A",
                b"@00FB00010100000101000000000000000044*\r",
            ),
            (
                "0101420000000010",
                b"@00FB0001010000000000000000000000000000000008004C*\r",
            ),
        ];
        let d = diagnostics(&mut Replay(frames.clone()));
        assert_eq!(d.flags(), [Some(false), Some(false), Some(true)]);
        assert_eq!(d.events_text(), "1+2");
        assert_eq!(d.errors_text(), "G14 0x08");
        let mut bad = frames;
        bad[1].1 = b"@00FB00010100000101000000000000000045*\r";
        let partial = diagnostics(&mut Replay(bad));
        assert_eq!(partial.count_alarm, Some(true));
        assert!(partial.events.is_none() && partial.error_groups.is_none());
        assert_eq!(bits::<4>("00000201"), None);
        assert_eq!(bits::<4>("000000"), None);
        assert_eq!(bits::<4>("00010100"), Some([false, true, true, false]));
    }

    #[test]
    fn pattern_24_times() {
        let frames = [
            "@00FB003001000018000000000200020000000002004D*\r",
            "@00FB003001000018010000000200020000000000004E*\r",
            "@00FB003001000018020000000200450000000005004B*\r",
            "@00FB003001000018030000000200450000000100004E*\r",
            "@00FB0030010000180400000002000200000000020049*\r",
        ];
        let mut total = 0;
        for (i, f) in frames.iter().enumerate() {
            let data = decode(f.as_bytes(), "3001").unwrap();
            let row = step(&data, &format!("18{i:02X}00000002")).unwrap();
            assert_eq!(row.target, [20., 20., 450., 450., 20.][i]);
            assert_eq!(row.seconds, [20, 0, 50, 600, 20][i]);
            total += row.seconds;
            assert!(step(&data, "240000000002").is_err());
        }
        assert_eq!(total, 690);
        assert!(step("0002000000000600", "").is_err());
        assert!(decode(frames[0].as_bytes(), "3004").is_err());
        assert!(decode(b"@00FB0030010000180400000002000200000000020059*\r", "3001").is_err());
    }

    #[test]
    fn directory_uses_one_based_programs_and_hex_counts() {
        let data = format!("017F0A{}07", "00".repeat(97));
        assert!(directory(&data.replace("017F", "0180")).is_err());
        assert_eq!(directory(&data).unwrap(), vec![(1, 10), (99, 7)]);
        assert!(directory(&data[2..]).is_err());
        assert!(directory(&data.replace("0A", "65")).is_err());
    }
}

pub fn info() -> ControllerInfo {
    ControllerInfo {
        model: "ES100P".into(),
        version: 0,
        input_type: 2,
        fahrenheit: false,
        decimals: 1,
        segments_per_program: 100,
        program_count: 99,
        time_unit: TimeUnit::MinutesSeconds,
        rate_mode: false,
        ramp_time_unit: 0,
        pv_start: e5ar::PvStart::Sp,
    }
}

// C9 elapsed fields may contain tenths. Never apply decimal-minute arithmetic.
fn live_time(raw: &str) -> Option<f64> {
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    TimeUnit::MinutesSecondsTenths
        .decode(raw.parse().ok()?)
        .ok()
}

fn recipe(steps: &[Step]) -> Recipe {
    Recipe {
        segments: steps
            .iter()
            .map(|s| Segment {
                sp: s.target,
                time_s: s.seconds as f64,
                rate: None,
                wait: false,
            })
            .collect(),
        ..Recipe::default()
    }
}

pub fn check_recipe(r: &Recipe, limits: &SafetyLimits) -> Result<(), String> {
    if let Some(issue) = r.validate(&info(), limits).first() {
        return Err(issue.to_string());
    }
    if r.segments
        .iter()
        .any(|s| !s.time_s.is_finite() || s.time_s.fract() != 0.)
    {
        return Err("Use whole seconds for ES100 steps".into());
    }
    if r.pid_set != 0
        || r.alarm_set != 1
        || r.wait_band_high != 0.
        || r.wait_band_low != 0.
        || r.repetitions != 0
        || r.link != 0
        || r.segments.iter().any(|s| s.wait || s.rate.is_some())
    {
        return Err("ES100 edits support target and duration only. Check program options.".into());
    }
    Ok(())
}

pub(crate) struct Controller {
    link: Box<dyn Link>,
    pub programs: Vec<(u8, u8)>,
    pub selected: u8,
    saved: Option<(u8, Vec<Step>)>,
    simulated: bool,
}

impl Controller {
    pub fn open(
        port: &str,
        simulation: Option<f64>,
        abort: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let mut link: Box<dyn Link> = if let Some(speed) = simulation {
            Box::new(sim::Simulator::new(speed))
        } else {
            if port.is_empty() {
                return Err("Select the MILA-3000 serial port".into());
            }
            Box::new(Reader::open(port, abort)?)
        };
        let selected = link.live()?.program;
        let programs = directory(&link.request("300400")?)?;
        Ok(Self {
            link,
            programs,
            selected,
            saved: None,
            simulated: simulation.is_some(),
        })
    }

    pub(crate) fn diagnostics(&mut self) -> Es100Diagnostics {
        diagnostics(&mut *self.link)
    }

    pub fn poll(&mut self, t: f64, timestamp: String) -> Result<Snapshot, String> {
        let s = self.link.live()?;
        let run_state = if s.manual {
            RunState::Manual
        } else if !s.running {
            RunState::Reset
        } else if s.held {
            RunState::Hold
        } else if s.waiting {
            RunState::Wait
        } else {
            RunState::Running
        };
        let mut status = 0;
        if !s.running {
            status |= e5ar::ST_RESET
        }
        if s.remote {
            status |= e5ar::ST_COMM_WRITE
        }
        if s.manual {
            status |= e5ar::ST_MANUAL
        }
        if s.mv > 0. {
            status |= e5ar::ST_OUTPUT_HEAT
        }
        if !(-200.0..=1372.).contains(&s.pv) {
            status |= e5ar::ST_INPUT_ERROR
        }
        Ok(Snapshot {
            t,
            timestamp,
            program: Some(s.program.into()),
            segment: Some(i32::from(s.step) + 1),
            sp: Some(s.sp),
            pv: (status & e5ar::ST_INPUT_ERROR == 0).then_some(s.pv),
            mv: Some(s.mv),
            run_state,
            status,
            program_status: if s.held {
                e5ar::PS_HOLD
            } else if s.waiting {
                e5ar::PS_WAIT
            } else {
                0
            },
            segment_remaining_s: s.remaining,
            program_elapsed_s: s.elapsed,
            simulated: self.simulated,
            es100: true,
            diagnostics: Default::default(),
        })
    }

    pub fn read(
        &mut self,
        n: u8,
        progress: e5ar::Progress<'_>,
        abort: &AtomicBool,
    ) -> Result<Recipe, String> {
        if !status(&mut *self.link)?.starts_with("00") {
            return Err("Load after Reset to keep monitoring the active program".into());
        }
        self.saved = None;
        let entries = directory(&self.link.request("300400")?)?;
        let &(_, count) = entries
            .iter()
            .find(|&&(k, _)| k == n)
            .ok_or("Empty program. Choose a stored program.")?;
        let mut steps = vec![];
        for i in 0..count as usize {
            if abort.load(Ordering::SeqCst) {
                return Err(e5ar::READ_ABORTED.into());
            }
            progress(i, count as usize, &format!("Reading step {i}"));
            steps.push(read_step(&mut *self.link, n, i)?);
        }
        let r = recipe(&steps);
        self.saved = Some((n, steps));
        Ok(r)
    }

    pub fn write(
        &mut self,
        n: u8,
        r: &Recipe,
        create: bool,
        limits: &SafetyLimits,
        progress: e5ar::Progress<'_>,
        abort: &AtomicBool,
    ) -> Result<Recipe, String> {
        check_recipe(r, limits)?;
        let edited: Vec<_> = r
            .segments
            .iter()
            .map(|s| Step {
                target: s.sp,
                seconds: s.time_s.round() as u32,
            })
            .collect();
        let original = if create {
            if self.programs.iter().any(|&(id, _)| id == n) {
                return Err("Choose an empty program".into());
            }
            Vec::new()
        } else {
            match &self.saved {
                Some((id, v)) if *id == n => v.clone(),
                _ => {
                    self.read(n, progress, abort)?;
                    self.saved.as_ref().unwrap().1.clone()
                }
            }
        };
        if !create && original.len() != edited.len() {
            return Err(format!(
                "Program {n} contains {} steps. Choose a matching slot to preserve PID and event settings.",
                original.len()
            ));
        }
        if !self.simulated && !create {
            let root = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .ok_or("Missing home folder for backup")?;
            let dir = std::path::PathBuf::from(root).join(".kohdalab/anneal/backups");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let path = dir.join(format!(
                "mila3000-{n}-{}.anneal.json",
                time::OffsetDateTime::now_utc().unix_timestamp_nanos()
            ));
            crate::recipe_file::save(&path, &recipe(&original), "°C")?;
        }
        self.saved = None;
        progress(0, 1, "Saving and verifying ES100 steps");
        save(&mut *self.link, n, &original, &edited, limits.max_sp).map_err(|e| {
            format!(
                "{e}. Check setting mode and reload before continuing. Partial writes are possible."
            )
        })?;
        self.programs.retain(|&(id, _)| id != n);
        self.programs.push((n, edited.len() as u8));
        self.programs.sort_unstable();
        self.saved = Some((n, edited));
        Ok(r.clone())
    }

    pub fn select(&mut self, n: u8) -> Result<(), String> {
        if !self.programs.iter().any(|&(id, _)| id == n) {
            return Err("Choose a stored program".into());
        }
        let link = &mut *self.link;
        ready(link)?;
        ack(link, &format!("300537{n:04X}"))?;
        if ready(link)?[10..12] != format!("{n:02X}") {
            return Err("Program selection not confirmed".into());
        }
        Ok(())
    }

    pub fn start_verified(&mut self, n: u8, expected: &Recipe, limit: f64) -> Result<(), String> {
        check_recipe(
            expected,
            &SafetyLimits {
                max_sp: limit,
                ..SafetyLimits::default()
            },
        )?;
        let (id, steps) = self.saved.as_ref().ok_or("Load or save before Run")?;
        if *id != n || expected.segments != recipe(steps).segments {
            return Err("Run canceled: editor differs from verified program".into());
        }
        run(&mut *self.link, n, steps, limit)
    }

    pub fn command(&mut self, cmd: RunCommand) -> Result<(), String> {
        let link = &mut *self.link;
        match cmd {
            RunCommand::Reset => reset(link),
            RunCommand::Run => Err("ES100 Run requires a verified recipe".into()),
            RunCommand::Hold | RunCommand::ReleaseHold => {
                let hold = cmd == RunCommand::Hold;
                if !status(link)?.starts_with("01") {
                    return Err("Not running".into());
                }
                ack(link, if hold { "3005090000" } else { "3005240000" })?;
                if !status(link)?.starts_with(if hold { "0101" } else { "0100" }) {
                    return Err("Hold state not confirmed".into());
                }
                Ok(())
            }
            RunCommand::Advance => Err("ES100 advance is unavailable".into()),
        }
    }
}
mod sim;

#[cfg(test)]
mod operation_tests {
    use super::*;

    fn device() -> Controller {
        Controller::open("", Some(1.), Arc::new(AtomicBool::new(false))).unwrap()
    }
    fn load(c: &mut Controller, n: u8) -> Recipe {
        c.read(n, &mut |_, _, _| {}, &AtomicBool::new(false))
            .unwrap()
    }
    fn write(c: &mut Controller, n: u8, r: &Recipe) -> Result<Recipe, String> {
        c.write(
            n,
            r,
            false,
            &SafetyLimits::default(),
            &mut |_, _, _| {},
            &AtomicBool::new(false),
        )
    }

    #[test]
    fn create_only_in_empty_program() {
        let mut c = device();
        let mut r = load(&mut c, 24);
        r.segments.pop();
        assert!(write(&mut c, 24, &r).is_err());
        let mut create = |n| {
            c.write(
                n,
                &r,
                true,
                &SafetyLimits::default(),
                &mut |_, _, _| {},
                &AtomicBool::new(false),
            )
        };
        assert!(create(24).is_err());
        create(99).unwrap();
        assert_eq!(load(&mut c, 99), r);
        c.programs.retain(|&(n, _)| n != 99);
        assert!(
            c.write(
                99,
                &r,
                true,
                &SafetyLimits::default(),
                &mut |_, _, _| {},
                &AtomicBool::new(false)
            )
            .is_err()
        );
        assert_eq!(load(&mut c, 24).segments.len(), 5);
    }
    #[test]
    fn edit_verify_select_run_hold_resume_reset() {
        let mut c = device();
        assert_eq!(c.programs, [(3, 4), (14, 6), (24, 5)]);
        let mut r = load(&mut c, 24);
        assert_eq!(r.total_seconds(), 690.);
        r.segments[3].time_s = 60.;
        assert_eq!(write(&mut c, 24, &r).unwrap(), r);
        assert_eq!(load(&mut c, 24), r);
        assert!(!c.poll(0., String::new()).unwrap().comm_write());
        c.select(3).unwrap();
        assert!(c.start_verified(3, &r, 500.).is_err());
        c.start_verified(24, &r, 500.).unwrap();
        let s = c.poll(0., String::new()).unwrap();
        assert_eq!(
            (s.program, s.panel_step(), s.run_state),
            (Some(24), Some(0), RunState::Running)
        );
        assert!(write(&mut c, 24, &r).is_err());
        for (cmd, state) in [
            (RunCommand::Hold, RunState::Hold),
            (RunCommand::ReleaseHold, RunState::Running),
            (RunCommand::Reset, RunState::Reset),
        ] {
            c.command(cmd).unwrap();
            assert_eq!(c.poll(0., String::new()).unwrap().run_state, state);
        }
    }

    #[test]
    fn refuses_unverified_start_and_external_edits() {
        let mut c = device();
        assert!(c.command(RunCommand::Run).is_err());
        let mut r = load(&mut c, 24);
        assert!(c.start_verified(24, &r, 420.).is_err());
        r.segments[3].time_s = 20.;
        assert!(c.start_verified(24, &r, 500.).is_err());
        r.segments[3].time_s = 600.;
        // Simulate a front-panel change after the editor loaded program 24.
        c.link.request("3005040000").unwrap();
        c.link.request("30021803000000020045000000001000").unwrap();
        c.link.request("3005050000").unwrap();
        assert!(c.start_verified(24, &r, 500.).is_err());
        r.segments[1].time_s = 20.;
        assert!(write(&mut c, 24, &r).is_err());
        assert_eq!(load(&mut c, 24).segments[3].time_s, 60.);
        assert_eq!(
            c.poll(0., String::new()).unwrap().run_state,
            RunState::Reset
        );
    }

    struct Fault {
        peer: sim::Simulator,
        commands: Vec<String>,
        prefix: &'static str,
    }
    impl Link for Fault {
        fn request(&mut self, c: &str) -> Result<String, String> {
            self.commands.push(c.into());
            if c.starts_with(self.prefix) {
                if self.prefix == "3002" {
                    return Ok(String::new());
                }
                if self.prefix == "3001" && c.contains("FF") {
                    return Ok(format!(
                        "{}0000000000000000000990000000000000024000",
                        &c[4..]
                    ));
                }
                if self.prefix == "300507" {
                    self.peer.request(c)?;
                    return Err("Lost ack".into());
                }
            }
            self.peer.request(c)
        }
    }
    #[test]
    fn failed_write_restores_mode_and_failed_run_resets() {
        let mut c = device();
        let _ = load(&mut c, 24);
        let (_, steps) = c.saved.unwrap();
        let mut f = Fault {
            peer: sim::Simulator::new(1.),
            commands: vec![],
            prefix: "3002",
        };
        let mut edited = steps.clone();
        edited[2].seconds = 10;
        assert!(
            save(&mut f, 24, &steps, &edited, 500.)
                .unwrap_err()
                .contains("mismatch")
        );
        assert_eq!(&status(&mut f).unwrap()[8..10], "00");
        assert_eq!(
            f.commands.iter().filter(|c| c.starts_with("3002")).count(),
            1
        );
        f.prefix = "3001";
        assert!(run(&mut f, 24, &steps, 500.).is_err());
        assert!(!f.commands.iter().any(|c| c.starts_with("300507")));
        f.prefix = "300507";
        assert!(
            run(&mut f, 24, &steps, 500.)
                .unwrap_err()
                .contains("Reset confirmed")
        );
        assert_eq!(
            f.commands
                .iter()
                .filter(|c| c.starts_with("300507"))
                .count(),
            1
        );
        assert!(status(&mut f).unwrap().starts_with("00"));
    }
}
