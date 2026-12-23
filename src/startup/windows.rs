//! Current-user Windows startup entry.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APPROVED_RUN_KEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
const VALUE_NAME: &str = "UPS Monitor";

/// Add or remove the current-user startup entry.
///
/// The entry runs this executable with the same config file and `--startup`.
/// This changes only HKEY_CURRENT_USER; it needs no administrator rights. The GUI calls
/// this only when its startup checkbox changes. Removing the entry also
/// removes the Task Manager approval flag, so Windows does not keep showing a
/// stale startup item. Enabling resets the approval flag. Task Manager can
/// still enable or disable the existing entry later.
pub fn set_enabled(enabled: bool, config_path: &Path) -> Result<(), String> {
    if enabled {
        let command = command_for_current_program(config_path)?;
        write_value(RUN_KEY, VALUE_NAME, &command)?;
        remove_legacy_wrappers(RUN_KEY)?;
        delete_value(APPROVED_RUN_KEY, VALUE_NAME)?;
    } else {
        delete_value(RUN_KEY, VALUE_NAME)?;
        delete_value(APPROVED_RUN_KEY, VALUE_NAME)?;
    }
    Ok(())
}

/// Keep the current-user Run entry pointed at this executable and config.
///
/// This runs at GUI startup when the config has `start_with_os = true`. It
/// repairs a stale path after the program folder moves without changing the
/// Task Manager approval flag. Old PowerShell or script wrapper entries for
/// this app are removed.
pub fn refresh(config_path: &Path) -> Result<(), String> {
    let command = command_for_current_program(config_path)?;
    write_value(RUN_KEY, VALUE_NAME, &command)?;
    remove_legacy_wrappers(RUN_KEY)
}

fn remove_legacy_wrappers(key_path: &str) -> Result<(), String> {
    unsafe {
        let mut key: HKEY = null_mut();
        let subkey = wide(key_path);
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_READ | KEY_SET_VALUE,
            &mut key,
        );
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            return Ok(());
        }
        if status != 0 {
            return Err(format!(
                "cannot open the current-user startup key (Windows error {status})"
            ));
        }

        let mut index = 0u32;
        loop {
            let mut name_buf = [0u16; 1024];
            let mut name_len = name_buf.len() as u32;
            let mut data_buf = [0u8; 16384];
            let mut data_len = data_buf.len() as u32;
            let mut ty = 0u32;
            let status = RegEnumValueW(
                key,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                null(),
                &mut ty,
                data_buf.as_mut_ptr(),
                &mut data_len,
            );
            if status == ERROR_NO_MORE_ITEMS {
                break;
            }
            if status != 0 {
                index += 1;
                continue;
            }
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            if name.eq_ignore_ascii_case(VALUE_NAME) || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
                index += 1;
                continue;
            }
            let byte_len = (data_len as usize).min(data_buf.len());
            let units: Vec<u16> = data_buf[..byte_len - byte_len % 2]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let len = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
            let command = String::from_utf16_lossy(&units[..len]);
            if is_legacy_wrapper(&command) {
                let wide_name = wide(&name);
                let status = RegDeleteValueW(key, wide_name.as_ptr());
                if status != 0 && status != ERROR_FILE_NOT_FOUND {
                    RegCloseKey(key);
                    return Err(format!(
                        "cannot remove the old startup entry {name} (Windows error {status})"
                    ));
                }
                continue;
            }
            index += 1;
        }
        RegCloseKey(key);
    }
    Ok(())
}

fn is_legacy_wrapper(command: &str) -> bool {
    let command = command.to_ascii_lowercase();
    let mentions_app = command.contains("ups-monitor") || command.contains("ups monitor");
    let uses_wrapper = command.contains("powershell")
        || command.contains("pwsh")
        || command.contains("wscript")
        || command.contains("cscript")
        || command.contains("cmd.exe")
        || command.contains("cmd /c")
        || command.contains(".ps1")
        || command.contains(".vbs")
        || command.contains(".cmd")
        || command.contains(".bat");
    mentions_app && uses_wrapper
}

fn write_value(key_path: &str, value_name: &str, value: &str) -> Result<(), String> {
    unsafe {
        let mut key: HKEY = null_mut();
        let subkey = wide(key_path);
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        );
        if status != 0 {
            return Err(format!(
                "cannot open the current-user startup key (Windows error {status})"
            ));
        }

        let name = wide(value_name);
        let data = wide(value);
        let status = RegSetValueExW(
            key,
            name.as_ptr(),
            0,
            REG_SZ,
            data.as_ptr() as *const u8,
            (data.len() * 2) as u32,
        );
        RegCloseKey(key);
        if status == 0 {
            Ok(())
        } else {
            Err(format!(
                "cannot write the current-user startup entry (Windows error {status})"
            ))
        }
    }
}

