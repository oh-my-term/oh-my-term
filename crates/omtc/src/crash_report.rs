use serde::Serialize;
use std::path::Path;

use crate::current_client_version;

#[derive(Serialize)]
struct TerminalCrashReport {
    timestamp_unix: u64,
    pid: u32,
    version: String,
    context: String,
    reason: String,
    location: Option<String>,
}

pub(crate) fn crash_context_for_args(args: &[String]) -> String {
    match args.get(1).map(String::as_str) {
        Some("omtc-holder") => "omtc-holder".to_string(),
        Some("pty-holder") => "pty-holder".to_string(),
        // Pre-3.43 argv shapes may still appear during the upgrade window.
        Some("terminal") => match args.get(2).map(String::as_str) {
            Some("daemon") => "legacy terminal daemon".to_string(),
            Some("takeover") => "legacy terminal takeover".to_string(),
            Some(other) => format!("terminal {other}"),
            None => "terminal".to_string(),
        },
        Some(cmd) => cmd.to_string(),
        None => "unknown".to_string(),
    }
}

pub(crate) fn write_terminal_crash_report(
    path: &Path,
    context: &str,
    reason: &str,
    location: Option<&str>,
) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let report = TerminalCrashReport {
        timestamp_unix: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        pid: std::process::id(),
        version: current_client_version(),
        context: context.to_string(),
        reason: reason.to_string(),
        location: location.map(str::to_string),
    };
    let json = serde_json::to_vec_pretty(&report)?;
    std::fs::write(path, json)
}

pub(crate) fn record_terminal_crash(context: &str, reason: &str, location: Option<&str>) {
    let path = omt_common::paths::terminal_crash_path();
    if let Err(e) = write_terminal_crash_report(&path, context, reason, location) {
        eprintln!("failed to write terminal crash report: {e}");
    }
}

pub(crate) fn install_terminal_crash_hook(context: &str) {
    let context = context.to_string();
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let reason = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "panic".to_string()
        };
        let location = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
        record_terminal_crash(&context, &reason, location.as_deref());
        previous(info);
    }));
}

#[cfg(test)]
mod runtime_diag_tests {
    use serde_json::Value;

    #[test]
    fn crash_report_overwrites_previous_payload() {
        let temp = tempfile::TempDir::new().unwrap();
        let crash_path = temp.path().join("terminal-crash.json");

        super::write_terminal_crash_report(&crash_path, "start", "first failure", None).unwrap();
        super::write_terminal_crash_report(
            &crash_path,
            "start",
            "second failure",
            Some("src/main.rs:123"),
        )
        .unwrap();

        let raw = std::fs::read_to_string(&crash_path).unwrap();
        let json: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(json["context"], "start");
        assert_eq!(json["reason"], "second failure");
        assert_eq!(json["location"], "src/main.rs:123");
        assert_eq!(json["pid"].as_u64(), Some(std::process::id() as u64));
        assert_eq!(json["version"], super::current_client_version());
    }
}
