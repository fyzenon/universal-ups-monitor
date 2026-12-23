//! Current-user Windows startup entry.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const APPROVED_RUN_KEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
const VALUE_NAME: &str = "UPS Monitor";

/// Seconds after the Windows shell starts within which Windows runs the logon
/// startup entries. A launch inside this window that matches a startup entry
/// counts as a logon launch even when the entry is an old form without
/// `--startup`.
const LOGON_WINDOW_SECONDS: u64 = 180;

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
/// repairs a stale path or an old entry without `--startup`, and does not
/// change the Task Manager approval flag. Old PowerShell or script wrapper
/// entries for this app are removed.
pub fn refresh(config_path: &Path) -> Result<(), String> {
    let command = command_for_current_program(config_path)?;
    write_value(RUN_KEY, VALUE_NAME, &command)?;
    remove_legacy_wrappers(RUN_KEY)
}

/// True when this process looks like a launch by a Windows startup entry, even
/// when the entry is an old form without `--startup`.
///
/// Windows starts Run entries and Startup folder items through the shell
/// (explorer.exe) right after logon. A launch counts as a startup launch when:
///
/// - the current command line matches a Run entry for this executable and
///   that entry has arguments (a double-click has no such arguments), or
/// - the current command line and a Run entry for this executable have no
///   arguments, and the process started just after the shell started, or
/// - a Startup folder item points to this executable, and the process started
///   just after the shell started.
///
/// When the shell start time is not available (for example with a non-Explorer
/// shell), only the exact Run-entry match counts.
pub fn launched_from_startup_entry() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let entries = run_commands(RUN_KEY).unwrap_or_default();
    let evidence = LaunchEvidence {
        run_entry_match: match_run_entries(&exe, &args, &entries),
        startup_folder_has_entry: startup_folder_has_entry(&exe),
        seconds_after_shell_start: seconds_after_shell_start(),
    };
    is_startup_launch(&evidence)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunEntryMatch {
    /// No Run entry matches this command line.
    None,
    /// A Run entry for this executable has the same arguments as this process.
    Exact,
    /// A Run entry for this executable and this process both have no arguments.
    Bare,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LaunchEvidence {
    run_entry_match: RunEntryMatch,
    startup_folder_has_entry: bool,
    seconds_after_shell_start: Option<u64>,
}

fn is_startup_launch(evidence: &LaunchEvidence) -> bool {
    if evidence.run_entry_match == RunEntryMatch::Exact {
        return true;
    }
    let near_logon = evidence
        .seconds_after_shell_start
        .map(|seconds| seconds <= LOGON_WINDOW_SECONDS)
        .unwrap_or(false);
    if !near_logon {
        return false;
    }
    evidence.run_entry_match == RunEntryMatch::Bare || evidence.startup_folder_has_entry
}

fn match_run_entries(exe: &Path, args: &[String], entries: &[String]) -> RunEntryMatch {
    let args = normalized_args(args);
    let mut best = RunEntryMatch::None;
    for entry in entries {
        let Some((program, entry_args)) = entry_program_and_args(entry) else {
            continue;
        };
        if !same_exe(exe, &program) {
            continue;
        }
        if normalized_args(&entry_args) != args {
            continue;
        }
        if args.is_empty() {
            best = RunEntryMatch::Bare;
        } else {
            return RunEntryMatch::Exact;
        }
    }
    best
}

fn normalized_args(args: &[String]) -> Vec<String> {
    args.iter().map(|arg| arg.to_lowercase()).collect()
}

fn entry_program_and_args(command: &str) -> Option<(PathBuf, Vec<String>)> {
    let tokens = split_command_line(command);
    let program = tokens.first()?;
    Some((PathBuf::from(program), tokens[1..].to_vec()))
}

/// Split a Windows command line into arguments, with quoted paths and
/// arguments kept as single tokens.
fn split_command_line(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_arg = false;
    let mut in_quotes = false;
    let mut backslashes = 0usize;
    for ch in line.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
            }
            '"' => {
                let pairs = backslashes / 2;
                current.extend(std::iter::repeat('\\').take(pairs));
                let escaped = backslashes % 2 == 1;
                backslashes = 0;
                in_arg = true;
                if escaped {
                    current.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ' ' | '\t' if !in_quotes => {
                current.extend(std::iter::repeat('\\').take(backslashes));
                backslashes = 0;
                if in_arg {
                    args.push(std::mem::take(&mut current));
                    in_arg = false;
                }
            }
            other => {
                current.extend(std::iter::repeat('\\').take(backslashes));
                backslashes = 0;
                in_arg = true;
                current.push(other);
            }
        }
    }
    current.extend(std::iter::repeat('\\').take(backslashes));
    if in_arg {
        args.push(current);
    }
    args
}

fn same_exe(a: &Path, b: &Path) -> bool {
    normalize_path(a) == normalize_path(b)
}

fn normalize_path(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_string_lossy().replace('/', "\\");
    let text = text.strip_prefix("\\\\?\\").unwrap_or(&text);
    text.trim_end_matches('\\').to_lowercase()
}

