//! Linux shutdown through the `shutdown` command.
//!
//! The command normally uses logind and polkit. A desktop session may ask for
//! permission; a headless session needs root or a polkit rule.

use std::process::Command;

const MAX_WARNING_SECONDS: u64 = 3600;

pub fn initiate(reason: &str, warning_seconds: u64) -> Result<(), String> {
    let warning_seconds = warning_seconds.min(MAX_WARNING_SECONDS);
    let message = shutdown_message(reason, warning_seconds);
    let args = shutdown_args(warning_seconds, &message);

    let output = shutdown_command()
        .args(&args)
        .output()
        .map_err(|e| format!("cannot run shutdown: {e}"))?;
    if output.status.success() {
        return Ok(());
    }

    let detail = command_detail(&output);
    Err(format!(
        "shutdown command failed: {detail}. This needs root or polkit permission."
    ))
}

/// Cancel a pending shutdown. The monitor checks for the exact string
/// "no shutdown is in progress".
pub fn abort() -> Result<(), String> {
    let output = shutdown_command()
        .arg("-c")
        .output()
        .map_err(|e| format!("cannot run shutdown: {e}"))?;
    if output.status.success() {
        return Ok(());
    }

    let detail = command_detail(&output);
    let lower = detail.to_lowercase();
    if lower.contains("no shutdown")
        || lower.contains("no scheduled")
        || lower.contains("not scheduled")
        || lower.contains("cannot find")
    {
        return Err("no shutdown is in progress".to_string());
    }

    Err(format!(
        "shutdown -c failed: {detail}. This needs root or polkit permission."
    ))
}

fn shutdown_command() -> Command {
    let program = [
        "/usr/sbin/shutdown",
        "/sbin/shutdown",
        "/usr/bin/shutdown",
        "/bin/shutdown",
    ]
    .into_iter()
    .find(|path| std::path::Path::new(path).is_file())
    .unwrap_or("shutdown");
    let mut command = Command::new(program);
    command.env("LC_ALL", "C");
    command
}

fn shutdown_message(reason: &str, warning_seconds: u64) -> String {
    if warning_seconds == 0 {
        format!("The computer will shut down now. Reason: {reason}")
    } else {
        format!(
            "UPS battery is low. The computer will shut down in {warning_seconds} seconds. Reason: {reason}"
        )
    }
}

fn shutdown_args(warning_seconds: u64, message: &str) -> Vec<String> {
    let minutes = warning_seconds.div_ceil(60);
    let when = if minutes == 0 {
        "now".to_string()
    } else {
        format!("+{minutes}")
    };
    vec!["-P".to_string(), when, message.to_string()]
}

fn command_detail(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        return stderr;
    }
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.is_empty() {
        return stdout;
    }
    format!("exit status {}", output.status)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_use_minutes() {
        assert_eq!(
            shutdown_args(0, "message"),
            vec!["-P".to_string(), "now".to_string(), "message".to_string()]
        );
        assert_eq!(
            shutdown_args(1, "message"),
            vec!["-P".to_string(), "+1".to_string(), "message".to_string()]
        );
        assert_eq!(
            shutdown_args(61, "message"),
            vec!["-P".to_string(), "+2".to_string(), "message".to_string()]
        );
        assert_eq!(
            shutdown_args(3600, "message"),
            vec!["-P".to_string(), "+60".to_string(), "message".to_string()]
        );
    }

    #[test]
    fn message_mentions_reason_and_time() {
        let now = shutdown_message("low battery", 0);
        assert!(now.contains("now"));
        assert!(now.contains("low battery"));

        let later = shutdown_message("low battery", 30);
        assert!(later.contains("30 seconds"));
        assert!(later.contains("low battery"));
    }
}
