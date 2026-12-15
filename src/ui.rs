//! Types shared by the Windows and Linux GUIs.

use std::sync::{Mutex, OnceLock};

use crate::config::Config;
use crate::model::Reading;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayState {
    NotConnected,
    AutoOff,
    Good,
}

impl TrayState {
    pub fn label(self) -> &'static str {
        match self {
            Self::NotConnected => "UPS not connected",
            Self::AutoOff => "Auto-shutdown off",
            Self::Good => "Everything good",
        }
    }
}

/// Pick the tray color from the two facts that matter.
pub fn tray_state(connected: bool, auto_shutdown: bool) -> TrayState {
    if !connected {
        TrayState::NotConnected
    } else if auto_shutdown {
        TrayState::Good
    } else {
        TrayState::AutoOff
    }
}

/// What the monitor sends to the GUI.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub reading: Reading,
    pub read_state: String,
    pub latch: bool,
    pub auto_shutdown: bool,
    pub tray: TrayState,
    pub shutdown_pending: bool,
    pub notice: Option<String>,
}

/// What the GUI sends to the monitor.
#[derive(Debug, Clone)]
pub enum Command {
    SaveConfig(Config),
    ShutdownNow,
    CancelShutdown,
    Exit,
}

/// Wake the Windows GUI after a shutdown request. The Linux GUI reads the
/// next snapshot instead.
pub fn post_shutdown_done() {
    #[cfg(windows)]
    crate::gui::post_shutdown_done();
}

static SNAPSHOT_WAKE: OnceLock<Mutex<Option<Box<dyn Fn() + Send + Sync>>>> = OnceLock::new();

/// Register a callback that wakes the GUI when a new snapshot is ready.
pub fn set_snapshot_wake(wake: Box<dyn Fn() + Send + Sync>) {
    let lock = SNAPSHOT_WAKE.get_or_init(|| Mutex::new(None));
    if let Ok(mut slot) = lock.lock() {
        *slot = Some(wake);
    }
}

/// Wake the GUI so a new snapshot appears at once, not on the next timer tick.
pub fn post_snapshot_ready() {
    #[cfg(windows)]
    crate::gui::post_snapshot_ready();
    if let Some(lock) = SNAPSHOT_WAKE.get() {
        if let Ok(slot) = lock.lock() {
            if let Some(wake) = slot.as_ref() {
                wake();
            }
        }
    }
}
