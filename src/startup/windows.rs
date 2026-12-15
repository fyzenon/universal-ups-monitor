//! Current-user Windows startup entry.

use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "UPS Monitor";

/// Add or remove the current-user startup entry.
///
/// The entry runs this executable with the same config file. This changes
/// only HKEY_CURRENT_USER; it needs no administrator rights.
pub fn set_enabled(enabled: bool, config_path: &Path) -> Result<(), String> {
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        let subkey = wide(RUN_KEY);
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        );
        if status != 0 {
            return Err(format!(
                "cannot open the current-user startup key (Windows error {status})"
            ));
        }

        let result = if enabled {
            let command = command_for_current_program(config_path)?;
            let data = wide(&command);
            let status = RegSetValueExW(
                key,
                wide(VALUE_NAME).as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                (data.len() * 2) as u32,
            );
            if status == 0 {
                Ok(())
            } else {
                Err(format!(
                    "cannot write the current-user startup entry (Windows error {status})"
                ))
            }
        } else {
            let status = RegDeleteValueW(key, wide(VALUE_NAME).as_ptr());
            if status == 0 || status == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!(
                    "cannot remove the current-user startup entry (Windows error {status})"
                ))
            }
        };

        RegCloseKey(key);
        result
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
        "\"{}\" --config \"{}\"",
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

    #[test]
    fn startup_command_quotes_paths() {
        let command = command_for(
            Path::new(r"C:\Program Files\UPS\ups-monitor.exe"),
            Path::new(r"C:\Users\me\ups-monitor.conf"),
        );
        assert_eq!(
            command,
            "\"C:\\Program Files\\UPS\\ups-monitor.exe\" --config \"C:\\Users\\me\\ups-monitor.conf\""
        );
    }
}
