use std::fs;
use std::time::{Duration, SystemTime};

use ups_monitor::config::{parse_battery_threshold, AppTheme, Config};
use ups_monitor::model::{
    validate_bool, validate_charge, validate_load, validate_runtime, validate_voltage, DeviceInfo,
    Field, Reading,
};
use ups_monitor::monitor::{evaluate, run, Decision, Mode, State};

fn device() -> DeviceInfo {
    DeviceInfo {
        path: "test".to_string(),
        vendor_id: 0x0764,
        product_id: 0x0501,
        product: "ST Series".to_string(),
    }
}

fn reading(ac: Option<bool>, discharging: Option<bool>, charge: Option<u8>) -> Reading {
    Reading {
        device: device(),
        read_at: SystemTime::now(),
        ac_present: ac
            .map(|v| Field::available(v, "test"))
            .unwrap_or_else(|| Field::unavailable("missing")),
        on_battery: discharging
            .map(|v| Field::available(v, "test"))
            .unwrap_or_else(|| Field::unavailable("missing")),
        charge_percent: charge
            .map(|v| Field::available(v, "test"))
            .unwrap_or_else(|| Field::unavailable("missing")),
        runtime_seconds: Field::available(1200, "test"),
        input_voltage: Field::available(123, "test"),
        output_voltage: Field::available(123, "test"),
        load_percent: Field::available(30, "test"),
    }
}

fn cfg(threshold: Option<u8>, delay: u64) -> Config {
    Config {
        shutdown_threshold_percent: threshold,
        shutdown_delay_seconds: delay,
        ..Config::default()
    }
}

#[test]
fn charge_accepts_0_and_100() {
    assert_eq!(validate_charge(0, "test").value(), Some(0));
    assert_eq!(validate_charge(100, "test").value(), Some(100));
}

#[test]
fn charge_rejects_101() {
    let f = validate_charge(101, "test");
    assert!(!f.is_available());
    assert!(f.reason().unwrap().contains("101"));
}

#[test]
fn runtime_accepts_0_and_86400() {
    assert_eq!(validate_runtime(0, "test").value(), Some(0));
    assert_eq!(validate_runtime(86_400, "test").value(), Some(86_400));
}

#[test]
fn runtime_rejects_86401() {
    assert!(!validate_runtime(86_401, "test").is_available());
}

#[test]
fn bool_rejects_2() {
    assert!(!validate_bool(2, "test").is_available());
}

#[test]
fn voltage_rejects_301() {
    assert!(!validate_voltage(301, "test").is_available());
}

#[test]
fn load_rejects_101() {
    assert!(!validate_load(101, "test").is_available());
}

#[test]
fn missing_charge_does_not_trigger() {
    let now = SystemTime::now();
    let mut state = State::default();
    state.last_complete_read = Some(now);
    let d = evaluate(
        &cfg(Some(20), 0),
        &mut state,
        &reading(Some(false), Some(true), None),
        now,
    );
    assert_eq!(d, Decision::None);
    assert!(!state.latch);
}

#[test]
fn stale_reading_does_not_trigger() {
    let now = SystemTime::now();
    let mut state = State::default();
    state.last_complete_read = Some(now - Duration::from_secs(60));
    let d = evaluate(
        &cfg(Some(20), 0),
        &mut state,
        &reading(Some(false), Some(true), None),
        now,
    );
    assert_eq!(d, Decision::None);
    assert!(!state.latch);
}

#[test]
fn threshold_triggers_once() {
    let now = SystemTime::now();
    let mut state = State::default();
    let c = cfg(Some(20), 0);
    let r = reading(Some(false), Some(true), Some(10));
    assert_eq!(
        evaluate(&c, &mut state, &r, now),
        Decision::WouldShutdown {
            reason: "on battery, charge 10% <= threshold 20%".to_string()
        }
    );
    assert!(state.latch);
    assert_eq!(
        evaluate(&c, &mut state, &r, now + Duration::from_secs(5)),
        Decision::None
    );
}

#[test]
fn delay_waits_and_triggers() {
    let now = SystemTime::now();
    let mut state = State::default();
    let c = cfg(Some(20), 60);
    let r = reading(Some(false), Some(true), Some(10));
    assert_eq!(evaluate(&c, &mut state, &r, now), Decision::None);
    assert!(state.pending_since.is_some());
    assert_eq!(
        evaluate(&c, &mut state, &r, now + Duration::from_secs(30)),
        Decision::None
    );
    assert_eq!(
        evaluate(&c, &mut state, &r, now + Duration::from_secs(61)),
        Decision::WouldShutdown {
            reason: "on battery, charge 10% <= threshold 20%".to_string()
        }
    );
    assert!(state.latch);
}