fn delete_value(key_path: &str, value_name: &str) -> Result<(), String> {
    unsafe {
        let mut key: HKEY = null_mut();
        let subkey = wide(key_path);
        let status = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_SET_VALUE, &mut key);
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            return Ok(());
        }
        if status != 0 {
            return Err(format!(
                "cannot open the startup registry key {key_path} (Windows error {status})"
            ));
        }

        let name = wide(value_name);
        let status = RegDeleteValueW(key, name.as_ptr());
        RegCloseKey(key);
        if status == 0 || status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!(
                "cannot remove the current-user startup entry (Windows error {status})"
            ))
        }
    }
}

fn command_for_current_program(config_path: &Path) -> Result<String, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot find the program path: {e}"))?;
    let config = absolute(config_path)?;
    Ok(command_for(&exe, &config))
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir()
        .map_err(|e| format!("cannot find the current folder: {e}"))?;
    Ok(cwd.join(path))
}

fn command_for(exe: &Path, config: &Path) -> String {
    format!(
        "\"{}\" --config \"{}\" --startup",
        exe.display(),
        config.display()
    )
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyW, RegQueryValueExW, KEY_READ,
    };

    #[test]
    fn startup_command_quotes_paths() {
        let command = command_for(
            Path::new(r"C:\Program Files\UPS\ups-monitor.exe"),
            Path::new(r"C:\Users\me\ups-monitor.conf"),
        );
        assert_eq!(
            command,
            "\"C:\\Program Files\\UPS\\ups-monitor.exe\" --config \"C:\\Users\\me\\ups-monitor.conf\" --startup"
        );
    }

    #[test]
    fn legacy_wrapper_detection() {
        assert!(is_legacy_wrapper(
            "powershell.exe -File C:\\Users\\me\\ups-monitor.ps1"
        ));
        assert!(is_legacy_wrapper(
            "wscript.exe \"C:\\Users\\me\\ups-monitor.vbs\""
        ));
        assert!(!is_legacy_wrapper(
            "\"C:\\Users\\me\\ups-monitor.exe\" --config \"C:\\Users\\me\\ups-monitor.conf\" --startup"
        ));
        assert!(!is_legacy_wrapper(
            "powershell.exe -File C:\\Users\\me\\other.ps1"
        ));
        assert!(!is_legacy_wrapper(
            "powershell.exe -File C:\\Users\\me\\notes.ps1"
        ));
    }

    #[test]
    fn removes_legacy_wrapper_values() {
        let key = format!("Software\\UpsMonitorTest-{}-legacy", std::process::id());
        unsafe {
            write_value(
                &key,
                "ups-monitor",
                "powershell.exe -File C:\\Temp\\ups-monitor.ps1",
            )
            .unwrap();
            write_value(
                &key,
                "UPS Monitor Script",
                "wscript.exe C:\\Temp\\ups-monitor.vbs",
            )
            .unwrap();
            write_value(&key, "Unrelated", "powershell.exe -File other.ps1").unwrap();
            write_value(
                &key,
                VALUE_NAME,
                "\"C:\\Temp\\ups-monitor.exe\" --config \"C:\\Temp\\ups-monitor.conf\" --startup",
            )
            .unwrap();

            remove_legacy_wrappers(&key).unwrap();

            assert_eq!(read_value(&key, "ups-monitor"), None);
            assert_eq!(read_value(&key, "UPS Monitor Script"), None);
            assert_eq!(
                read_value(&key, "Unrelated").as_deref(),
                Some("powershell.exe -File other.ps1")
            );
            assert!(read_value(&key, VALUE_NAME).is_some());

            for name in ["Unrelated", VALUE_NAME] {
                delete_value(&key, name).unwrap();
            }
            let subkey = wide(&key);
            assert_eq!(RegDeleteKeyW(HKEY_CURRENT_USER, subkey.as_ptr()), 0);
        }
    }

    #[test]
    fn startup_value_writes_and_removes() {
        let key = format!("Software\\UpsMonitorTest-{}", std::process::id());
        let name = "TestEntry";
        let command = "\"test.exe\" --config \"test.conf\"";
        unsafe {
            write_value(&key, name, command).unwrap();
            assert_eq!(read_value(&key, name).as_deref(), Some(command));
            delete_value(&key, name).unwrap();
            assert_eq!(read_value(&key, name), None);
            delete_value(&key, name).unwrap();
            let subkey = wide(&key);
            assert_eq!(RegDeleteKeyW(HKEY_CURRENT_USER, subkey.as_ptr()), 0);
        }
    }

    unsafe fn read_value(key_path: &str, value_name: &str) -> Option<String> {
        let mut key: HKEY = null_mut();
        let subkey = wide(key_path);
        let status = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key);
        if status != 0 {
            return None;
        }
        let name = wide(value_name);
        let mut buf = [0u16; 512];
        let mut size = (buf.len() * 2) as u32;
        let mut ty = 0u32;
        let status = RegQueryValueExW(
            key,
            name.as_ptr(),
            null_mut(),
            &mut ty,
            buf.as_mut_ptr() as *mut u8,
            &mut size,
        );
        RegCloseKey(key);
        if status != 0 || ty != REG_SZ || size < 2 {
            return None;
        }
        let len = (size as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..len.min(buf.len())]))
    }
}
