//! GitHub release checks and self-update helpers.
//!
//! Updates are downloaded from the latest GitHub release. A small platform
//! helper waits for this process to exit, applies the new files, and starts
//! the app again. The GUI only shows a short status line in the update section.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;
#[cfg(any(windows, test))]
use std::time::{SystemTime, UNIX_EPOCH};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

const RELEASES_LATEST_URL: &str =
    "https://api.github.com/repos/fyzenon/universal-ups-monitor/releases/latest";

#[cfg(windows)]
const ASSET_NAME: &str = "ups-monitor-windows-x64.zip";
#[cfg(target_os = "linux")]
const ASSET_NAME: &str = "ups-monitor-x86_64.AppImage";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateEvent {
    UpToDate,
    UpdateAvailable(ReleaseInfo),
    Restarting(ReleaseInfo),
    Error(String),
}

/// Background update worker. Checks and downloads run off the GUI thread.
pub struct UpdateHandle {
    requests: Sender<()>,
    events: Receiver<UpdateEvent>,
}

impl UpdateHandle {
    pub fn spawn() -> Self {
        let (requests, request_rx) = mpsc::channel::<()>();
        let (event_tx, events) = mpsc::channel::<UpdateEvent>();
        std::thread::spawn(move || {
            while request_rx.recv().is_ok() {
                let event = match check_latest() {
                    Ok(Some(info)) => {
                        let _ = event_tx.send(UpdateEvent::UpdateAvailable(info.clone()));
                        crate::ui::post_snapshot_ready();
                        match prepare_update(&info) {
                            Ok(prepared) => match prepared.launch() {
                                Ok(()) => UpdateEvent::Restarting(info),
                                Err(e) => UpdateEvent::Error(e),
                            },
                            Err(e) => UpdateEvent::Error(e),
                        }
                    }
                    Ok(None) => UpdateEvent::UpToDate,
                    Err(e) => UpdateEvent::Error(e),
                };
                let _ = event_tx.send(event);
                crate::ui::post_snapshot_ready();
            }
        });
        Self { requests, events }
    }

    pub fn check(&self) {
        let _ = self.requests.send(());
    }

    pub fn try_recv(&self) -> Option<UpdateEvent> {
        self.events.try_recv().ok()
    }
}

pub fn check_latest() -> Result<Option<ReleaseInfo>, String> {
    let text = download_to_string(RELEASES_LATEST_URL)?;
    let info = parse_release_json(&text)?;
    Ok(if is_newer(&info.version, CURRENT_VERSION) {
        Some(info)
    } else {
        None
    })
}

fn parse_release_json(json: &str) -> Result<ReleaseInfo, String> {
    let tag = json_field(json, "tag_name")
        .ok_or_else(|| "the release has no version tag".to_string())?;
    let version = clean_version(&tag)
        .ok_or_else(|| format!("the release version is not valid: {tag}"))?;
    let download_url = find_asset_url(json, ASSET_NAME)
        .ok_or_else(|| format!("the release has no {ASSET_NAME} download"))?;
    Ok(ReleaseInfo {
        version,
        download_url,
    })
}

fn clean_version(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    let version = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    parse_version(version)?;
    Some(version.to_string())
}

fn parse_version(text: &str) -> Option<Vec<u64>> {
    let trimmed = text.trim();
    let version = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if version.is_empty() {
        return None;
    }
    let parts = version
        .split('.')
        .map(|part| part.parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(latest), Some(current)) = (parse_version(latest), parse_version(current)) else {
        return false;
    };
    let count = latest.len().max(current.len());
    for index in 0..count {
        let a = latest.get(index).copied().unwrap_or(0);
        let b = current.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    false
}

fn json_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = json.find(&needle)?;
    let rest = &json[start + needle.len()..];
    let after_colon = rest.trim_start().strip_prefix(':')?;
    string_value(after_colon).map(|(value, _)| value)
}

