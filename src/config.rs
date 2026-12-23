use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppTheme {
    Light,
    Dark,
    System,
}

impl Default for AppTheme {
    fn default() -> Self {
        Self::System
    }
}

impl AppTheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub poll_interval_seconds: u64,
    pub stale_after_seconds: u64,
    pub shutdown_threshold_percent: Option<u8>,
    pub shutdown_delay_seconds: u64,
    pub shutdown_warning_seconds: u64,
    pub dry_run: bool,
    pub enable_shutdown: bool,
    pub start_with_os: bool,
    pub start_minimized: bool,
    pub auto_check_updates: bool,
    pub notify_when_on_battery: bool,
    pub debug_logging: bool,
    pub theme: AppTheme,
    pub latch_reset_seconds: u64,
    pub log_path: PathBuf,
    pub status_path: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            poll_interval_seconds: 5,
            stale_after_seconds: 30,
            shutdown_threshold_percent: None,
            shutdown_delay_seconds: 0,
            shutdown_warning_seconds: 30,
            dry_run: true,
            enable_shutdown: false,
            start_with_os: false,
            start_minimized: false,
            auto_check_updates: true,
            notify_when_on_battery: true,
            debug_logging: false,
            theme: AppTheme::System,
            latch_reset_seconds: 60,
            log_path: PathBuf::from("ups-monitor.log"),
            status_path: PathBuf::from("ups-status.txt"),
        }
    }
}

impl Config {
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read config {}: {e}", path.display()))?;
        Self::from_str(&text)
    }

    /// Load a config file if it exists. A missing default file is not an error.
    pub fn load_optional(path: &Path) -> Result<Self, String> {
        if path.exists() {
            Self::from_file(path)
        } else {
            Ok(Self::default())
        }
    }

    pub fn from_str(text: &str) -> Result<Self, String> {
        let mut cfg = Self::default();
        for (idx, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line.split_once('=').ok_or_else(|| {
                format!("line {}: expected 'key = value'", idx + 1)
            })?;
            let key = key.trim();
            let value = value.trim();
            match key {
                "poll_interval_seconds" => {
                    cfg.poll_interval_seconds = parse_u64(value, key, idx)?
                }
                "stale_after_seconds" => {
                    cfg.stale_after_seconds = parse_u64(value, key, idx)?
                }
                "shutdown_threshold_percent" => {
                    cfg.shutdown_threshold_percent = parse_threshold(value, key, idx)?
                }
                "shutdown_delay_seconds" => {
                    cfg.shutdown_delay_seconds = parse_u64(value, key, idx)?
                }
                "shutdown_warning_seconds" => {
                    cfg.shutdown_warning_seconds = parse_u64(value, key, idx)?
                }
                "dry_run" => cfg.dry_run = parse_bool(value, key, idx)?,
                "enable_shutdown" => cfg.enable_shutdown = parse_bool(value, key, idx)?,
                "start_with_os" | "start_with_windows" => {
                    cfg.start_with_os = parse_bool(value, key, idx)?
                }
                "start_minimized" => cfg.start_minimized = parse_bool(value, key, idx)?,
                "auto_check_updates" => cfg.auto_check_updates = parse_bool(value, key, idx)?,
                "notify_when_on_battery" => {
                    cfg.notify_when_on_battery = parse_bool(value, key, idx)?
                }
                "debug_logging" => cfg.debug_logging = parse_bool(value, key, idx)?,
                "theme" => cfg.theme = parse_theme(value, key, idx)?,
                "latch_reset_seconds" => {
                    cfg.latch_reset_seconds = parse_u64(value, key, idx)?
                }
                "log_path" => cfg.log_path = PathBuf::from(value),
                "status_path" => cfg.status_path = PathBuf::from(value),
                _ => return Err(format!("line {}: unknown key '{key}'", idx + 1)),
            }
        }
        cfg.validate()?;
        Ok(cfg)
    }

    /// Write the config file. The GUI uses this on both platforms.
    pub fn save(path: &Path, c: &Config) -> std::io::Result<()> {
        let text = format!(
            "# ups-monitor configuration\n\
             # Written by the GUI. Comments are not kept.\n\
             \n\
             poll_interval_seconds = {}\n\
             stale_after_seconds = {}\n\
             shutdown_threshold_percent = {}\n\
             shutdown_delay_seconds = {}\n\
             shutdown_warning_seconds = {}\n\
             dry_run = {}\n\
             enable_shutdown = {}\n\
             start_with_os = {}\n\
             start_minimized = {}\n\
             auto_check_updates = {}\n\
             notify_when_on_battery = {}\n\
             debug_logging = {}\n\
             theme = {}\n\
             latch_reset_seconds = {}\n\
             log_path = {}\n\
             status_path = {}\n",
            c.poll_interval_seconds,
            c.stale_after_seconds,
            c.shutdown_threshold_percent
                .map(|v| v.to_string())
                .unwrap_or_else(|| "off".to_string()),
            c.shutdown_delay_seconds,
            c.shutdown_warning_seconds,
            c.dry_run,
            c.enable_shutdown,
            c.start_with_os,
            c.start_minimized,
            c.auto_check_updates,
            c.notify_when_on_battery,
            c.debug_logging,
            c.theme.as_str(),
            c.latch_reset_seconds,
            c.log_path.display(),
            c.status_path.display(),
        );
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, text)?;
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if !(1..=3600).contains(&self.poll_interval_seconds) {
            return Err("poll_interval_seconds must be 1..3600".to_string());
        }
        if !(2..=3600).contains(&self.stale_after_seconds) {
            return Err("stale_after_seconds must be 2..3600".to_string());
        }
        if let Some(t) = self.shutdown_threshold_percent {
            if !(1..=100).contains(&t) {
                return Err("shutdown_threshold_percent must be 1..100 or off".to_string());
            }
        }
        if self.shutdown_delay_seconds > 86_400 {
            return Err("shutdown_delay_seconds must be 0..86400".to_string());
        }
        if self.shutdown_warning_seconds > 3600 {
            return Err("shutdown_warning_seconds must be 0..3600".to_string());
        }
        if self.latch_reset_seconds > 86_400 {
            return Err("latch_reset_seconds must be 0..86400".to_string());
        }
        Ok(())
    }
}

