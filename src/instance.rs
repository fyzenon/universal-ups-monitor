//! One running UPS Monitor instance per user session.

#[cfg(windows)]
mod platform {
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, HANDLE};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    const MUTEX_NAME: &str = "Local\\ups-monitor-single-instance";

    pub struct Guard {
        handle: HANDLE,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    pub fn acquire() -> Result<Option<Guard>, String> {
        unsafe {
            let name = wide(MUTEX_NAME);
            SetLastError(0);
            let handle = CreateMutexW(null(), 0, name.as_ptr());
            if handle.is_null() {
                return Err(format!(
                    "cannot create the single-instance lock (Windows error {})",
                    GetLastError()
                ));
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                return Ok(None);
            }
            Ok(Some(Guard { handle }))
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fs::{File, OpenOptions};
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;
    use std::path::PathBuf;

    pub struct Guard {
        _file: File,
    }

    pub fn acquire() -> Result<Option<Guard>, String> {
        let path = lock_path();
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("cannot open the single-instance lock {}: {e}", path.display()))?;
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(Some(Guard { _file: file }));
        }
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock
            || error.raw_os_error() == Some(libc::EWOULDBLOCK)
        {
            return Ok(None);
        }
        Err(format!(
            "cannot lock the single-instance file {}: {error}",
            path.display()
        ))
    }

    fn lock_path() -> PathBuf {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let uid = unsafe { libc::geteuid() };
        dir.join(format!("ups-monitor-{uid}.lock"))
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    pub struct Guard;

    pub fn acquire() -> Result<Option<Guard>, String> {
        Ok(Some(Guard))
    }
}

pub use platform::{acquire, Guard};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_instance_is_rejected() {
        let first = acquire().expect("first acquire").expect("first guard");
        assert!(acquire().expect("second acquire check").is_none());
        drop(first);
        let second = acquire().expect("third acquire").expect("third guard");
        drop(second);
    }
}