fn string_value(rest: &str) -> Option<(String, usize)> {
    let trimmed = rest.trim_start();
    let skipped = rest.len() - trimmed.len();
    let mut chars = trimmed.strip_prefix('"')?.char_indices();
    let base = skipped + 1;
    let mut out = String::new();
    while let Some((offset, ch)) = chars.next() {
        match ch {
            '"' => return Some((out, base + offset + 1)),
            '\\' => {
                let (_, escaped) = chars.next()?;
                match escaped {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000c}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let mut hex = String::new();
                        for _ in 0..4 {
                            hex.push(chars.next()?.1);
                        }
                        if let Ok(code) = u32::from_str_radix(&hex, 16) {
                            if let Some(value) = char::from_u32(code) {
                                out.push(value);
                            }
                        }
                    }
                    other => out.push(other),
                }
            }
            _ => out.push(ch),
        }
    }
    None
}

fn find_asset_url(json: &str, asset_name: &str) -> Option<String> {
    let needle = "\"browser_download_url\"";
    let suffix = format!("/{asset_name}");
    let mut offset = 0;
    while let Some(found) = json[offset..].find(needle) {
        let key_start = offset + found;
        let rest = &json[key_start + needle.len()..];
        if let Some(after_colon) = rest.trim_start().strip_prefix(':') {
            if let Some((url, used)) = string_value(after_colon) {
                if url.ends_with(&suffix) {
                    return Some(url);
                }
                offset = key_start + needle.len() + (rest.len() - rest.trim_start().len()) + 1 + used;
                continue;
            }
        }
        offset = key_start + needle.len();
    }
    None
}

#[cfg(test)]
fn unique_temp_path(prefix: &str, extension: &str) -> PathBuf {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "ups-monitor-{prefix}-{}-{millis}.{extension}",
        std::process::id()
    ))
}

#[cfg(windows)]
fn update_root() -> PathBuf {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    std::env::temp_dir().join(format!(
        "ups-monitor-update-{}-{millis}",
        std::process::id()
    ))
}

fn short_error(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim();
    if text.is_empty() {
        "unknown error".to_string()
    } else {
        text.chars().take(300).collect()
    }
}

struct PreparedUpdate {
    helper: PathBuf,
}

impl PreparedUpdate {
    fn launch(self) -> Result<(), String> {
        launch_helper(&self.helper)
    }
}

#[cfg(windows)]
fn download_to_string(url: &str) -> Result<String, String> {
    let script = format!(
        "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; \
         try {{ [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 3072 }} catch {{}}; \
         $r = Invoke-WebRequest -UseBasicParsing -UserAgent 'ups-monitor' \
         -Headers @{{ 'Accept' = 'application/vnd.github+json' }} -Uri {} -TimeoutSec 120; \
         [Console]::Out.Write($r.Content)",
        ps_quote(url)
    );
    run_powershell(&script)
}

#[cfg(windows)]
fn download_to_file(url: &str, dest: &Path) -> Result<(), String> {
    let script = format!(
        "$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'; \
         try {{ [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor 3072 }} catch {{}}; \
         Invoke-WebRequest -UseBasicParsing -UserAgent 'ups-monitor' \
         -Headers @{{ 'Accept' = 'application/vnd.github+json' }} -Uri {} -OutFile {} -TimeoutSec 300",
        ps_quote(url),
        ps_quote(&dest.to_string_lossy())
    );
    run_powershell(&script).map(|_| ())
}

#[cfg(windows)]
fn run_powershell(script: &str) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .stdin(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("cannot run PowerShell: {e}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(short_error(&output.stderr))
    }
}

#[cfg(windows)]
fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

#[cfg(windows)]
fn quote_windows_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if !arg.chars().any(|ch| ch.is_whitespace() || ch == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            other => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(other);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

#[cfg(windows)]
fn verify_writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(
        ".ups-monitor-update-test-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(format!(
            "cannot write the program folder {}: {e}",
            dir.display()
        )),
    }
}

