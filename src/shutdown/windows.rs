//! Graceful Windows shutdown through InitiateSystemShutdownExW.
//!
//! This is only called when the config has both `enable_shutdown = true` and
//! `dry_run = false`, and the monitor has a fresh, complete reading that is
//! below the threshold. The call needs SeShutdownPrivilege. Interactive users
//! usually have it; if not, the call fails and the error is logged.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, LUID};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows_sys::Win32::System::Shutdown::{
    AbortSystemShutdownW, InitiateSystemShutdownExW, SHTDN_REASON_MAJOR_POWER,
    SHTDN_REASON_MINOR_ENVIRONMENT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

const ERROR_NOT_ALL_ASSIGNED: u32 = 1300;
const ERROR_NO_SHUTDOWN_IN_PROGRESS: u32 = 1116;

pub fn initiate(reason: &str, warning_seconds: u64) -> Result<(), String> {
    enable_shutdown_privilege()?;

    let timeout = warning_seconds.min(3600) as u32;
    let message = format!(
        "UPS battery is low. Windows will shut down in {timeout} seconds. Reason: {reason}"
    );
    let message_wide = to_wide(&message);
    let reason_code = SHTDN_REASON_MAJOR_POWER | SHTDN_REASON_MINOR_ENVIRONMENT;

    let ok = unsafe {
        InitiateSystemShutdownExW(
            null(),
            message_wide.as_ptr(),
            timeout,
            0, // do not force applications closed
            0, // do not reboot after shutdown
            reason_code,
        )
    };
    if ok == 0 {
        return Err(format!(
            "InitiateSystemShutdownExW failed (Windows error {})",
            unsafe { GetLastError() }
        ));
    }
    Ok(())
}

/// Cancel a pending Windows shutdown. This is the same operation as
/// `shutdown /a`.
pub fn abort() -> Result<(), String> {
    enable_shutdown_privilege()?;
    let ok = unsafe { AbortSystemShutdownW(null()) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_NO_SHUTDOWN_IN_PROGRESS {
            return Err("no shutdown is in progress".to_string());
        }
        return Err(format!(
            "AbortSystemShutdownW failed (Windows error {code})"
        ));
    }
    Ok(())
}

fn enable_shutdown_privilege() -> Result<(), String> {
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        ) == 0
        {
            return Err(format!(
                "OpenProcessToken failed (Windows error {})",
                GetLastError()
            ));
        }

        let mut luid: LUID = std::mem::zeroed();
        let name = to_wide("SeShutdownPrivilege");
        if LookupPrivilegeValueW(null(), name.as_ptr(), &mut luid) == 0 {
            let code = GetLastError();
            CloseHandle(token);
            return Err(format!(
                "LookupPrivilegeValueW(SeShutdownPrivilege) failed (Windows error {code})"
            ));
        }

        let mut tp: TOKEN_PRIVILEGES = std::mem::zeroed();
        tp.PrivilegeCount = 1;
        tp.Privileges[0].Luid = luid;
        tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;

        let ok = AdjustTokenPrivileges(token, 0, &tp, 0, null_mut(), null_mut());
        let code = GetLastError();
        CloseHandle(token);

        if ok == 0 {
            return Err(format!(
                "AdjustTokenPrivileges failed (Windows error {code})"
            ));
        }
        if code == ERROR_NOT_ALL_ASSIGNED {
            return Err(
                "SeShutdownPrivilege is not assigned to this process; run as administrator"
                    .to_string(),
            );
        }
        Ok(())
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
