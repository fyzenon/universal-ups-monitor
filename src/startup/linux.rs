//! Linux XDG autostart entry.
//!
//! The entry runs the current program with the same config file and
//! `--startup`. It uses $APPIMAGE when the program runs from an AppImage, so
//! the entry points at the AppImage file, not at the temporary mount path.

use std::path::{Path, PathBuf};

const FILE_NAME: &str = "ups-monitor.desktop";

pub fn set_enabled(enabled: bool, config_path: &Path) -> Result<(), String> {
    let path = autostart_dir()?.join(FILE_NAME);

    if !enabled {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("cannot remove {}: {e}", path.display())),
        };
    }

    let launcher = launcher_path()?;
    let config = absolute(config_path)?;
    let entry = desktop_entry(&launcher, &config)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::write(&path, entry).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn autostart_dir() -> Result<PathBuf, String> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Ok(PathBuf::from(xdg).join("autostart"));
        }
    }
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "cannot find HOME or XDG_CONFIG_HOME".to_string())?;
    Ok(PathBuf::from(home).join(".config").join("autostart"))
}

fn launcher_path() -> Result<PathBuf, String> {
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        if !appimage.is_empty() {
            let path = PathBuf::from(appimage);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    std::env::current_exe().map_err(|e| format!("cannot find the program path: {e}"))
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd =
        std::env::current_dir().map_err(|e| format!("cannot find the current folder: {e}"))?;
    Ok(cwd.join(path))
}

fn desktop_entry(exe: &Path, config: &Path) -> Result<String, String> {
    let exec = format!(
        "{} --config {} --startup",
        quote_exec_arg(exe)?,
        quote_exec_arg(config)?
    );
    Ok(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Universal UPS Monitor\n\
         Comment=Monitor a USB HID UPS\n\
         Icon=ups-monitor\n\
         Exec={exec}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    ))
}

fn quote_exec_arg(path: &Path) -> Result<String, String> {
    let text = path.to_string_lossy();
    if text.contains('\n') || text.contains('\r') {
        return Err("a startup path contains a line break".to_string());
    }

    let mut out = String::from("\"");
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            '`' => out.push_str("\\`"),
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_entry_has_required_keys() {
        let entry = desktop_entry(
            Path::new("/opt/UPS Monitor/ups-monitor"),
            Path::new("/home/me/My UPS/ups-monitor.conf"),
        )
        .unwrap();

        assert!(entry.contains("Type=Application"));
        assert!(entry.contains("Name=Universal UPS Monitor"));
        assert!(entry.contains("Terminal=false"));
        assert!(entry.contains("X-GNOME-Autostart-enabled=true"));
        assert!(entry.contains(
            "Exec=\"/opt/UPS Monitor/ups-monitor\" --config \"/home/me/My UPS/ups-monitor.conf\" --startup"
        ));
    }

    #[test]
    fn exec_quoting_escapes_specials() {
        let quoted = quote_exec_arg(Path::new("/tmp/a\"b\\c$d`e%f")).unwrap();
        assert_eq!(quoted, "\"/tmp/a\\\"b\\\\c\\$d\\`e%%f\"");
    }

    #[test]
    fn line_break_is_rejected() {
        assert!(quote_exec_arg(Path::new("/tmp/a\nb")).is_err());
        assert!(quote_exec_arg(Path::new("/tmp/a\rb")).is_err());
    }
}