#[cfg(windows)]
fn expand_zip(archive: &Path, staging: &Path) -> Result<(), String> {
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Expand-Archive -LiteralPath {} -DestinationPath {} -Force",
        ps_quote(&archive.to_string_lossy()),
        ps_quote(&staging.to_string_lossy())
    );
    run_powershell(&script).map(|_| ())
}

#[cfg(windows)]
fn prepare_update(info: &ReleaseInfo) -> Result<PreparedUpdate, String> {
    let root = update_root();
    fs::create_dir_all(&root).map_err(|e| format!("cannot create the update folder: {e}"))?;
    let result = (|| {
        let archive = root.join("update.zip");
        download_to_file(&info.download_url, &archive)?;
        let staging = root.join("staging");
        fs::create_dir_all(&staging)
            .map_err(|e| format!("cannot create the update staging folder: {e}"))?;
        expand_zip(&archive, &staging)?;
        if !staging.join("ups-monitor.exe").is_file() {
            return Err("the update archive does not contain ups-monitor.exe".to_string());
        }
        let exe = std::env::current_exe()
            .map_err(|e| format!("cannot find the program path: {e}"))?;
        let install_dir = exe
            .parent()
            .ok_or_else(|| "cannot find the program folder".to_string())?;
        verify_writable(install_dir)?;
        let cwd = std::env::current_dir().unwrap_or_else(|_| install_dir.to_path_buf());
        let arg_line = std::env::args()
            .skip(1)
            .map(|arg| quote_windows_arg(&arg))
            .collect::<Vec<_>>()
            .join(" ");
        let helper = root.join("update.ps1");
        let script = windows_update_script(
            std::process::id(),
            &staging,
            &exe,
            install_dir,
            &cwd,
            &arg_line,
            &root,
        );
        fs::write(&helper, format!("\u{feff}{script}"))
            .map_err(|e| format!("cannot write the update helper: {e}"))?;
        Ok(PreparedUpdate { helper })
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&root);
    }
    result
}

#[cfg(windows)]
fn windows_update_script(
    parent_pid: u32,
    staging: &Path,
    exe: &Path,
    install_dir: &Path,
    cwd: &Path,
    arg_line: &str,
    root: &Path,
) -> String {
    use std::fmt::Write as _;

    let mut script = String::new();
    script.push_str("$ErrorActionPreference = 'Stop'\n");
    let _ = writeln!(script, "$parentPid = {parent_pid}");
    script.push_str("for ($i = 0; $i -lt 240; $i++) {\n");
    script.push_str(
        "    if (-not (Get-Process -Id $parentPid -ErrorAction SilentlyContinue)) { break }\n",
    );
    script.push_str("    Start-Sleep -Milliseconds 250\n");
    script.push_str("}\n");
    let _ = writeln!(
        script,
        "$src = {}",
        ps_quote(&staging.to_string_lossy())
    );
    let _ = writeln!(
        script,
        "$dst = {}",
        ps_quote(&install_dir.to_string_lossy())
    );
    script.push_str("$exeSrc = Join-Path $src 'ups-monitor.exe'\n");
    let _ = writeln!(
        script,
        "$exeDst = {}",
        ps_quote(&exe.to_string_lossy())
    );
    script.push_str("$copied = $false\n");
    script.push_str("for ($i = 0; $i -lt 120; $i++) {\n");
    script.push_str("    try {\n");
    script.push_str(
        "        Copy-Item -LiteralPath $exeSrc -Destination $exeDst -Force -ErrorAction Stop\n",
    );
    script.push_str("        $copied = $true\n");
    script.push_str("        break\n");
    script.push_str("    } catch { Start-Sleep -Milliseconds 500 }\n");
    script.push_str("}\n");
    script.push_str("if (-not $copied) { exit 1 }\n");
    script.push_str("$files = Get-ChildItem -LiteralPath $src -Recurse -File -Force\n");
    script.push_str("foreach ($file in $files) {\n");
    script.push_str("    $rel = $file.FullName.Substring($src.Length).TrimStart('\\')\n");
    script.push_str("    if ($rel -ieq 'ups-monitor.exe') { continue }\n");
    script.push_str("    $destFile = Join-Path $dst $rel\n");
    script.push_str("    $destDir = Split-Path -Path $destFile -Parent\n");
    script.push_str("    if (-not (Test-Path -LiteralPath $destDir)) {\n");
    script.push_str("        New-Item -ItemType Directory -Path $destDir -Force | Out-Null\n");
    script.push_str("    }\n");
    script.push_str("    try { Copy-Item -LiteralPath $file.FullName -Destination $destFile -Force -ErrorAction Stop } catch {}\n");
    script.push_str("}\n");
    script.push_str("Start-Sleep -Milliseconds 300\n");
    let exe_q = ps_quote(&exe.to_string_lossy());
    let cwd_q = ps_quote(&cwd.to_string_lossy());
    if arg_line.is_empty() {
        let _ = writeln!(
            script,
            "Start-Process -FilePath {exe_q} -WorkingDirectory {cwd_q}"
        );
    } else {
        let args_q = ps_quote(arg_line);
        let _ = writeln!(
            script,
            "Start-Process -FilePath {exe_q} -ArgumentList {args_q} -WorkingDirectory {cwd_q}"
        );
    }
    let _ = writeln!(
        script,
        "Remove-Item -LiteralPath {} -Recurse -Force -ErrorAction SilentlyContinue",
        ps_quote(&root.to_string_lossy())
    );
    script
}

