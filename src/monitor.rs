use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::config::Config;
use crate::hid::{HidDevice, HidError};
use crate::logging::{now_string, Logger};
use crate::model::{format_runtime, DeviceInfo, Field, Reading, Summary};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Test,
    Monitor,
    Once,
    Gui,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    None,
    WouldShutdown { reason: String },
    Shutdown { reason: String },
    CancelAutoShutdown { reason: String },
    Cancel { reason: String },
}

#[derive(Debug, Default, Clone)]
pub struct State {
    pub last_complete_read: Option<SystemTime>,
    pub latch: bool,
    pub latch_clear_since: Option<SystemTime>,
    pub pending_since: Option<SystemTime>,
    pub auto_shutdown_pending: bool,
}

/// Pure decision function. It never guesses: a missing AC state, a missing
/// charge, a stale reading, or inconsistent flags all block the shutdown.
pub fn evaluate(
    config: &Config,
    state: &mut State,
    reading: &Reading,
    now: SystemTime,
) -> Decision {
    if state.auto_shutdown_pending && reading.ac_present.value() == Some(true) {
        state.auto_shutdown_pending = false;
        return Decision::CancelAutoShutdown {
            reason: "AC present".to_string(),
        };
    }

    let threshold = match config.shutdown_threshold_percent {
        Some(t) => t,
        None => return cancel_if_pending(state, "automatic shutdown disabled"),
    };

    if reading.is_complete() {
        state.last_complete_read = Some(now);
    }

    let stale = match state.last_complete_read {
        Some(t) => now
            .duration_since(t)
            .map(|d| d.as_secs() > config.stale_after_seconds)
            .unwrap_or(true),
        None => true,
    };
    if stale {
        return cancel_if_pending(state, "stale reading");
    }

    let ac = match reading.ac_present.value() {
        Some(v) => v,
        None => return cancel_if_pending(state, "AC state unavailable"),
    };
    let charge = match reading.charge_percent.value() {
        Some(v) => v,
        None => return cancel_if_pending(state, "charge unavailable"),
    };

    if reading.summary() == Summary::Inconsistent {
        return cancel_if_pending(state, "inconsistent AC/discharging flags");
    }

    if ac {
        if state.latch {
            let recovery_target = threshold.saturating_add(5).min(100);
            let recovered = if recovery_target >= 100 {
                charge >= 100
            } else {
                charge > recovery_target
            };
            if recovered {
                let since = *state.latch_clear_since.get_or_insert(now);
                if now
                    .duration_since(since)
                    .map(|d| d.as_secs() >= config.latch_reset_seconds)
                    .unwrap_or(false)
                {
                    state.latch = false;
                    state.latch_clear_since = None;
                    return Decision::Cancel {
                        reason: "latch cleared after AC return and charge recovery".to_string(),
                    };
                }
            } else {
                state.latch_clear_since = None;
            }
        }
        return cancel_if_pending(state, "AC present");
    }

    state.latch_clear_since = None;
    if state.latch {
        return Decision::None;
    }
    if charge > threshold {
        return cancel_if_pending(state, "charge above threshold");
    }

    let pending = match state.pending_since {
        Some(t) => t,
        None => {
            if config.shutdown_delay_seconds == 0 {
                now
            } else {
                state.pending_since = Some(now);
                return Decision::None;
            }
        }
    };
    let elapsed = now.duration_since(pending).map(|d| d.as_secs()).unwrap_or(0);
    if elapsed < config.shutdown_delay_seconds {
        return Decision::None;
    }

    state.pending_since = None;
    state.latch = true;
    let reason = format!("on battery, charge {charge}% <= threshold {threshold}%");
    if config.enable_shutdown && !config.dry_run {
        Decision::Shutdown { reason }
    } else {
        Decision::WouldShutdown { reason }
    }
}

fn cancel_if_pending(state: &mut State, reason: &str) -> Decision {
    if state.pending_since.take().is_some() {
        Decision::Cancel {
            reason: reason.to_string(),
        }
    } else {
        Decision::None
    }
}

/// Test and one-shot modes are read-only: they report what would happen but
/// never start or cancel a real shutdown.
pub fn evaluate_for_mode(
    mode: Mode,
    config: &Config,
    state: &mut State,
    reading: &Reading,
    now: SystemTime,
) -> Decision {
    if matches!(mode, Mode::Test | Mode::Once) {
        let mut read_only = config.clone();
        read_only.enable_shutdown = false;
        read_only.dry_run = true;
        evaluate(&read_only, state, reading, now)
    } else {
        evaluate(config, state, reading, now)
    }
}

