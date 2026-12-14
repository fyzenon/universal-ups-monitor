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
    Cancel { reason: String },
}

#[derive(Debug, Default, Clone)]
pub struct State {
    pub last_complete_read: Option<SystemTime>,
    pub latch: bool,
    pub latch_clear_since: Option<SystemTime>,
    pub pending_since: Option<SystemTime>,
}

/// Pure decision function. It never guesses: a missing AC state, a missing
/// charge, a stale reading, or inconsistent flags all block the shutdown.
pub fn evaluate(
    config: &Config,
    state: &mut State,
    reading: &Reading,
    now: SystemTime,
) -> Decision {
    let threshold = match config.shutdown_threshold_percent {
        Some(t) => t,
        None => return Decision::None,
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

/// Channel endpoints used in GUI mode.
pub struct GuiLink {
    pub snapshots: std::sync::mpsc::Sender<crate::gui::Snapshot>,
    pub commands: std::sync::mpsc::Receiver<crate::gui::Command>,
    pub shutting_down: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

pub fn run(config: Config, mode: Mode) -> Result<(), String> {
    run_with(config, mode, None)
}

pub fn run_with(config: Config, mode: Mode, gui: Option<GuiLink>) -> Result<(), String> {
    let mut config = config;
    let mut logger = Logger::new(&config.log_path)
        .map_err(|e| format!("cannot open log {}: {e}", config.log_path.display()))?;
    let mut state = State::default();
    let mut device: Option<HidDevice> = None;
    let mut last_device_info: Option<DeviceInfo> = None;
    let mut last_summary: Option<Summary> = None;
    let mut last_printed = String::new();
    let mut shutdown_pending = false;
    let mut notice: Option<String> = None;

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
            while let Ok(command) = link.commands.try_recv() {
                match command {
                    crate::gui::Command::SaveConfig(new_config) => {
                        logger.log(
                            "INFO",
                            &format!(
                                "settings saved: threshold={:?} delay={}s warning={}s dry_run={} enable_shutdown={}",
                                new_config.shutdown_threshold_percent,
                                new_config.shutdown_delay_seconds,
                                new_config.shutdown_warning_seconds,
                                new_config.dry_run,
                                new_config.enable_shutdown
                            ),
                        );
                        config = new_config;
                    }
                    crate::gui::Command::ShutdownNow => {
                        logger.log("WARN", "manual shutdown requested from the GUI");
                        let result = crate::shutdown::initiate(
                            "manual request from the UPS Monitor window",
                            config.shutdown_warning_seconds,
                        );
                        match &result {
                            Ok(()) => {
                                shutdown_pending = true;
                                state.latch = true;
                                logger.log("WARN", "shutdown request accepted");
                            }
                            Err(e) => logger.log("ERROR", &format!("shutdown failed: {e}")),
                        }
                        if result.is_ok() {
                            crate::gui::post_shutdown_done();
                        } else {
                            link.shutting_down
                                .store(false, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    crate::gui::Command::CancelShutdown => {
                        logger.log("WARN", "cancel shutdown requested from the GUI");
                        match crate::shutdown::abort() {
                            Ok(()) => {
                                shutdown_pending = false;
                                notice = Some("Shutdown cancelled.".to_string());
                                logger.log("WARN", "shutdown cancelled");
                            }
                            Err(e) => {
                                if e == "no shutdown is in progress" {
                                    shutdown_pending = false;
                                    notice = Some("No shutdown is pending.".to_string());
                                } else {
                                    notice = Some(format!("Could not cancel shutdown: {e}"));
                                }
                                logger.log("ERROR", &format!("cancel shutdown failed: {e}"));
                            }
                        }
                    }
                    crate::gui::Command::Exit => {
                        logger.log("INFO", "exit requested from the GUI");
                        return Ok(());
                    }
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

        let line = render_log_line(&reading);
        // In GUI mode, log only when something changed so the log stays small.
        if mode != Mode::Gui || line != last_printed {
            logger.log("INFO", &line);
            last_printed = line.clone();
        }
        if mode == Mode::Test || mode == Mode::Once {
            println!("{} {}", now_string(false), line);
        }

        let decision = evaluate(&config, &mut state, &reading, now);

        let status = render_status(&config, &state, &reading, &read_state);
        if let Err(e) = write_status(&config.status_path, &status) {
            logger.log(
                "WARN",
                &format!("cannot write status {}: {e}", config.status_path.display()),
            );
        }

        let summary = reading.summary();
        if last_summary != Some(summary) {
            logger.log(
                "INFO",
                &format!("summary changed: {:?} -> {:?}", last_summary, summary),
            );
            if mode == Mode::Monitor {
                println!("{} summary={} ({})", now_string(false), summary, read_state);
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
                        logger.log("WARN", "shutdown request accepted");
                    }
                    Err(e) => logger.log("ERROR", &format!("shutdown failed: {e}")),
                }
            }
            Decision::Cancel { reason } => {
                logger.log("INFO", &format!("shutdown cancelled: {reason}"));
            }
            Decision::None => {}
        }

        if let Some(link) = gui.as_ref() {
            let auto_shutdown = config.shutdown_threshold_percent.is_some()
                && config.enable_shutdown
                && !config.dry_run;
            let connected = read_state == "OK";
            let tray = crate::gui::tray_state(connected, auto_shutdown);
            let _ = link.snapshots.send(crate::gui::Snapshot {
                reading: reading.clone(),
                read_state: read_state.clone(),
                latch: state.latch,
                auto_shutdown,
                tray,
                shutdown_pending,
                notice: notice.take(),
            });
        }

        if mode == Mode::Once {
            break;
        }
        match gui.as_ref() {
            Some(link) => sleep_interruptible(
                Duration::from_secs(config.poll_interval_seconds),
                &link.stop,
            ),
            None => std::thread::sleep(Duration::from_secs(config.poll_interval_seconds)),
        }
    }

    Ok(())
}

fn sleep_interruptible(total: Duration, stop: &std::sync::atomic::AtomicBool) {
    let step = Duration::from_millis(100);
    let mut left = total;
    while !left.is_zero() {
        if stop.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let d = left.min(step);
        std::thread::sleep(d);
        left -= d;
    }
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
    std::fs::rename(&tmp, path)?;
    Ok(())
}