#[cfg(windows)]
fn launch_helper(helper: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(helper)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot start the update helper: {e}"))
}

#[cfg(target_os = "linux")]
fn download_to_string(url: &str) -> Result<String, String> {
    let user_agent = format!("ups-monitor/{CURRENT_VERSION}");
    let curl = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "120",
            "-A",
            user_agent.as_str(),
            "-H",
            "Accept: application/vnd.github+json",
        ])
        .arg(url)
        .output();
    match curl {
        Ok(output) if output.status.success() => {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        Ok(output) => return Err(format!("download failed: {}", short_error(&output.stderr))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot run curl: {e}")),
    }

    let wget = Command::new("wget")
        .args([
            "-q",
            "-T",
            "120",
            "--user-agent",
            user_agent.as_str(),
            "--header",
            "Accept: application/vnd.github+json",
            "-O",
            "-",
        ])
        .arg(url)
        .output();
    match wget {
        Ok(output) if output.status.success() => {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        }
        Ok(output) => Err(format!("download failed: {}", short_error(&output.stderr))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("curl and wget were not found. Install one to use automatic updates.".to_string())
        }
        Err(e) => Err(format!("cannot run wget: {e}")),
    }
}

#[cfg(target_os = "linux")]
fn download_to_file(url: &str, dest: &Path) -> Result<(), String> {
    let user_agent = format!("ups-monitor/{CURRENT_VERSION}");
    let curl = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "300",
            "-A",
            user_agent.as_str(),
            "-H",
            "Accept: application/vnd.github+json",
            "-o",
        ])
        .arg(dest)
        .arg(url)
        .output();
    match curl {
        Ok(output) if output.status.success() => return Ok(()),
        Ok(output) => return Err(format!("download failed: {}", short_error(&output.stderr))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot run curl: {e}")),
    }

    let wget = Command::new("wget")
        .args([
            "-q",
            "-T",
            "300",
            "--user-agent",
            user_agent.as_str(),
            "--header",
            "Accept: application/vnd.github+json",
            "-O",
        ])
        .arg(dest)
        .arg(url)
        .output();
    match wget {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(format!("download failed: {}", short_error(&output.stderr))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err("curl and wget were not found. Install one to use automatic updates.".to_string())
        }
        Err(e) => Err(format!("cannot run wget: {e}")),
    }
}

