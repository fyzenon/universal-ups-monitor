use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A local wall-clock time without a platform-specific type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub millis: u16,
}

fn epoch_local_time() -> LocalTime {
    LocalTime {
        year: 1970,
        month: 1,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
        millis: 0,
    }
}

#[cfg(windows)]
pub fn local_from_system_time(time: SystemTime) -> LocalTime {
    use std::time::UNIX_EPOCH;
    use windows_sys::Win32::Foundation::SYSTEMTIME;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn FileTimeToLocalFileTime(lp_file_time: *const FileTime, lp_local: *mut FileTime) -> i32;
        fn FileTimeToSystemTime(lp_file_time: *const FileTime, lp_system_time: *mut SYSTEMTIME) -> i32;
    }

    let since_epoch = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    // Windows FILETIME counts 100 ns intervals from 1601-01-01.
    let intervals = (since_epoch.as_secs() + 11_644_473_600) * 10_000_000
        + since_epoch.subsec_nanos() as u64 / 100;
    let utc = FileTime {
        low: intervals as u32,
        high: (intervals >> 32) as u32,
    };
    unsafe {
        let mut local = FileTime { low: 0, high: 0 };
        let mut st: SYSTEMTIME = std::mem::zeroed();
        if FileTimeToLocalFileTime(&utc, &mut local) != 0
            && FileTimeToSystemTime(&local, &mut st) != 0
        {
            return LocalTime {
                year: st.wYear,
                month: st.wMonth,
                day: st.wDay,
                hour: st.wHour,
                minute: st.wMinute,
                second: st.wSecond,
                millis: st.wMilliseconds,
            };
        }
    }
    epoch_local_time()
}

#[cfg(windows)]
pub fn local_now() -> LocalTime {
    local_from_system_time(SystemTime::now())
}

#[cfg(target_os = "linux")]
pub fn local_from_system_time(time: SystemTime) -> LocalTime {
    use std::time::UNIX_EPOCH;

    let since_epoch = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let time = since_epoch.as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::localtime_r(&time, &mut tm) };
    if result.is_null() {
        return epoch_local_time();
    }
    LocalTime {
        year: (tm.tm_year + 1900) as u16,
        month: (tm.tm_mon + 1) as u16,
        day: tm.tm_mday as u16,
        hour: tm.tm_hour as u16,
        minute: tm.tm_min as u16,
        second: tm.tm_sec as u16,
        millis: since_epoch.subsec_millis() as u16,
    }
}

#[cfg(target_os = "linux")]
pub fn local_now() -> LocalTime {
    local_from_system_time(SystemTime::now())
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn local_from_system_time(_time: SystemTime) -> LocalTime {
    epoch_local_time()
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn local_now() -> LocalTime {
    local_from_system_time(SystemTime::now())
}

pub fn format_local(st: &LocalTime, millis: bool) -> String {
    if millis {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            st.year, st.month, st.day, st.hour, st.minute, st.second, st.millis
        )
    } else {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.year, st.month, st.day, st.hour, st.minute, st.second
        )
    }
}

pub fn now_string(millis: bool) -> String {
    format_local(&local_now(), millis)
}

pub fn system_time_string(time: SystemTime, millis: bool) -> String {
    format_local(&local_from_system_time(time), millis)
}

pub struct Logger {
    file: Option<File>,
    path: PathBuf,
}

impl Logger {
    /// Open the log only when debug logging is enabled. A disabled logger
    /// never creates or writes a file.
    pub fn new(path: &Path, enabled: bool) -> std::io::Result<Self> {
        let mut logger = Self {
            file: None,
            path: path.to_path_buf(),
        };
        if enabled {
            logger.set_enabled(true)?;
        }
        Ok(logger)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_enabled(&self) -> bool {
        self.file.is_some()
    }

    pub fn set_enabled(&mut self, enabled: bool) -> std::io::Result<()> {
        if !enabled {
            self.file = None;
            return Ok(());
        }
        if self.file.is_none() {
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            self.file = Some(file);
        }
        Ok(())
    }

    pub fn log(&mut self, level: &str, message: &str) {
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let line = format!("{} [{}] {}\n", now_string(true), level, message);
        if let Err(e) = file.write_all(line.as_bytes()).and_then(|_| file.flush()) {
            eprintln!(
                "ups-monitor: cannot write log {}: {e}",
                self.path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_local_pads_fields() {
        let time = LocalTime {
            year: 2026,
            month: 1,
            day: 2,
            hour: 3,
            minute: 4,
            second: 5,
            millis: 6,
        };
        assert_eq!(format_local(&time, true), "2026-01-02 03:04:05.006");
        assert_eq!(format_local(&time, false), "2026-01-02 03:04:05");
    }

    #[test]
    fn system_time_formats_recent_year() {
        let text = system_time_string(SystemTime::now(), false);
        let year: u16 = text[..4].parse().unwrap();
        assert!(year >= 2024, "unexpected formatted time: {text}");
    }

    #[test]
    fn disabled_logger_writes_nothing() {
        let dir = std::env::temp_dir().join(format!(
            "ups-monitor-logger-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ups-monitor.log");

        let mut logger = Logger::new(&path, false).unwrap();
        assert!(!logger.is_enabled());
        logger.log("INFO", "hidden line");
        assert!(!path.exists());

        logger.set_enabled(true).unwrap();
        logger.log("INFO", "first line");
        let after_on = std::fs::read_to_string(&path).unwrap();
        assert!(after_on.contains("first line"));

        logger.set_enabled(false).unwrap();
        logger.log("INFO", "hidden again");
        let after_off = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after_on, after_off);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