#[test]
fn ac_return_cancels_pending() {
    let now = SystemTime::now();
    let mut state = State::default();
    let c = cfg(Some(20), 60);
    let on_batt = reading(Some(false), Some(true), Some(10));
    assert_eq!(evaluate(&c, &mut state, &on_batt, now), Decision::None);
    let online = reading(Some(true), Some(false), Some(100));
    assert_eq!(
        evaluate(&c, &mut state, &online, now + Duration::from_secs(10)),
        Decision::Cancel {
            reason: "AC present".to_string()
        }
    );
    assert!(state.pending_since.is_none());
}

#[test]
fn auto_shutdown_cancels_when_ac_returns() {
    let now = SystemTime::now();
    let mut state = State {
        latch: true,
        auto_shutdown_pending: true,
        ..Default::default()
    };
    let online = reading(Some(true), Some(false), Some(10));
    assert_eq!(
        evaluate(&cfg(Some(20), 0), &mut state, &online, now),
        Decision::CancelAutoShutdown {
            reason: "AC present".to_string()
        }
    );
    assert!(!state.auto_shutdown_pending);
    assert!(state.latch);
}

#[test]
fn auto_shutdown_cancels_when_threshold_turns_off() {
    let now = SystemTime::now();
    let mut state = State {
        latch: true,
        auto_shutdown_pending: true,
        ..Default::default()
    };
    let online = reading(Some(true), Some(false), Some(10));
    assert_eq!(
        evaluate(&cfg(None, 0), &mut state, &online, now),
        Decision::CancelAutoShutdown {
            reason: "AC present".to_string()
        }
    );
    assert!(!state.auto_shutdown_pending);
}

#[test]
fn auto_shutdown_stays_pending_without_ac() {
    let now = SystemTime::now();
    let mut state = State {
        latch: true,
        auto_shutdown_pending: true,
        ..Default::default()
    };
    let on_batt = reading(Some(false), Some(true), Some(10));
    assert_eq!(
        evaluate(&cfg(Some(20), 0), &mut state, &on_batt, now),
        Decision::None
    );
    assert!(state.auto_shutdown_pending);
    assert!(state.latch);
}

#[test]
fn auto_shutdown_does_not_cancel_when_ac_is_unavailable() {
    let now = SystemTime::now();
    let mut state = State {
        last_complete_read: Some(now),
        latch: true,
        auto_shutdown_pending: true,
        ..Default::default()
    };
    let unknown = reading(None, None, Some(10));
    assert_eq!(
        evaluate(&cfg(Some(20), 0), &mut state, &unknown, now),
        Decision::None
    );
    assert!(state.auto_shutdown_pending);
    assert!(state.latch);
}

#[test]
fn latch_clears_after_ac_return_and_recovery() {
    let now = SystemTime::now();
    let mut state = State::default();
    let c = cfg(Some(20), 0);
    let on_batt = reading(Some(false), Some(true), Some(10));
    assert!(matches!(
        evaluate(&c, &mut state, &on_batt, now),
        Decision::WouldShutdown { .. }
    ));
    assert!(state.latch);
    let online = reading(Some(true), Some(false), Some(100));
    assert_eq!(
        evaluate(&c, &mut state, &online, now + Duration::from_secs(1)),
        Decision::None
    );
    assert!(state.latch);
    assert_eq!(
        evaluate(&c, &mut state, &online, now + Duration::from_secs(62)),
        Decision::Cancel {
            reason: "latch cleared after AC return and charge recovery".to_string()
        }
    );
    assert!(!state.latch);
}

#[test]
fn latch_clears_at_full_charge_with_threshold_100() {
    let now = SystemTime::now();
    let mut state = State::default();
    let mut c = cfg(Some(100), 0);
    c.latch_reset_seconds = 10;
    let on_batt = reading(Some(false), Some(true), Some(99));
    assert!(matches!(
        evaluate(&c, &mut state, &on_batt, now),
        Decision::WouldShutdown { .. }
    ));
    assert!(state.latch);
    let full = reading(Some(true), Some(false), Some(100));
    assert_eq!(
        evaluate(&c, &mut state, &full, now + Duration::from_secs(1)),
        Decision::None
    );
    assert!(state.latch);
    assert_eq!(
        evaluate(&c, &mut state, &full, now + Duration::from_secs(11)),
        Decision::Cancel {
            reason: "latch cleared after AC return and charge recovery".to_string()
        }
    );
    assert!(!state.latch);
}

#[test]
fn inconsistent_flags_do_not_trigger() {
    let now = SystemTime::now();
    let mut state = State::default();
    let d = evaluate(
        &cfg(Some(20), 0),
        &mut state,
        &reading(Some(true), Some(true), Some(10)),
        now,
    );
    assert_eq!(d, Decision::None);
    assert!(!state.latch);
}

#[test]
fn config_defaults() {
    let c = Config::default();
    assert_eq!(c.poll_interval_seconds, 5);
    assert_eq!(c.stale_after_seconds, 30);
    assert_eq!(c.shutdown_threshold_percent, None);
    assert!(c.dry_run);
    assert!(!c.enable_shutdown);
    assert!(!c.start_with_os);
    assert!(!c.start_minimized);
    assert!(c.auto_check_updates);
    assert!(c.notify_when_on_battery);
    assert!(!c.debug_logging);
    assert_eq!(c.theme, AppTheme::System);
}