fn parse_u64(value: &str, key: &str, idx: usize) -> Result<u64, String> {
    value
        .parse::<u64>()
        .map_err(|_| format!("line {}: {key} must be a whole number", idx + 1))
}

fn parse_bool(value: &str, key: &str, idx: usize) -> Result<bool, String> {
    match value {
        "true" | "yes" | "1" => Ok(true),
        "false" | "no" | "0" => Ok(false),
        _ => Err(format!("line {}: {key} must be true or false", idx + 1)),
    }
}

fn parse_theme(value: &str, key: &str, idx: usize) -> Result<AppTheme, String> {
    match value.to_ascii_lowercase().as_str() {
        "light" => Ok(AppTheme::Light),
        "dark" => Ok(AppTheme::Dark),
        "system" => Ok(AppTheme::System),
        _ => Err(format!(
            "line {}: {key} must be light, dark, or system",
            idx + 1
        )),
    }
}

/// Parse the battery percentage field from the GUI. The GUI uses a separate
/// enable checkbox, so `off` is not accepted here.
pub fn parse_battery_threshold(text: &str) -> Result<u8, String> {
    let value: u8 = text
        .trim()
        .parse()
        .map_err(|_| "Battery level must be a whole number from 1 to 100.".to_string())?;
    if !(1..=100).contains(&value) {
        return Err("Battery level must be a whole number from 1 to 100.".to_string());
    }
    Ok(value)
}

fn parse_threshold(value: &str, key: &str, idx: usize) -> Result<Option<u8>, String> {
    if matches!(value, "off" | "none" | "disabled") {
        return Ok(None);
    }
    let n: u8 = value
        .parse()
        .map_err(|_| format!("line {}: {key} must be 1..100 or off", idx + 1))?;
    if !(1..=100).contains(&n) {
        return Err(format!("line {}: {key} must be 1..100 or off", idx + 1));
    }
    Ok(Some(n))
}
