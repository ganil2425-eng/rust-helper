#![allow(dead_code)] // snapshot/clear/file_logging consumed in Phases 2-6

use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_STARTUP_LINES: usize = 30;
const MAX_RING_LINES: usize = 400;
const MAX_FILE_LOG_BYTES: u64 = 512 * 1024;

#[derive(Debug)]
pub struct RingLog {
    max_startup: usize,
    max_ring: usize,
    startup: Vec<String>,
    ring: VecDeque<String>,
    file_log: bool,
    log_path: Option<PathBuf>,
}

impl RingLog {
    pub fn new(max_startup: usize, max_ring: usize) -> Self {
        Self {
            max_startup,
            max_ring,
            startup: Vec::with_capacity(max_startup),
            ring: VecDeque::with_capacity(max_ring),
            file_log: false,
            log_path: None,
        }
    }

    pub fn push(&mut self, msg: &str) {
        let formatted = format!("{}: {msg}", format_utc_timestamp(SystemTime::now()));
        if self.startup.len() < self.max_startup {
            self.startup.push(formatted.clone());
        } else {
            if self.ring.len() >= self.max_ring {
                self.ring.pop_front();
            }
            self.ring.push_back(formatted.clone());
        }

        let Some(path) = self.file_log.then_some(self.log_path.as_deref()).flatten() else {
            return;
        };
        append_capped_file(path, &formatted, MAX_FILE_LOG_BYTES);
    }

    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.startup.len() + self.ring.len());
        out.extend(self.startup.iter().cloned());
        out.extend(self.ring.iter().cloned());
        out
    }

    pub fn clear(&mut self) {
        self.startup.clear();
        self.ring.clear();
    }

    pub fn configure_file_logging(&mut self, enabled: bool, path: Option<PathBuf>) {
        self.file_log = enabled;
        self.log_path = path;
    }
}

static LOGGER: OnceLock<Mutex<RingLog>> = OnceLock::new();

fn global_logger() -> &'static Mutex<RingLog> {
    LOGGER.get_or_init(|| Mutex::new(RingLog::new(MAX_STARTUP_LINES, MAX_RING_LINES)))
}

pub fn write_line(msg: &str) {
    if let Ok(mut guard) = global_logger().lock() {
        guard.push(msg);
    }
}

pub fn snapshot() -> Vec<String> {
    global_logger()
        .lock()
        .map(|g| g.lines())
        .unwrap_or_default()
}

pub fn clear() {
    let disk_path = if let Ok(mut guard) = global_logger().lock() {
        guard.clear();
        guard.file_log.then(|| guard.log_path.clone()).flatten()
    } else {
        None
    };
    if let Some(path) = disk_path
        && !is_reparse_point(&path)
        && path.parent().is_some_and(|p| !is_reparse_point(p))
    {
        let _ = fs::write(&path, "");
    }
}

pub fn default_log_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("RustHelper")
        .join("log.txt")
}

pub fn current_log_path() -> PathBuf {
    global_logger()
        .lock()
        .ok()
        .and_then(|g| g.log_path.clone())
        .unwrap_or_else(default_log_path)
}

pub fn configure_file_logging(enabled: bool, path: Option<PathBuf>) {
    if let Ok(mut guard) = global_logger().lock() {
        guard.configure_file_logging(enabled, path);
    }
}

fn append_capped_file(path: &Path, line: &str, max_bytes: u64) {
    let Some(parent) = path.parent() else {
        return;
    };
    if is_reparse_point(parent) || is_reparse_point(path) {
        return;
    }
    if !parent.exists() && fs::create_dir_all(parent).is_err() {
        return;
    }
    if is_reparse_point(parent) {
        return;
    }

    trim_log_if_oversized(path, max_bytes);

    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn trim_log_if_oversized(path: &Path, max_bytes: u64) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() < max_bytes {
        return;
    }
    let Ok(existing) = fs::read_to_string(path) else {
        return;
    };
    let keep_from = existing.len() / 2;
    let trimmed = existing
        .get(keep_from..)
        .and_then(|tail| tail.find('\n').map(|idx| &tail[idx + 1..]))
        .unwrap_or("");
    let _ = fs::write(path, trimmed);
}

fn is_reparse_point(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        fs::symlink_metadata(path)
            .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
            .unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        fs::symlink_metadata(path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    }
}

fn format_utc_timestamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}Z")
}

// Howard Hinnant's civil-from-days algorithm (zero external time crate).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_startup_lines_and_caps_rolling_ring() {
        let mut log = RingLog::new(30, 400);
        for i in 0..480 {
            log.push(&format!("event-{i}"));
        }

        let lines = log.lines();
        assert_eq!(lines.len(), 430);
        assert!(lines[0].contains("event-0"));
        assert!(lines[29].contains("event-29"));
        assert!(lines[30].contains("event-80"));
        assert!(lines[429].contains("event-479"));

        log.clear();
        assert!(log.lines().is_empty());
    }

    #[test]
    fn capped_file_append_trims_when_exceeding_limit() {
        let dir = std::env::temp_dir().join(format!(
            "rust_helper_log_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("log.txt");
        for i in 0..40 {
            append_capped_file(
                &path,
                &format!("2026-12-14 00:00:00Z: line-{i:02}-payload"),
                300,
            );
        }
        let len = fs::metadata(&path).unwrap().len();
        assert!(len <= 400);
        let _ = fs::remove_dir_all(&dir);
    }
}
