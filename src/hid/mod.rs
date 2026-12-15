#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{HidDevice, HidError};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{HidDevice, HidError};
