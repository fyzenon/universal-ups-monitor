//! Types shared by the Windows and Linux GUIs.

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
