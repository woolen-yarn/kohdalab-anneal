//! CSV temperature log. One row per poll; values are written as read.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::monitor::Snapshot;

pub const HEADER: &str = "timestamp,elapsed_s,pv_degC,sp_degC,mv_percent,program,segment,segment_remaining_s,run_state,source,alarms";

/// Create `path`, or `name-2.csv`, `name-3.csv`, … if it already exists
/// (for example Start log again within the same second). Never overwrites.
fn create_unique(path: &Path) -> std::io::Result<(PathBuf, File)> {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path.extension().map(|e| e.to_string_lossy().into_owned());
    for n in 1..=999u32 {
        let candidate = if n == 1 {
            path.to_path_buf()
        } else {
            let name = match &ext {
                Some(ext) => format!("{stem}-{n}.{ext}"),
                None => format!("{stem}-{n}"),
            };
            path.with_file_name(name)
        };
        match File::options()
            .create_new(true)
            .write(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("{} and 998 numbered names already exist", path.display()),
    ))
}

pub struct CsvLogger {
    es100: bool,
    path: PathBuf,
    writer: BufWriter<File>,
    rows: u64,
    started: std::time::Instant,
}

fn opt(value: Option<f64>) -> String {
    value.map(|v| format!("{v}")).unwrap_or_default()
}

fn opt_int<T: ToString>(value: Option<T>) -> String {
    value.map(|v| v.to_string()).unwrap_or_default()
}

impl CsvLogger {
    pub fn create(path: &Path) -> std::io::Result<Self> {
        Self::create_for(path, false)
    }

    pub(crate) fn create_for(path: &Path, es100: bool) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let (path, file) = create_unique(path)?;
        let mut writer = BufWriter::new(file);
        write!(writer, "{HEADER}")?;
        if es100 {
            write!(
                writer,
                ",wait,wait_alarm,heater_burnout_alarm,on_off_count_alarm"
            )?;
            for n in 1..=10 {
                write!(writer, ",event_{n}")?;
            }
            for n in 0..16 {
                write!(writer, ",error_group_{n}")?;
            }
        }
        writeln!(writer)?;
        writer.flush()?;
        Ok(Self {
            es100,
            path,
            writer,
            rows: 0,
            started: std::time::Instant::now(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rows(&self) -> u64 {
        self.rows
    }

    pub fn append(&mut self, s: &Snapshot) -> std::io::Result<()> {
        let elapsed = self.started.elapsed().as_secs_f64();
        if self.es100 != s.es100 {
            return Err(std::io::Error::other("Controller changed during logging"));
        }
        write!(
            self.writer,
            "{},{:.3},{},{},{},{},{},{},{},{},{}",
            s.timestamp,
            elapsed,
            opt(s.pv),
            opt(s.sp),
            opt(s.mv),
            opt_int(s.program),
            opt_int(s.panel_step()),
            opt_int(s.segment_remaining_s),
            s.run_state.label(),
            if s.es100 && s.simulated {
                "MILA-3000 simulation"
            } else if s.es100 {
                "MILA-3000"
            } else if s.simulated {
                "simulation"
            } else {
                "controller"
            },
            s.alarms_text(),
        )?;
        if self.es100 {
            let d = s.diagnostics;
            for v in [d.wait, d.wait_alarm, d.heater_burnout, d.count_alarm]
                .into_iter()
                .chain((0..10).map(|i| d.events.map(|e| e[i])))
            {
                write!(self.writer, ",{}", opt_int(v.map(u8::from)))?;
            }
            for i in 0..16 {
                write!(self.writer, ",")?;
                if let Some(groups) = d.error_groups {
                    write!(self.writer, "0x{:02X}", groups[i])?;
                }
            }
        }
        writeln!(self.writer)?;
        // Flush each row so a crash or power loss keeps everything up to the last poll.
        self.writer.flush()?;
        self.rows += 1;
        Ok(())
    }
}

/// Default file name, e.g. `anneal-20261210-145501.csv`.
pub fn default_file_name(now: time::OffsetDateTime) -> String {
    let fmt = time::macros::format_description!("[year][month][day]-[hour][minute][second]");
    format!(
        "anneal-{}.csv",
        now.format(&fmt).unwrap_or_else(|_| "log".into())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alarm_columns_preserve_unknown_values_and_legacy_header() {
        let dir = tempfile::tempdir().unwrap();
        let mut legacy = CsvLogger::create(&dir.path().join("legacy.csv")).unwrap();
        legacy.append(&Snapshot::default()).unwrap();
        let old = std::fs::read_to_string(legacy.path()).unwrap();
        assert_eq!(old.lines().next(), Some(HEADER));
        assert!(old.lines().all(|l| l.split(',').count() == 11));
        let mut log = CsvLogger::create_for(&dir.path().join("es.csv"), true).unwrap();
        let mut s = Snapshot {
            es100: true,
            ..Default::default()
        };
        log.append(&s).unwrap();
        s.diagnostics = crate::monitor::Es100Diagnostics {
            wait: Some(false),
            wait_alarm: Some(true),
            heater_burnout: Some(false),
            count_alarm: Some(true),
            events: Some(std::array::from_fn(|i| i == 9)),
            error_groups: Some(std::array::from_fn(|i| if i == 14 { 8 } else { 0 })),
        };
        log.append(&s).unwrap();
        let data = std::fs::read_to_string(log.path()).unwrap();
        let r: Vec<Vec<_>> = data.lines().map(|l| l.split(',').collect()).collect();
        assert!(r.iter().all(|row| row.len() == 41));
        assert_eq!(r[1][10], "unavailable");
        assert!(r[1][11..].iter().all(|v| v.is_empty()));
        assert_eq!(&r[2][10..15], ["wait+on_off_count", "0", "1", "0", "1"]);
        assert_eq!((r[0][24], r[2][24]), ("event_10", "1"));
        assert_eq!((r[0][39], r[2][39]), ("error_group_14", "0x08"));
    }
    #[test]
    fn restart_in_same_second_gets_a_new_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("anneal-20261210-120000.csv");
        let first = CsvLogger::create(&path).unwrap();
        let second = CsvLogger::create(&path).unwrap();
        let third = CsvLogger::create(&path).unwrap();
        assert_eq!(first.path(), path);
        assert_eq!(
            second.path(),
            dir.path().join("anneal-20261210-120000-2.csv")
        );
        assert_eq!(
            third.path(),
            dir.path().join("anneal-20261210-120000-3.csv")
        );
    }
}