#[cfg(target_os = "linux")]
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(target_os = "linux")]
fn verify_elf(path: &Path) -> Result<(), String> {
    use std::io::Read;

    let mut file = fs::File::open(path).map_err(|e| format!("cannot open the update: {e}"))?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|e| format!("cannot read the update: {e}"))?;
    if &magic != b"\x7fELF" {
        return Err("the downloaded update is not a valid AppImage".to_string());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn prepare_update(info: &ReleaseInfo) -> Result<PreparedUpdate, String> {
    use std::os::unix::fs::PermissionsExt;

    let appimage = std::env::var_os("APPIMAGE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "Automatic updates work only for the AppImage build.".to_string())?;
    let target = fs::canonicalize(&appimage)
        .map_err(|e| format!("cannot find the AppImage file: {e}"))?;
    if !target.is_file() {
        return Err("cannot find the AppImage file.".to_string());
    }
    let parent = target
        .parent()
        .ok_or_else(|| "cannot find the AppImage folder".to_string())?;
    let staged = parent.join(format!(
        ".ups-monitor-update-{}.AppImage",
        std::process::id()
    ));
    let _ = fs::remove_file(&staged);
    if let Err(e) = download_to_file(&info.download_url, &staged) {
        let _ = fs::remove_file(&staged);
        return Err(e);
    }
    if let Err(e) = verify_elf(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(e);
    }
    if let Err(e) = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)) {
        let _ = fs::remove_file(&staged);
        return Err(format!("cannot make the update executable: {e}"));
    }
    let helper = std::env::temp_dir().join(format!(
        "ups-monitor-update-{}.sh",
        std::process::id()
    ));
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let script = linux_update_script(
        std::process::id(),
        &staged,
        &target,
        &cwd,
        &args,
        &helper,
    );
    if let Err(e) = fs::write(&helper, script) {
        let _ = fs::remove_file(&staged);
        return Err(format!("cannot write the update helper: {e}"));
    }
    let _ = fs::set_permissions(&helper, fs::Permissions::from_mode(0o700));
    Ok(PreparedUpdate { helper })
}

#[cfg(target_os = "linux")]
fn linux_update_script(
    parent_pid: u32,
    staged: &Path,
    target: &Path,
    cwd: &Path,
    args: &[String],
    helper: &Path,
) -> String {
    let mut script = String::new();
    script.push_str("#!/bin/sh\n");
    script.push_str(&format!("parent_pid={parent_pid}\n"));
    script.push_str("i=0\n");
    script.push_str(
        "while kill -0 \"$parent_pid\" 2>/dev/null && [ \"$i\" -lt 240 ]; do\n",
    );
    script.push_str("  sleep 0.25\n");
    script.push_str("  i=$((i + 1))\n");
    script.push_str("done\n");
    script.push_str(&format!(
        "mv -f {} {} 2>/dev/null\n",
        sh_quote(&staged.to_string_lossy()),
        sh_quote(&target.to_string_lossy())
    ));
    script.push_str(&format!(
        "cd {} 2>/dev/null || true\n",
        sh_quote(&cwd.to_string_lossy())
    ));
    let mut launch = format!("nohup {}", sh_quote(&target.to_string_lossy()));
    for arg in args {
        launch.push(' ');
        launch.push_str(&sh_quote(arg));
    }
    launch.push_str(" >/dev/null 2>&1 &\n");
    script.push_str(&launch);
    script.push_str(&format!(
        "rm -f -- {}\n",
        sh_quote(&helper.to_string_lossy())
    ));
    script
}

