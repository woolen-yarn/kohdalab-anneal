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
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let (path, file) = create_unique(path)?;
        let mut writer = BufWriter::new(file);
        writeln!(writer, "{HEADER}")?;
        writer.flush()?;
        Ok(Self {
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
        writeln!(
            self.writer,
            "{},{:.3},{},{},{},{},{},{},{},{},{}",
            s.timestamp,
            elapsed,
            opt(s.pv),
            opt(s.sp),
            opt(s.mv),
            opt_int(s.program),
            opt_int(s.segment),
            opt_int(s.segment_remaining_s),
            s.run_state.label(),
            if s.simulated {
                "simulation"
            } else {
                "controller"
            },
            s.alarms_text(),
        )?;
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
