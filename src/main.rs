#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;

use ups_monitor::config::Config;
use ups_monitor::monitor::{run, run_with, GuiLink, Mode};
use ups_monitor::ui::{Command, Snapshot};

static CONSOLE_AVAILABLE: AtomicBool = AtomicBool::new(true);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(windows)]
    {
        if let Some(code) = ups_monitor::update::run_update_helper(&args) {
            std::process::exit(code);
        }
        init_windows_console(&args);
    }
    if let Err(e) = real_main(args) {
        if CONSOLE_AVAILABLE.load(Ordering::SeqCst) {
            eprintln!("ups-monitor: {e}");
        } else {
            #[cfg(windows)]
            ups_monitor::gui::show_error(&e);
            #[cfg(target_os = "linux")]
            eprintln!("ups-monitor: {e}");
        }
        std::process::exit(1);
    }
}

fn real_main(args: Vec<String>) -> Result<(), String> {
    let mut config_path: Option<PathBuf> = None;
    let mut log_path: Option<PathBuf> = None;
    let mut status_path: Option<PathBuf> = None;
    let mut interval: Option<u64> = None;
    let mut mode = Mode::Gui;
    let mut startup_launch = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                print_usage();
                return Ok(());
            }
            "--version" | "-V" => {
                println!("Universal UPS Monitor {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--test" => mode = Mode::Test,
            "--once" => mode = Mode::Once,
            "--gui" | "--tray" => mode = Mode::Gui,
            "--startup" => startup_launch = true,
            "--monitor" => mode = Mode::Monitor,
            "--config" => {
                i += 1;
                config_path = Some(PathBuf::from(
                    args.get(i).ok_or("--config needs a path")?,
                ));
            }
            "--log" => {
                i += 1;
                log_path = Some(PathBuf::from(args.get(i).ok_or("--log needs a path")?));
            }
            "--status" => {
                i += 1;
                status_path = Some(PathBuf::from(
                    args.get(i).ok_or("--status needs a path")?,
                ));
            }
            "--interval" => {
                i += 1;
                let value = args.get(i).ok_or("--interval needs a number of seconds")?;
                interval = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| "--interval must be a whole number of seconds")?,
                );
            }
            other => return Err(format!("unknown argument: {other} (use --help)")),
        }
        i += 1;
    }

    let _instance = match ups_monitor::instance::acquire()? {
        Some(guard) => guard,
        None => {
            eprintln!("ups-monitor is already running");
            // A second logon launch (for example a Run entry plus a Startup
            // folder item) must not show the window of the hidden instance.
            #[cfg(windows)]
            if mode == Mode::Gui
                && !(startup_launch || ups_monitor::startup::launched_from_startup_entry())
            {
                ups_monitor::gui::activate_existing();
            }
            return Ok(());
        }
    };

    #[cfg(windows)]
    ups_monitor::update::cleanup_stale_update_dirs();

    let config_path = config_path.unwrap_or_else(|| PathBuf::from("ups-monitor.conf"));
    let mut config = Config::load_optional(&config_path)?;
    // Relative log and status paths belong to the config file, not to the
    // process working directory. This keeps the startup entry stable.
    if let Some(dir) = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        if config.log_path.is_relative() {
            config.log_path = dir.join(&config.log_path);
        }
        if config.status_path.is_relative() {
            config.status_path = dir.join(&config.status_path);
        }
    }
    if let Some(p) = log_path {
        config.log_path = p;
    }
    if let Some(p) = status_path {
        config.status_path = p;
    }
    if let Some(s) = interval {
        config.poll_interval_seconds = s;
    }
    if config.poll_interval_seconds == 0 {
        return Err("poll interval must be at least 1 second".to_string());
    }

    if mode != Mode::Gui {
        println!("ups-monitor {}", env!("CARGO_PKG_VERSION"));
        println!("Mode: {mode:?}");
        if config.debug_logging {
            println!("Debug logging: on");
            println!("Log: {}", config.log_path.display());
            println!("Status: {}", config.status_path.display());
        } else {
            println!("Debug logging: off (no log or status files are written)");
        }
        println!(
            "Poll: {} s, stale after {} s",
            config.poll_interval_seconds, config.stale_after_seconds
        );
        println!("Shutdown: {}", shutdown_banner(&config, mode));
        return run(config, mode);
    }

    // GUI mode: the monitor runs on a worker thread, the GUI owns the main thread.
    // The Windows build uses the GUI subsystem, so no console window exists.
    #[cfg(windows)]
    CONSOLE_AVAILABLE.store(false, Ordering::SeqCst);
    let (snapshot_tx, snapshot_rx) = channel::<Snapshot>();
    let (command_tx, command_rx) = channel::<Command>();
    let shutting_down = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));

    let worker_config = config.clone();
    let worker_shutting_down = shutting_down.clone();
    let worker_stop = stop.clone();
    let worker = std::thread::spawn(move || {
        let link = GuiLink {
            snapshots: snapshot_tx,
            commands: command_rx,
            shutting_down: worker_shutting_down,
            stop: worker_stop,
        };
        run_with(worker_config, Mode::Gui, Some(link))
    });

    #[cfg(windows)]
    let gui_result = ups_monitor::gui::run(
        config,
        config_path,
        command_tx,
        snapshot_rx,
        shutting_down,
        startup_launch,
    );
    #[cfg(target_os = "linux")]
    let gui_result = ups_monitor::linux_gui::run(
        config,
        config_path,
        command_tx,
        snapshot_rx,
        shutting_down,
        startup_launch,
    );
    // The GUI closed: tell the worker to stop and wait for it.
    stop.store(true, Ordering::SeqCst);
    let worker_result = worker
        .join()
        .map_err(|_| "the monitor thread panicked".to_string())?;
    gui_result?;
    worker_result
}

