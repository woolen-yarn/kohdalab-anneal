//! In-memory ES100 command peer. Uses the same program and control paths as the serial port.
use super::{Instant, Link, Step, step};
use std::collections::BTreeMap;

pub(super) struct Simulator {
    programs: BTreeMap<u8, Vec<Step>>,
    selected: u8,
    running: bool,
    held: bool,
    remote: bool,
    elapsed: f64,
    last: Instant,
    speed: f64,
    pv: f64,
}

fn digits(value: f64) -> String {
    format!("{:08}", (value * 1000.).round() as u32)
}
fn duration(seconds: f64) -> String {
    let t = (seconds * 10.).round() as u32;
    format!("{:08}", t / 600 * 1000 + t % 600)
}
impl Simulator {
    pub fn new(speed: f64) -> Self {
        let mut programs = BTreeMap::new();
        let mut add = |n, values: &[(f64, u32)]| {
            programs.insert(
                n,
                values
                    .iter()
                    .map(|&(target, seconds)| Step { target, seconds })
                    .collect(),
            );
        };
        add(3, &[(20., 10), (450., 120), (450., 600), (20., 120)]);
        add(
            14,
            &[
                (20., 10),
                (500., 600),
                (500., 1200),
                (20., 600),
                (20., 600),
                (20., 600),
            ],
        );
        add(
            24,
            &[(20., 20), (20., 0), (450., 50), (450., 600), (20., 20)],
        );
        Self {
            programs,
            selected: 24,
            running: false,
            held: false,
            remote: false,
            elapsed: 0.,
            last: Instant::now(),
            speed,
            pv: 21.159,
        }
    }
}
impl Link for Simulator {
    fn request(&mut self, c: &str) -> Result<String, String> {
        let dt = self.last.elapsed().as_secs_f64() * self.speed;
        self.last = Instant::now();
        if self.running && !self.held {
            self.elapsed += dt;
        }
        let steps = &self.programs[&self.selected];
        let mut sp = steps[0].target;
        let mut left = self.elapsed;
        let mut index = 0;
        let mut remaining = 0.;
        for (i, s) in steps.iter().enumerate() {
            if left < (s.seconds as f64) {
                index = i;
                remaining = s.seconds as f64 - left;
                sp += (s.target - sp) * left / s.seconds as f64;
                break;
            }
            left -= s.seconds as f64;
            sp = s.target;
        }
        if remaining == 0. {
            self.running = false;
            self.held = false;
            self.elapsed = 0.;
        }
        let mv = if self.running {
            ((sp - self.pv) * 4.).clamp(0., 100.)
        } else {
            0.
        };
        self.pv += ((if self.running { sp } else { 21.159 }) - self.pv) * (1. - (-dt / 3.).exp());
        match c {
            // Captured lab values. Event assignments and group bits are instrument-specific.
            "010140005B000004" => return Ok("00000001".into()),
            "010140001500000A" => return Ok("01010000000000000000".into()),
            "0101420000000010" => return Ok(format!("{}0800", "00".repeat(14))),
            "06010000" => {
                return Ok(format!(
                    "0{}0{}00000{}{:02X}00010001",
                    self.running as u8, self.held as u8, self.remote as u8, self.selected
                ));
            }
            "0101CB0000000003" => return Ok(digits(sp) + &digits(self.pv) + &digits(mv)),
            "0101C9000000000C" => {
                return Ok(digits(self.selected as f64)
                    + &digits(index as f64)
                    + &"0".repeat(16)
                    + &duration(remaining)
                    + &duration(self.elapsed)
                    + &"0".repeat(48));
            }
            "300400" => {
                let mut data = format!(
                    "{:04X}",
                    400 - self.programs.values().map(Vec::len).sum::<usize>()
                );
                for i in 1..=99 {
                    data.push_str(&format!(
                        "{:02X}",
                        self.programs.get(&i).map_or(0, Vec::len)
                    ));
                }
                return Ok(data);
            }
            "3005040000" => self.remote = true,
            "3005050000" => self.remote = false,
            "3005080000" => {
                self.running = false;
                self.held = false;
                self.elapsed = 0.;
            }
            "3005090000" if self.running => self.held = true,
            "3005240000" if self.running => self.held = false,
            _ if c.starts_with("300537") || c.starts_with("300507") => {
                let n = u8::from_str_radix(&c[6..], 16).map_err(|e| e.to_string())?;
                if self.running || !self.programs.contains_key(&n) {
                    return Err("Invalid selection".into());
                }
                self.selected = n;
                self.elapsed = 0.;
                self.running = c.starts_with("300507");
            }
            _ if c.starts_with("3001") || c.starts_with("3002") => {
                let a = &c[4..16];
                let n = u8::from_str_radix(&a[..2], 16).unwrap();
                let i = usize::from_str_radix(&a[2..4], 16).unwrap();
                if &a[2..] == "FF00000005" && c.starts_with("3001") {
                    return Ok(format!("{a}0000000000000000000990000000000000000000"));
                }
                if c.starts_with("3001") {
                    let s = self
                        .programs
                        .get_mut(&n)
                        .and_then(|v| v.get_mut(i))
                        .ok_or("Missing step")?;
                    return Ok(a.to_owned() + &digits(s.target) + &duration(s.seconds as f64));
                }
                if self.running || !self.remote {
                    return Err("Not in Remote Reset".into());
                }
                let s = step(&c[4..], a)?;
                let steps = self.programs.entry(n).or_default();
                if i == steps.len() {
                    steps.push(s);
                } else {
                    *steps.get_mut(i).ok_or("Missing step")? = s;
                }
            }
            _ => return Err(format!("Unsupported ES100 request {c}")),
        }
        Ok(String::new())
    }
}