#[test]
fn config_parses() {
    let text = "poll_interval_seconds = 10
stale_after_seconds = 45
shutdown_threshold_percent = 25
shutdown_delay_seconds = 30
shutdown_warning_seconds = 15
dry_run = false
enable_shutdown = true
start_with_os = true
start_minimized = true
auto_check_updates = false
notify_when_on_battery = false
debug_logging = true
theme = dark
latch_reset_seconds = 90
log_path = a.log
status_path = a.txt
";
    let c = Config::from_str(text).unwrap();
    assert_eq!(c.poll_interval_seconds, 10);
    assert_eq!(c.stale_after_seconds, 45);
    assert_eq!(c.shutdown_threshold_percent, Some(25));
    assert_eq!(c.shutdown_delay_seconds, 30);
    assert_eq!(c.shutdown_warning_seconds, 15);
    assert!(!c.dry_run);
    assert!(c.enable_shutdown);
    assert!(c.start_with_os);
    assert!(c.start_minimized);
    assert!(!c.auto_check_updates);
    assert!(!c.notify_when_on_battery);
    assert!(c.debug_logging);
    assert_eq!(c.theme, AppTheme::Dark);
    assert_eq!(c.latch_reset_seconds, 90);
    assert_eq!(c.log_path.to_str(), Some("a.log"));
    assert_eq!(c.status_path.to_str(), Some("a.txt"));
}

#[test]
fn config_accepts_legacy_start_with_windows() {
    let c = Config::from_str("start_with_windows = true\n").unwrap();
    assert!(c.start_with_os);
}

#[test]
fn config_threshold_off() {
    let c = Config::from_str("shutdown_threshold_percent = off\n").unwrap();
    assert_eq!(c.shutdown_threshold_percent, None);
}

#[test]
fn config_theme_parses_and_round_trips() {
    assert_eq!(
        Config::from_str("theme = light\n").unwrap().theme,
        AppTheme::Light
    );
    assert_eq!(
        Config::from_str("theme = System\n").unwrap().theme,
        AppTheme::System
    );
    assert!(Config::from_str("theme = blue\n").is_err());
    let dir = std::env::temp_dir().join(format!(
        "ups-monitor-theme-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ups-monitor.conf");
    let mut c = Config::default();
    c.theme = AppTheme::Dark;
    Config::save(&path, &c).unwrap();
    assert_eq!(Config::from_file(&path).unwrap().theme, AppTheme::Dark);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_notify_setting_round_trips() {
    assert!(Config::from_str("").unwrap().notify_when_on_battery);
    assert!(!Config::from_str("notify_when_on_battery = no\n")
        .unwrap()
        .notify_when_on_battery);
    let dir = std::env::temp_dir().join(format!(
        "ups-monitor-notify-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ups-monitor.conf");
    let mut c = Config::default();
    c.notify_when_on_battery = false;
    Config::save(&path, &c).unwrap();
    assert!(!Config::from_file(&path).unwrap().notify_when_on_battery);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_rejects_unknown_key() {
    assert!(Config::from_str("nonsense = 1\n").is_err());
}

#[test]
fn config_rejects_bad_threshold() {
    assert!(Config::from_str("shutdown_threshold_percent = 101\n").is_err());
}

#[test]
fn debug_logging_off_writes_no_files() {
    let dir = std::env::temp_dir().join(format!(
        "ups-monitor-debug-off-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let config = Config {
        debug_logging: false,
        log_path: dir.join("ups-monitor.log"),
        status_path: dir.join("ups-status.txt"),
        ..Config::default()
    };
    run(config, Mode::Once).unwrap();
    let names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(names.is_empty(), "unexpected files: {names:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn debug_logging_on_writes_log_and_status() {
    let dir = std::env::temp_dir().join(format!(
        "ups-monitor-debug-on-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let log_path = dir.join("ups-monitor.log");
    let status_path = dir.join("ups-status.txt");
    let config = Config {
        debug_logging: true,
        log_path: log_path.clone(),
        status_path: status_path.clone(),
        ..Config::default()
    };
    run(config, Mode::Once).unwrap();
    assert!(log_path.is_file());
    assert!(status_path.is_file());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn gui_battery_threshold_accepts_1_to_100_only() {
    assert_eq!(parse_battery_threshold("20"), Ok(20));
    assert_eq!(parse_battery_threshold(" 100 "), Ok(100));
    assert_eq!(parse_battery_threshold("1"), Ok(1));
    assert!(parse_battery_threshold("0").is_err());
    assert!(parse_battery_threshold("101").is_err());
    assert!(parse_battery_threshold("off").is_err());
    assert!(parse_battery_threshold("").is_err());
}
