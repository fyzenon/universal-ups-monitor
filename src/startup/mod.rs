#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{launched_from_startup_entry, refresh, set_enabled};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::set_enabled;

use std::sync::atomic::{AtomicBool, Ordering};

/// Hide the window only when a startup entry launched the app (the `--startup`
/// flag, or a launch the app recognized as coming from a Windows startup
/// entry) and the config asks for a hidden start. A direct launch always shows
/// the window.
pub fn should_start_hidden(
    launched_by_startup: bool,
    start_with_os: bool,
    start_minimized: bool,
) -> bool {
    launched_by_startup && start_with_os && start_minimized
}

static STARTED_HIDDEN: AtomicBool = AtomicBool::new(false);
static WINDOW_SHOWN: AtomicBool = AtomicBool::new(false);

/// Record how this process started: hidden in the tray or with a window.
pub fn set_started_hidden(hidden: bool) {
    STARTED_HIDDEN.store(hidden, Ordering::SeqCst);
    WINDOW_SHOWN.store(!hidden, Ordering::SeqCst);
}

/// Record that the main window is now visible. An update restart then shows it.
pub fn mark_window_shown() {
    WINDOW_SHOWN.store(true, Ordering::SeqCst);
}

/// True when an update restart must keep `--startup` so the app stays hidden.
pub fn restart_keeps_startup(started_hidden: bool, window_shown: bool) -> bool {
    started_hidden && !window_shown
}

/// Remove `--startup` from restart arguments unless the hidden start is still
/// active. Add `--startup` when the app started hidden without the flag (for
/// example from an old startup entry) so the restarted app stays hidden too.
/// A window that the user opened stays visible after an update.
pub fn filter_restart_args(args: &[String], keep_startup: bool) -> Vec<String> {
    let mut out: Vec<String> = args
        .iter()
        .filter(|arg| keep_startup || arg.as_str() != "--startup")
        .cloned()
        .collect();
    if keep_startup && !out.iter().any(|arg| arg == "--startup") {
        out.push("--startup".to_string());
    }
    out
}

/// Arguments for the restarted app after an update.
pub fn restart_args(args: &[String]) -> Vec<String> {
    let keep = restart_keeps_startup(
        STARTED_HIDDEN.load(Ordering::SeqCst),
        WINDOW_SHOWN.load(Ordering::SeqCst),
    );
    filter_restart_args(args, keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_only_for_the_startup_entry_with_both_settings_on() {
        assert!(should_start_hidden(true, true, true));
        assert!(!should_start_hidden(false, true, true));
        assert!(!should_start_hidden(true, false, true));
        assert!(!should_start_hidden(true, true, false));
    }

    #[test]
    fn restart_keeps_startup_flag_only_while_hidden() {
        let args = vec![
            "--config".to_string(),
            "my conf".to_string(),
            "--startup".to_string(),
        ];
        assert_eq!(filter_restart_args(&args, true), args);
        assert_eq!(
            filter_restart_args(&args, false),
            vec!["--config".to_string(), "my conf".to_string()]
        );
        assert!(restart_keeps_startup(true, false));
        assert!(!restart_keeps_startup(true, true));
        assert!(!restart_keeps_startup(false, false));
    }

    #[test]
    fn restart_adds_startup_flag_when_hidden_without_it() {
        let args = vec![
            "--config".to_string(),
            "C:\\Users\\me\\ups-monitor.conf".to_string(),
        ];
        assert_eq!(
            filter_restart_args(&args, true),
            vec![
                "--config".to_string(),
                "C:\\Users\\me\\ups-monitor.conf".to_string(),
                "--startup".to_string()
            ]
        );
        assert_eq!(filter_restart_args(&args, false), args);
    }
}