fn shutdown_banner(config: &Config, mode: Mode) -> String {
    if matches!(mode, Mode::Test | Mode::Once) {
        return "read-only (test and once never shut down)".to_string();
    }
    if config.shutdown_threshold_percent.is_none() {
        "disabled (threshold not set)".to_string()
    } else if config.enable_shutdown && !config.dry_run {
        "REAL SHUTDOWN ENABLED".to_string()
    } else if config.dry_run {
        "dry run".to_string()
    } else {
        "disabled (enable_shutdown = false)".to_string()
    }
}

#[cfg(windows)]
fn init_windows_console(args: &[String]) {
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
        STD_OUTPUT_HANDLE,
    };

    let mut cli = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                i += 2;
                continue;
            }
            "--gui" | "--tray" | "--startup" => {}
            _ => cli = true,
        }
        i += 1;
    }
    if !cli {
        CONSOLE_AVAILABLE.store(false, Ordering::SeqCst);
        return;
    }

    unsafe fn open_device(name: &str) -> HANDLE {
        let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    }

    unsafe fn open_output() -> HANDLE {
        let handle = open_device("CONOUT$");
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            open_device("NUL")
        } else {
            handle
        }
    }

    unsafe {
        let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
        let stderr = GetStdHandle(STD_ERROR_HANDLE);
        let stdout_ok = !stdout.is_null() && stdout != INVALID_HANDLE_VALUE;
        let stderr_ok = !stderr.is_null() && stderr != INVALID_HANDLE_VALUE;
        if !stdout_ok || !stderr_ok {
            AttachConsole(ATTACH_PARENT_PROCESS);
            if !stdout_ok {
                let handle = open_output();
                if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                    SetStdHandle(STD_OUTPUT_HANDLE, handle);
                }
            }
            if !stderr_ok {
                let handle = open_output();
                if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                    SetStdHandle(STD_ERROR_HANDLE, handle);
                }
            }
        }
    }
    CONSOLE_AVAILABLE.store(true, Ordering::SeqCst);
}

fn print_usage() {
    println!(
        "Universal UPS Monitor {} - USB HID UPS monitor

Usage:
  ups-monitor [--config PATH] [--startup] [--test | --once | --monitor] [--interval SECONDS] [--log PATH] [--status PATH]

Modes:
  (default)   GUI window and tray icon
  --gui       same as the default
  --tray      same as the default
  --monitor   headless background monitor; writes status and log files when debug logging is on
  --test      print readings every interval (read-only test)
  --once      print one reading and exit (read-only)

Options:
  --config PATH   config file (default: ups-monitor.conf if present)
  --startup       used by the startup entry; hides the window only when start_with_os and start_minimized are on (an old startup entry without it is detected too)
  --interval N    poll interval in seconds (overrides config)
  --log PATH      log file path, used when debug logging is on (overrides config)
  --status PATH   status file path, used when debug logging is on (overrides config)
  -h, --help      show this help
  -V, --version   show the app version

Real shutdown is off by default. Set enable_shutdown = true and dry_run = false
to enable it. Test and once modes never start a real shutdown. See README.md.",
        env!("CARGO_PKG_VERSION")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutdown_banner_reports_read_only_modes() {
        let config = Config {
            shutdown_threshold_percent: Some(20),
            enable_shutdown: true,
            dry_run: false,
            ..Config::default()
        };
        assert_eq!(
            shutdown_banner(&config, Mode::Test),
            "read-only (test and once never shut down)"
        );
        assert_eq!(
            shutdown_banner(&config, Mode::Once),
            "read-only (test and once never shut down)"
        );
        assert_eq!(shutdown_banner(&config, Mode::Monitor), "REAL SHUTDOWN ENABLED");
    }

    #[test]
    fn shutdown_banner_reports_config_states() {
        let mut config = Config::default();
        assert_eq!(
            shutdown_banner(&config, Mode::Monitor),
            "disabled (threshold not set)"
        );
        config.shutdown_threshold_percent = Some(20);
        config.enable_shutdown = false;
        config.dry_run = false;
        assert_eq!(
            shutdown_banner(&config, Mode::Monitor),
            "disabled (enable_shutdown = false)"
        );
        config.enable_shutdown = true;
        config.dry_run = true;
        assert_eq!(shutdown_banner(&config, Mode::Monitor), "dry run");
    }
}