#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::set_enabled;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::set_enabled;