fn send_gui_snapshot(
    gui: Option<&GuiLink>,
    config: &Config,
    state: &State,
    reading: &Reading,
    read_state: &str,
    shutdown_pending: bool,
    notice: &mut Option<String>,
) {
    let Some(link) = gui else {
        return;
    };
    let auto_shutdown = config.shutdown_threshold_percent.is_some()
        && config.enable_shutdown
        && !config.dry_run;
    let connected = read_state == "OK";
    let tray = crate::ui::tray_state(connected, auto_shutdown);
    let _ = link.snapshots.send(crate::ui::Snapshot {
        reading: reading.clone(),
        read_state: read_state.to_string(),
        latch: state.latch,
        auto_shutdown,
        tray,
        shutdown_pending,
        notice: notice.take(),
    });
    crate::ui::post_snapshot_ready();
}

/// Channel endpoints used in GUI mode.
pub struct GuiLink {
    pub snapshots: std::sync::mpsc::Sender<crate::ui::Snapshot>,
    pub commands: std::sync::mpsc::Receiver<crate::ui::Command>,
    pub shutting_down: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub fn run(config: Config, mode: Mode) -> Result<(), String> {
    run_with(config, mode, None)
}

pub fn run_with(config: Config, mode: Mode, gui: Option<GuiLink>) -> Result<(), String> {
    let mut config = config;
    let mut logger = Logger::new(&config.log_path, config.debug_logging)
        .map_err(|e| format!("cannot open log {}: {e}", config.log_path.display()))?;
    let mut state = State::default();
    let mut device: Option<HidDevice> = None;
    let mut last_device_info: Option<DeviceInfo> = None;
    let mut last_summary: Option<Summary> = None;
    let mut last_printed = String::new();
    let mut shutdown_pending = false;
    let mut notice: Option<String> = None;
    let mut last_reading: Option<Reading> = None;
    let mut last_read_state = String::new();
    let mut pending_command: Option<crate::ui::Command> = None;

    logger.log(
        "INFO",
        &format!(
            "starting mode={mode:?} poll={}s stale={}s threshold={:?} delay={}s warning={}s dry_run={} enable_shutdown={}",
            config.poll_interval_seconds,
            config.stale_after_seconds,
            config.shutdown_threshold_percent,
            config.shutdown_delay_seconds,
            config.shutdown_warning_seconds,
            config.dry_run,
            config.enable_shutdown
        ),
    );

    loop {
        if let Some(link) = gui.as_ref() {
            if link.stop.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }
            let mut processed_command = false;
            loop {
                let command = match pending_command.take() {
                    Some(command) => command,
                    None => match link.commands.try_recv() {
                        Ok(command) => command,
                        Err(_) => break,
                    },
                };
                processed_command = true;
                match command {
                    crate::ui::Command::SaveConfig(mut new_config) => {
                        if new_config.debug_logging != config.debug_logging {
                            if let Err(e) = logger.set_enabled(new_config.debug_logging) {
                                new_config.debug_logging = false;
                                notice = Some(format!("Could not enable debug logging: {e}"));
                            }
                        }
                        config = new_config;
                        logger.log(
                            "INFO",
                            &format!(
                                "settings saved: threshold={:?} delay={}s warning={}s dry_run={} enable_shutdown={} notify_when_on_battery={} debug_logging={}",
                                config.shutdown_threshold_percent,
                                config.shutdown_delay_seconds,
                                config.shutdown_warning_seconds,
                                config.dry_run,
                                config.enable_shutdown,
                                config.notify_when_on_battery,
                                config.debug_logging
                            ),
                        );
                    }
                    crate::ui::Command::ShutdownNow => {
                        logger.log("WARN", "manual shutdown requested from the GUI");
                        let result = crate::shutdown::initiate(
                            "manual request from the UPS Monitor window",
                            config.shutdown_warning_seconds,
                        );
                        match &result {
                            Ok(()) => {
                                shutdown_pending = true;
                                state.latch = true;
                                state.auto_shutdown_pending = false;
                                logger.log("WARN", "shutdown request accepted");
                            }
                            Err(e) => {
                                logger.log("ERROR", &format!("shutdown failed: {e}"));
                                notice = Some(format!("Could not shut down: {e}"));
                            }
                        }
                        if result.is_ok() {
                            crate::ui::post_shutdown_done();
                        } else {
                            link.shutting_down
                                .store(false, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    crate::ui::Command::CancelShutdown => {
                        logger.log("WARN", "cancel shutdown requested from the GUI");
                        match crate::shutdown::abort() {
                            Ok(()) => {
                                shutdown_pending = false;
                                state.auto_shutdown_pending = false;
                                notice = Some("Shutdown cancelled.".to_string());
                                logger.log("WARN", "shutdown cancelled");
                            }
                            Err(e) => {
                                if e == "no shutdown is in progress" {
                                    shutdown_pending = false;
                                    state.auto_shutdown_pending = false;
                                    notice = Some("No shutdown is pending.".to_string());
                                } else {
                                    notice = Some(format!("Could not cancel shutdown: {e}"));
                                }
                                logger.log("ERROR", &format!("cancel shutdown failed: {e}"));
                            }
                        }
                    }
                    crate::ui::Command::Exit => {
                        logger.log("INFO", "exit requested from the GUI");
                        return Ok(());
                    }
                }
            }
            if processed_command {
                if let Some(reading) = last_reading.as_ref() {
                    send_gui_snapshot(
                        gui.as_ref(),
                        &config,
                        &state,
                        reading,
                        &last_read_state,
                        shutdown_pending,
                        &mut notice,
                    );
                }
            }
        }

        let now = SystemTime::now();

        let mut read_result: Option<Result<Reading, HidError>> = None;
        if let Some(dev) = device.as_ref() {
            read_result = Some(dev.read());
        }

        let reading = match read_result {
            Some(Ok(r)) => r,
            Some(Err(e)) => {
                logger.log("WARN", &format!("read failed: {e}"));
                device = None;
                let info = last_device_info
                    .clone()
                    .unwrap_or_else(|| DeviceInfo::unknown("device not found"));
                Reading::unavailable(info, &format!("{e}"))
            }
            None => match HidDevice::open() {
                Ok(dev) => {
                    let info = dev.info().clone();
                    logger.log(
                        "INFO",
                        &format!("connected: {} path={}", info.label(), info.path),
                    );
                    last_device_info = Some(info);
                    match dev.read() {
                        Ok(r) => {
                            device = Some(dev);
                            r
                        }
                        Err(e) => {
                            logger.log("WARN", &format!("read after open failed: {e}"));
                            let info = dev.info().clone();
                            Reading::unavailable(info, &format!("{e}"))
                        }
                    }
                }
                Err(e) => {
                    let info = last_device_info
                        .clone()
                        .unwrap_or_else(|| DeviceInfo::unknown("device not found"));
                    Reading::unavailable(info, &format!("{e}"))
                }
            },
        };

        if reading.is_complete() {
            state.last_complete_read = Some(now);
        }

        let read_state = match state.last_complete_read {
            None => format!(
                "UNAVAILABLE (no complete read yet: {})",
                reading
                    .ac_present
                    .reason()
                    .or_else(|| reading.charge_percent.reason())
                    .unwrap_or("required reading unavailable")
            ),
            Some(t) => {
                let age = now.duration_since(t).map(|d| d.as_secs()).unwrap_or(0);
                if age > config.stale_after_seconds {
                    format!(
                        "STALE (last complete read {age} s ago; limit {} s)",
                        config.stale_after_seconds
                    )
                } else if reading.is_complete() {
                    "OK".to_string()
                } else {
                    format!(
                        "UNAVAILABLE ({})",
                        reading
                            .ac_present
                            .reason()
                            .or_else(|| reading.charge_percent.reason())
                            .unwrap_or("required reading unavailable")
                    )
                }
            }
        };

        if mode == Mode::Test || mode == Mode::Once {
            let line = render_log_line(&reading);
            println!("{} {}", now_string(false), line);
            logger.log("INFO", &line);
        } else if logger.is_enabled() {
            let line = render_log_line(&reading);
            // In GUI mode, log only when something changed so the log stays small.
            if mode != Mode::Gui || line != last_printed {
                logger.log("INFO", &line);
                last_printed = line.clone();
            }
        }

        let decision = evaluate_for_mode(mode, &config, &mut state, &reading, now);

        if config.debug_logging && logger.is_enabled() {
            let status = render_status(&config, &state, &reading, &read_state);
            if let Err(e) = write_status(&config.status_path, &status) {
                logger.log(
                    "WARN",
                    &format!("cannot write status {}: {e}", config.status_path.display()),
                );
            }
        }

        let summary = reading.summary();
        if last_summary != Some(summary) {
            let previous_summary = last_summary;
            logger.log(
                "INFO",
                &format!("summary changed: {:?} -> {:?}", last_summary, summary),
            );
            if mode == Mode::Monitor {
                println!("{} summary={} ({})", now_string(false), summary, read_state);
            }
            if mode == Mode::Gui
                && gui.is_some()
                && crate::notify::should_notify_on_battery(
                    previous_summary,
                    summary,
                    config.notify_when_on_battery,
                )
            {
                crate::notify::on_battery();
            }
            last_summary = Some(summary);
        }

        match decision {
            Decision::WouldShutdown { reason } => {
                logger.log("WARN", &format!("DRY RUN: would shut down: {reason}"));
                if mode == Mode::Test || mode == Mode::Monitor {
                    println!("{} DRY RUN: would shut down: {reason}", now_string(false));
                }
            }
            Decision::Shutdown { reason } => {
                logger.log("WARN", &format!("SHUTDOWN: {reason}"));
                match crate::shutdown::initiate(&reason, config.shutdown_warning_seconds) {
                    Ok(()) => {
                        shutdown_pending = true;
                        state.auto_shutdown_pending = true;
                        logger.log("WARN", "shutdown request accepted");
                    }
                    Err(e) => {
                        logger.log("ERROR", &format!("shutdown failed: {e}"));
                        notice = Some(format!("Could not shut down: {e}"));
                    }
                }
            }
            Decision::CancelAutoShutdown { reason } => {
                logger.log(
                    "WARN",
                    &format!("automatic shutdown cancel requested: {reason}"),
                );
                match crate::shutdown::abort() {
                    Ok(()) => {
                        shutdown_pending = false;
                        notice = Some("Shutdown cancelled: AC power returned.".to_string());
                        logger.log("WARN", "automatic shutdown cancelled");
                    }
                    Err(e) if e == "no shutdown is in progress" => {
                        shutdown_pending = false;
                        notice = Some("Shutdown cancelled: AC power returned.".to_string());
                        logger.log("WARN", "automatic shutdown was no longer pending");
                    }
                    Err(e) => {
                        state.auto_shutdown_pending = true;
                        logger.log(
                            "ERROR",
                            &format!("could not cancel automatic shutdown: {e}"),
                        );
                    }
                }
            }
            Decision::Cancel { reason } => {
                logger.log("INFO", &format!("shutdown cancelled: {reason}"));
            }
            Decision::None => {}
        }

        last_reading = Some(reading.clone());
        last_read_state = read_state.clone();
        send_gui_snapshot(
            gui.as_ref(),
            &config,
            &state,
            &reading,
            &read_state,
            shutdown_pending,
            &mut notice,
        );

        if mode == Mode::Once {
            break;
        }
        if let Some(link) = gui.as_ref() {
            let deadline =
                std::time::Instant::now() + Duration::from_secs(config.poll_interval_seconds);
            loop {
                if link.stop.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok(());
                }
                let now = std::time::Instant::now();
                if now >= deadline {
                    break;
                }
                // Sleep until the next poll or a GUI command, so idle wakeups
                // happen once per poll instead of many times per second.
                match link.commands.recv_timeout(deadline - now) {
                    Ok(command) => {
                        pending_command = Some(command);
                        break;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Ok(());
                    }
                }
            }
        } else {
            std::thread::sleep(Duration::from_secs(config.poll_interval_seconds));
        }
    }

    Ok(())
}

fn render_status(config: &Config, state: &State, reading: &Reading, read_state: &str) -> String {
    let mut out = String::new();
    out.push_str("UPS Monitor status\n");
    out.push_str(&format!("Updated: {}\n", now_string(false)));
    out.push_str(&format!("Device: {}\n", reading.device.label()));
    if !reading.device.path.is_empty() {
        out.push_str(&format!("Device path: {}\n", reading.device.path));
    }
    out.push_str(&format!("Read: {read_state}\n"));
    out.push_str(&format!("Summary: {}\n", reading.summary()));
    out.push_str(&field_line("AC present", &reading.ac_present, |v| {
        if v { "yes".to_string() } else { "no".to_string() }
    }));
    out.push('\n');
    out.push_str(&field_line("On battery", &reading.on_battery, |v| {
        if v { "yes".to_string() } else { "no".to_string() }
    }));
    out.push('\n');
    out.push_str(&field_line("Battery charge", &reading.charge_percent, |v| {
        format!("{v}%")
    }));
    out.push('\n');
    out.push_str(&field_line(
        "Remaining runtime",
        &reading.runtime_seconds,
        format_runtime,
    ));
    out.push('\n');
    out.push_str(&field_line("Input voltage", &reading.input_voltage, |v| {
        format!("{v} V")
    }));
    out.push('\n');
    out.push_str(&field_line("Output voltage", &reading.output_voltage, |v| {
        format!("{v} V")
    }));
    out.push('\n');
    out.push_str(&field_line("Load", &reading.load_percent, |v| {
        format!("{v}%")
    }));
    out.push('\n');
    out.push_str(&format!("Shutdown: {}\n", shutdown_description(config)));
    out.push_str(&format!(
        "Dry run: {}\n",
        if config.dry_run { "yes" } else { "no" }
    ));
    out.push_str(&format!(
        "Latch: {}\n",
        if state.latch { "engaged" } else { "not engaged" }
    ));
    out
}

fn render_log_line(reading: &Reading) -> String {
    let ac = field_short(&reading.ac_present, |v| {
        if v { "present".to_string() } else { "absent".to_string() }
    });
    let ob = field_short(&reading.on_battery, |v| {
        if v { "yes".to_string() } else { "no".to_string() }
    });
    let charge = field_short(&reading.charge_percent, |v| format!("{v}%"));
    let runtime = field_short(&reading.runtime_seconds, |v| format!("{v}s"));
    let input = field_short(&reading.input_voltage, |v| format!("{v}V"));
    let output = field_short(&reading.output_voltage, |v| format!("{v}V"));
    let load = field_short(&reading.load_percent, |v| format!("{v}%"));
    format!(
        "device=\"{}\" ac={ac} on_battery={ob} charge={charge} runtime={runtime} input={input} output={output} load={load} summary={} | ac_src={} charge_src={} runtime_src={}",
        reading.device.product,
        reading.summary(),
        reading.ac_present.source().unwrap_or("n/a"),
        reading.charge_percent.source().unwrap_or("n/a"),
        reading.runtime_seconds.source().unwrap_or("n/a"),
    )
}

fn field_line<T: Copy>(label: &str, field: &Field<T>, fmt: impl Fn(T) -> String) -> String {
    match field {
        Field::Available { value, source } => format!("{label}: {} [{source}]", fmt(*value)),
        Field::Unavailable { reason } => format!("{label}: unavailable ({reason})"),
    }
}

fn field_short<T: Copy>(field: &Field<T>, fmt: impl Fn(T) -> String) -> String {
    match field {
        Field::Available { value, .. } => fmt(*value),
        Field::Unavailable { reason } => format!("unavailable({reason})"),
    }
}

fn shutdown_description(config: &Config) -> String {
    match config.shutdown_threshold_percent {
        None => "disabled (threshold not set)".to_string(),
        Some(t) => format!(
            "threshold {}%, delay {} s, warning {} s, real shutdown {}",
            t,
            config.shutdown_delay_seconds,
            config.shutdown_warning_seconds,
            if config.enable_shutdown && !config.dry_run {
                "ENABLED"
            } else {
                "disabled"
            }
        ),
    }
}

fn write_status(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(ac: bool, charge: u8) -> Reading {
        Reading {
            device: DeviceInfo::unknown("test"),
            read_at: SystemTime::now(),
            ac_present: Field::available(ac, "test"),
            on_battery: Field::available(!ac, "test"),
            charge_percent: Field::available(charge, "test"),
            runtime_seconds: Field::unavailable("missing"),
            input_voltage: Field::unavailable("missing"),
            output_voltage: Field::unavailable("missing"),
            load_percent: Field::unavailable("missing"),
        }
    }

    #[test]
    fn test_and_once_modes_never_request_a_real_shutdown() {
        let config = Config {
            shutdown_threshold_percent: Some(20),
            enable_shutdown: true,
            dry_run: false,
            ..Config::default()
        };
        config.validate().unwrap();
        let now = SystemTime::now();
        let low = reading(false, 10);

        for mode in [Mode::Test, Mode::Once] {
            let mut state = State::default();
            assert!(matches!(
                evaluate_for_mode(mode, &config, &mut state, &low, now),
                Decision::WouldShutdown { .. }
            ));
        }
        for mode in [Mode::Monitor, Mode::Gui] {
            let mut state = State::default();
            assert!(matches!(
                evaluate_for_mode(mode, &config, &mut state, &low, now),
                Decision::Shutdown { .. }
            ));
        }
    }

    #[test]
    fn disabling_threshold_cancels_pending_delay() {
        let now = SystemTime::now();
        let mut state = State::default();
        let low = reading(false, 10);
        assert_eq!(
            evaluate(&Config { shutdown_threshold_percent: Some(20), shutdown_delay_seconds: 60, ..Config::default() }, &mut state, &low, now),
            Decision::None
        );
        assert!(state.pending_since.is_some());
        let disabled = Config { shutdown_threshold_percent: None, shutdown_delay_seconds: 60, ..Config::default() };
        assert_eq!(
            evaluate(&disabled, &mut state, &low, now + Duration::from_secs(1)),
            Decision::Cancel { reason: "automatic shutdown disabled".to_string() }
        );
        assert!(state.pending_since.is_none());
    }
}
