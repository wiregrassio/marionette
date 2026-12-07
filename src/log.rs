//! The one event writer. Every line the process emits on stderr is produced here, as logfmt:
//! `ts=... level=... event=... key=value ...`. Tool arguments and file contents never pass
//! through this module.

use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

/// Severity of an event. There are only two: something happened, or something failed.
#[derive(Clone, Copy)]
pub enum Level {
    /// Normal operation.
    Info,
    /// A failure. Every non-zero exit is preceded by one of these.
    Error,
}

/// Write one event line to stderr.
pub fn event(level: Level, name: &str, fields: &[(&str, &str)]) {
    let line = render(now_unix_ms(), level, name, fields);
    // A failed write to stderr has no better place to be reported.
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

/// Build one event line. Pure, so the format is testable.
pub fn render(unix_ms: u64, level: Level, name: &str, fields: &[(&str, &str)]) -> String {
    let level = match level {
        Level::Info => "info",
        Level::Error => "error",
    };
    let mut line = format!("ts={} level={level} event={name}", rfc3339_ms(unix_ms));
    for (key, value) in fields {
        line.push(' ');
        line.push_str(key);
        line.push('=');
        line.push_str(&quote(value));
    }
    line.push('\n');
    line
}

/// Quote a value only when logfmt needs it: empty, or containing a space, `=`, `"`, or a
/// control character.
fn quote(value: &str) -> String {
    let plain = !value.is_empty()
        && !value
            .chars()
            .any(|c| c == ' ' || c == '=' || c == '"' || c == '\\' || c.is_control());
    if plain {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Milliseconds since the Unix epoch. A clock before the epoch reads as 0.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `2026-11-16T18:30:00.123Z` for a millisecond Unix time.
pub fn rfc3339_ms(unix_ms: u64) -> String {
    let (date, time) = civil(unix_ms / 1000);
    format!("{date}T{time}.{:03}Z", unix_ms % 1000)
}

/// `2026-11-16T18:30:00Z` for a second Unix time.
pub fn rfc3339_s(unix_s: u64) -> String {
    let (date, time) = civil(unix_s);
    format!("{date}T{time}Z")
}

/// Split Unix seconds into `YYYY-MM-DD` and `HH:MM:SS` in UTC (the proleptic Gregorian
/// calendar, by the days-from-civil algorithm run backwards).
fn civil(unix_s: u64) -> (String, String) {
    let days = (unix_s / 86_400) as i64;
    let secs = unix_s % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        format!("{year:04}-{month:02}-{day:02}"),
        format!(
            "{:02}:{:02}:{:02}",
            secs / 3600,
            secs % 3600 / 60,
            secs % 60
        ),
    )
}
