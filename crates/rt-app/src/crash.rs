//! When rust-table fails (M5-12; `DESIGN.md`, When rust-table fails): every
//! panic is written to the log; one on the main thread, which ends the app,
//! also shows a macOS alert pointing at the log. The alert is `osascript`'s,
//! shown from the hook itself: a panic in a GPUI callback aborts the
//! process as it unwinds out of AppKit, so nothing can be drawn after.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Installs the hook. `log` is where the log is written.
pub fn install(log: Option<PathBuf>) {
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let backtrace = std::backtrace::Backtrace::force_capture();
        let place = info
            .location()
            .map_or_else(String::new, |l| format!(" at {}:{}", l.file(), l.line()));
        let what = unquoted(
            info.payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("(no message)"),
        );
        tracing::error!("panic on thread {name}{place}: {what}\n{backtrace}");
        if name == "main" {
            alert(log.as_deref());
        }
    }));
}

/// A panic message up to its first quoted part: std quotes the text or
/// value it failed on (`` inside 'é' of `…` ``), which may be the user's
/// data, and the log never holds values.
fn unquoted(message: &str) -> &str {
    match message.find(['`', '\'', '"']) {
        Some(at) => message[..at].trim_end(),
        None => message,
    }
}

/// The alert's AppleScript; `give_up` closes it after that many seconds
/// (checks that run unattended).
fn alert_script(log: Option<&Path>, home: Option<&Path>, give_up: Option<u32>) -> String {
    let shown = match (log, home) {
        (Some(l), Some(h)) => match l.strip_prefix(h) {
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => l.display().to_string(),
        },
        (Some(l), None) => l.display().to_string(),
        (None, _) => "the system log".to_string(),
    };
    let message =
        format!("What happened is in the log, {shown}. Please attach it when you report the bug.");
    let quoted = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let buttons = if log.is_some() {
        "{\"Show Log\", \"OK\"}"
    } else {
        "{\"OK\"}"
    };
    let mut script = format!(
        "display alert {} message {} as critical buttons {buttons} default button \"OK\"",
        quoted("rust-table quit unexpectedly"),
        quoted(&message),
    );
    if let Some(s) = give_up {
        script.push_str(&format!(" giving up after {s}"));
    }
    script
}

fn alert(log: Option<&Path>) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let give_up = std::env::var("RT_ALERT_GIVE_UP")
        .ok()
        .and_then(|s| s.parse().ok());
    let script = alert_script(log, home.as_deref(), give_up);
    let Ok(out) = Command::new("osascript").arg("-e").arg(&script).output() else {
        return;
    };
    if let Some(log) = log
        && String::from_utf8_lossy(&out.stdout).contains("button returned:Show Log")
    {
        let _ = Command::new("open").arg("-R").arg(log).status();
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{alert_script, unquoted};

    #[test]
    fn a_panic_message_is_logged_without_its_quoted_text() {
        assert_eq!(
            unquoted("byte index 3 is not a char boundary; it is inside 'é' of `secret`"),
            "byte index 3 is not a char boundary; it is inside"
        );
        assert_eq!(
            unquoted("index out of bounds: the len is 3 but the index is 5"),
            "index out of bounds: the len is 3 but the index is 5"
        );
    }

    #[test]
    fn the_alert_names_the_log_and_quotes_safely() {
        let log = Path::new("/Users/me/Library/Logs/rust-table/rust-table.log");
        assert_eq!(
            alert_script(Some(log), Some(Path::new("/Users/me")), None),
            "display alert \"rust-table quit unexpectedly\" message \"What happened is in the log, \
             ~/Library/Logs/rust-table/rust-table.log. Please attach it when you report the bug.\" \
             as critical buttons {\"Show Log\", \"OK\"} default button \"OK\""
        );
        let odd = Path::new("/tmp/a \"b\" \\c.log");
        let s = alert_script(Some(odd), None, Some(3));
        assert!(s.contains("log, /tmp/a \\\"b\\\" \\\\c.log."), "{s}");
        assert!(s.ends_with(" giving up after 3"));
        let none = alert_script(None, None, None);
        assert!(none.contains("in the log, the system log.") && none.contains("buttons {\"OK\"}"));
    }
}