fn run_commands(key_path: &str) -> Result<Vec<String>, String> {
    Ok(run_values(key_path)?.into_iter().map(|(_, command)| command).collect())
}

fn startup_folder_has_entry(exe: &Path) -> bool {
    let exe_path = normalize_path(exe);
    let exe_name = exe
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut dirs = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(
            PathBuf::from(appdata)
                .join("Microsoft\\Windows\\Start Menu\\Programs\\Startup"),
        );
    }
    if let Some(programdata) = std::env::var_os("ProgramData") {
        dirs.push(
            PathBuf::from(programdata)
                .join("Microsoft\\Windows\\Start Menu\\Programs\\StartUp"),
        );
    }
    dirs.iter()
        .any(|dir| folder_has_startup_entry(dir, &exe_path, &exe_name))
}

fn folder_has_startup_entry(dir: &Path, exe_path: &str, exe_name: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !exe_name.is_empty() && name == exe_name {
            return true;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if bytes.len() > 1024 * 1024 {
            continue;
        }
        if bytes_contain_path(&bytes, exe_path) {
            return true;
        }
    }
    false
}

fn bytes_contain_path(bytes: &[u8], path_lower: &str) -> bool {
    let ascii = path_lower.as_bytes();
    if ascii.len() >= 4
        && bytes
            .windows(ascii.len())
            .any(|window| window.eq_ignore_ascii_case(ascii))
    {
        return true;
    }
    let wide: Vec<u16> = path_lower.encode_utf16().collect();
    if wide.len() < 4 || bytes.len() < wide.len() * 2 {
        return false;
    }
    for start in 0..=(bytes.len() - wide.len() * 2) {
        let mut matched = true;
        for (index, expected) in wide.iter().enumerate() {
            let at = start + index * 2;
            let raw = u16::from_le_bytes([bytes[at], bytes[at + 1]]);
            let unit = if (u16::from(b'A')..=u16::from(b'Z')).contains(&raw) {
                raw + 32
            } else {
                raw
            };
            if unit != *expected {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

fn seconds_after_shell_start() -> Option<u64> {
    unsafe {
        let shell = GetShellWindow();
        if shell.is_null() {
            return None;
        }
        let mut shell_pid = 0u32;
        GetWindowThreadProcessId(shell, &mut shell_pid);
        if shell_pid == 0 {
            return None;
        }
        let shell_process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, shell_pid);
        if shell_process.is_null() {
            return None;
        }
        let mut shell_creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut unused = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let shell_ok = GetProcessTimes(
            shell_process,
            &mut shell_creation,
            &mut unused,
            &mut unused,
            &mut unused,
        );
        CloseHandle(shell_process);
        if shell_ok == 0 {
            return None;
        }
        let mut own_creation = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut unused_own = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        if GetProcessTimes(
            GetCurrentProcess(),
            &mut own_creation,
            &mut unused_own,
            &mut unused_own,
            &mut unused_own,
        ) == 0
        {
            return None;
        }
        let shell_ticks = filetime_ticks(shell_creation);
        let own_ticks = filetime_ticks(own_creation);
        Some(own_ticks.saturating_sub(shell_ticks) / 10_000_000)
    }
}

fn filetime_ticks(time: FILETIME) -> u64 {
    ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64
}

fn run_values(key_path: &str) -> Result<Vec<(String, String)>, String> {
    unsafe {
        let mut key: HKEY = null_mut();
        let subkey = wide(key_path);
        let status = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut key);
        if status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND {
            return Ok(Vec::new());
        }
        if status != 0 {
            return Err(format!(
                "cannot open the current-user startup key (Windows error {status})"
            ));
        }

        let mut values = Vec::new();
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
            if ty != REG_SZ && ty != REG_EXPAND_SZ {
                index += 1;
                continue;
            }
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let byte_len = (data_len as usize).min(data_buf.len());
            let units: Vec<u16> = data_buf[..byte_len - byte_len % 2]
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .collect();
            let len = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
            let command = String::from_utf16_lossy(&units[..len]);
            values.push((name, command));
            index += 1;
        }
        RegCloseKey(key);
        Ok(values)
    }
}

fn remove_legacy_wrappers(key_path: &str) -> Result<(), String> {
    let values = run_values(key_path)?;
    for (name, command) in values {
        if name.eq_ignore_ascii_case(VALUE_NAME) || !is_legacy_wrapper(&command) {
            continue;
        }
        delete_value(key_path, &name)?;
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
    fn command_line_splitting_follows_windows_quoting() {
        assert_eq!(split_command_line(""), Vec::<String>::new());
        assert_eq!(
            split_command_line(
                r#""C:\Program Files\UPS\ups-monitor.exe" --config "C:\Users\me\My UPS\ups-monitor.conf" --startup"#
            ),
            vec![
                r"C:\Program Files\UPS\ups-monitor.exe",
                "--config",
                r"C:\Users\me\My UPS\ups-monitor.conf",
                "--startup",
            ]
        );
        assert_eq!(
            split_command_line(r#"C:\ups-monitor.exe --config C:\ups-monitor.conf"#),
            vec![
                r"C:\ups-monitor.exe",
                "--config",
                r"C:\ups-monitor.conf",
            ]
        );
        assert_eq!(
            split_command_line(r#""C:\a b\tool.exe" "say \"hi\"""#),
            vec![r"C:\a b\tool.exe", r#"say "hi""#]
        );
        assert_eq!(
            split_command_line(r#"tool.exe C:\dir\ "two  spaces""#),
            vec!["tool.exe", r"C:\dir\", "two  spaces"]
        );
    }

    #[test]
    fn run_entry_match_finds_old_entry_without_startup() {
        let exe = Path::new(r"C:\Users\me\UPS\ups-monitor.exe");
        let entries = vec![
            r#""C:\Users\me\UPS\ups-monitor.exe" --config "C:\Users\me\UPS\ups-monitor.conf""#
                .to_string(),
            r#""C:\Program Files\Other\other.exe" --startup"#.to_string(),
        ];
        let old_args = vec![
            "--config".to_string(),
            r"C:\Users\me\UPS\ups-monitor.conf".to_string(),
        ];
        let new_args = vec![
            "--config".to_string(),
            r"C:\Users\me\UPS\ups-monitor.conf".to_string(),
            "--startup".to_string(),
        ];
        assert_eq!(
            match_run_entries(exe, &old_args, &entries),
            RunEntryMatch::Exact
        );
        assert_eq!(
            match_run_entries(exe, &new_args, &entries),
            RunEntryMatch::None
        );
        assert_eq!(
            match_run_entries(exe, &[], &entries),
            RunEntryMatch::None
        );
        assert_eq!(
            match_run_entries(exe, &["--startup".to_string()], &entries),
            RunEntryMatch::None
        );
    }

    #[test]
    fn bare_entry_and_startup_folder_need_the_logon_window() {
        let bare = LaunchEvidence {
            run_entry_match: RunEntryMatch::Bare,
            startup_folder_has_entry: false,
            seconds_after_shell_start: Some(5),
        };
        assert!(is_startup_launch(&bare));
        assert!(!is_startup_launch(&LaunchEvidence {
            seconds_after_shell_start: Some(600),
            ..bare
        }));
        assert!(!is_startup_launch(&LaunchEvidence {
            seconds_after_shell_start: None,
            ..bare
        }));

        let folder = LaunchEvidence {
            run_entry_match: RunEntryMatch::None,
            startup_folder_has_entry: true,
            seconds_after_shell_start: Some(20),
        };
        assert!(is_startup_launch(&folder));
        assert!(!is_startup_launch(&LaunchEvidence {
            seconds_after_shell_start: Some(181),
            ..folder
        }));

        let exact = LaunchEvidence {
            run_entry_match: RunEntryMatch::Exact,
            startup_folder_has_entry: false,
            seconds_after_shell_start: None,
        };
        assert!(is_startup_launch(&exact));

        let direct = LaunchEvidence {
            run_entry_match: RunEntryMatch::None,
            startup_folder_has_entry: false,
            seconds_after_shell_start: Some(1),
        };
        assert!(!is_startup_launch(&direct));
    }

    #[test]
    fn startup_folder_entry_matches_exe_path_or_name() {
        let dir = std::env::temp_dir().join(format!(
            "ups-monitor-startup-folder-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = r"C:\Users\me\UPS\ups-monitor.exe";
        let exe_path = exe.to_lowercase();
        let exe_name = "ups-monitor.exe";
        assert!(!folder_has_startup_entry(&dir, &exe_path, exe_name));

        let link = dir.join("UPS.lnk");
        let mut bytes = vec![0u8; 24];
        for unit in exe.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&link, &bytes).unwrap();
        assert!(folder_has_startup_entry(&dir, &exe_path, exe_name));
        std::fs::remove_file(&link).unwrap();

        let script = dir.join("start.cmd");
        std::fs::write(&script, format!("start \"\" \"{exe}\" --config conf\r\n")).unwrap();
        assert!(folder_has_startup_entry(&dir, &exe_path, exe_name));
        std::fs::remove_file(&script).unwrap();

        let copied = dir.join("UPS-MONITOR.EXE");
        std::fs::write(&copied, b"not really an exe").unwrap();
        assert!(folder_has_startup_entry(&dir, &exe_path, exe_name));
        std::fs::remove_file(&copied).unwrap();

        let other = dir.join("notes.txt");
        std::fs::write(&other, "nothing here").unwrap();
        assert!(!folder_has_startup_entry(&dir, &exe_path, exe_name));
        std::fs::remove_file(&other).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn path_comparison_ignores_case_and_slashes() {
        assert!(same_exe(
            Path::new(r"C:\Users\me\UPS\ups-monitor.exe"),
            Path::new(r"c:/users/ME/ups/ups-monitor.exe")
        ));
        assert!(!same_exe(
            Path::new(r"C:\Users\me\UPS\ups-monitor.exe"),
            Path::new(r"C:\Users\me\UPS\ups-monitor-old.exe")
        ));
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