#[cfg(target_os = "linux")]
fn launch_helper(helper: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;

    let mut command = Command::new("sh");
    command
        .arg(helper)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("cannot start the update helper: {e}"))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn prepare_update(_info: &ReleaseInfo) -> Result<PreparedUpdate, String> {
    Err("automatic updates are not supported on this platform".to_string())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn launch_helper(_helper: &Path) -> Result<(), String> {
    Err("automatic updates are not supported on this platform".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.1.2", "0.1.1"));
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(!is_newer("0.1.1", "0.1.1"));
        assert!(!is_newer("0.1.0", "0.1.1"));
        assert!(!is_newer("bad", "0.1.1"));
    }

    #[test]
    fn parses_release_asset_for_platform() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "assets": [
                {"name": "ups-monitor-windows-x64.zip", "browser_download_url": "https://example.com/ups-monitor-windows-x64.zip"},
                {"name": "ups-monitor-x86_64.AppImage", "browser_download_url": "https://example.com/ups-monitor-x86_64.AppImage"}
            ]
        }"#;
        let info = parse_release_json(json).unwrap();
        assert_eq!(info.version, "0.2.0");
        #[cfg(windows)]
        assert!(info
            .download_url
            .ends_with("ups-monitor-windows-x64.zip"));
        #[cfg(target_os = "linux")]
        assert!(info.download_url.ends_with("ups-monitor-x86_64.AppImage"));
    }

    #[test]
    fn rejects_missing_platform_asset() {
        let json = r#"{
            "tag_name": "v0.2.0",
            "assets": [
                {"name": "other-file", "browser_download_url": "https://example.com/other-file"}
            ]
        }"#;
        assert!(parse_release_json(json).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn quotes_windows_arguments() {
        assert_eq!(quote_windows_arg("plain"), "plain");
        assert_eq!(quote_windows_arg("two words"), "\"two words\"");
        assert_eq!(quote_windows_arg("a\"b"), "\"a\\\"b\"");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn quotes_shell_arguments() {
        assert_eq!(sh_quote("plain"), "'plain'");
        assert_eq!(sh_quote("a'b"), "'a'\\''b'");
    }

    #[cfg(windows)]
    #[test]
    #[ignore]
    fn windows_helper_script_applies_update() {
        let dir = std::env::temp_dir().join(format!(
            "ups-monitor-update-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("root");
        let staging = root.join("staging");
        let install = dir.join("install");
        fs::create_dir_all(staging.join("docs")).unwrap();
        fs::create_dir_all(&install).unwrap();
        fs::write(staging.join("ups-monitor.exe"), "new-exe").unwrap();
        fs::write(staging.join("README.md"), "new-readme").unwrap();
        fs::write(staging.join("docs").join("LINUX.md"), "new-linux").unwrap();
        fs::write(install.join("ups-monitor.exe"), "old-exe").unwrap();
        fs::write(install.join("README.md"), "old-readme").unwrap();
        fs::write(install.join("ups-monitor.conf"), "keep-config").unwrap();
        let marker = dir.join("restarted.txt");
        let exe = install.join("ups-monitor.exe");
        let script = windows_update_script(
            999_999_999,
            &staging,
            &exe,
            &install,
            &dir,
            "",
            &root,
        );
        let helper = root.join("update.ps1");
        fs::write(&helper, format!("\u{feff}{script}")).unwrap();
        let parse_script = format!(
            "$e = $null; [void][System.Management.Automation.Language.Parser]::ParseFile({}, [ref]$null, [ref]$e); if ($e -and $e.Count -gt 0) {{ $e[0].Message; exit 1 }}",
            ps_quote(&helper.to_string_lossy())
        );
        let parse = Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", &parse_script])
            .output()
            .unwrap();
        assert!(
            parse.status.success(),
            "script parse failed: {}",
            short_error(&parse.stderr)
        );
        let marker_line = format!(
            "Set-Content -LiteralPath {} -Value 'restarted'",
            ps_quote(&marker.to_string_lossy())
        );
        let executed = script
            .lines()
            .map(|line| {
                if line.starts_with("Start-Process ") {
                    marker_line.clone()
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&helper, format!("\u{feff}{executed}\n")).unwrap();
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&helper)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "helper failed: {}",
            short_error(&output.stderr)
        );
        assert_eq!(
            fs::read_to_string(install.join("ups-monitor.exe")).unwrap(),
            "new-exe"
        );
        assert_eq!(
            fs::read_to_string(install.join("README.md")).unwrap(),
            "new-readme"
        );
        assert_eq!(
            fs::read_to_string(install.join("docs").join("LINUX.md")).unwrap(),
            "new-linux"
        );
        assert_eq!(
            fs::read_to_string(install.join("ups-monitor.conf")).unwrap(),
            "keep-config"
        );
        assert!(marker.is_file(), "restart marker missing");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_helper_copies_and_restarts() {
        let script = windows_update_script(
            42,
            Path::new(r"C:\Temp\stage"),
            Path::new(r"C:\Apps\ups-monitor.exe"),
            Path::new(r"C:\Apps"),
            Path::new(r"C:\Users\me"),
            "--config \"C:\\Users\\me\\my conf\"",
            Path::new(r"C:\Temp\root"),
        );
        assert!(script.contains("$parentPid = 42"));
        assert!(script.contains("'C:\\Temp\\stage'"));
        assert!(script.contains("Copy-Item -LiteralPath $exeSrc -Destination $exeDst -Force"));
        assert!(script.contains(
            "Start-Process -FilePath 'C:\\Apps\\ups-monitor.exe' -ArgumentList '--config \"C:\\Users\\me\\my conf\"' -WorkingDirectory 'C:\\Users\\me'"
        ));
    }

    #[test]
    #[ignore]
    fn live_github_check() {
        let text = download_to_string(RELEASES_LATEST_URL).unwrap();
        let info = parse_release_json(&text).unwrap();
        println!("latest={} url={}", info.version, info.download_url);
        assert!(!info.version.is_empty());
        let asset = unique_temp_path(
            "liveasset",
            if cfg!(windows) { "zip" } else { "AppImage" },
        );
        download_to_file(&info.download_url, &asset).unwrap();
        assert!(fs::metadata(&asset).unwrap().len() > 100_000);
        let _ = fs::remove_file(&asset);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn helper_script_restarts_target() {
        let script = linux_update_script(
            42,
            Path::new("/home/me/ups-monitor.AppImage.update"),
            Path::new("/home/me/ups-monitor.AppImage"),
            Path::new("/home/me"),
            &["--config".to_string(), "my conf".to_string()],
            Path::new("/tmp/helper.sh"),
        );
        assert!(script.contains("parent_pid=42"));
        assert!(script.contains("mv -f '/home/me/ups-monitor.AppImage.update' '/home/me/ups-monitor.AppImage'"));
        assert!(script.contains("nohup '/home/me/ups-monitor.AppImage' '--config' 'my conf'"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn helper_script_applies_update_and_restarts() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "ups-monitor-update-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("ups-monitor.AppImage");
        let staged = dir.join(".ups-monitor-update-test.AppImage");
        let marker = dir.join("restarted.txt");
        fs::write(&target, "old").unwrap();
        let marker_q = sh_quote(&marker.to_string_lossy());
        let fake = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > {marker_q}\npwd >> {marker_q}\n"
        );
        fs::write(&staged, fake).unwrap();
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).unwrap();
        let helper = dir.join("helper.sh");
        let script = linux_update_script(
            999_999_999,
            &staged,
            &target,
            &dir,
            &["--config".to_string(), "my conf".to_string()],
            &helper,
        );
        fs::write(&helper, script).unwrap();
        let status = Command::new("sh").arg(&helper).status().unwrap();
        assert!(status.success());
        for _ in 0..40 {
            if marker.is_file() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(marker.is_file(), "helper did not restart the target");
        let marker_text = fs::read_to_string(&marker).unwrap();
        assert!(marker_text.contains("--config"));
        assert!(marker_text.contains("my conf"));
        let _ = fs::remove_dir_all(&dir);
    }
}
