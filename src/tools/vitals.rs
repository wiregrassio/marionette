//! `vitals`: Jitter's latest complete window, as init published it. A monitor that stopped
//! updating is reported as stopped, never shown as its last good reading.

use std::fs;
use std::io;
use std::path::Path;

use serde_json::{Map, Value, json};

use crate::log;
use crate::registry::{Args, Ctx, Fail, Kind, Outcome, Param, Reply, Slug, Tool};

/// The file init publishes each window to, inside the run directory.
pub const VITALS_FILE: &str = "vitals";
/// A window older than this many seconds is stale.
pub const VITALS_STALE_S: u64 = 5;

/// The `vitals` tool.
pub fn tool() -> Tool {
    Tool {
        name: "vitals",
        about: "Return host telemetry (CPU, memory, pressure, network, disk) from Jitter's latest window.",
        params: vec![Param {
            name: "prefix",
            kind: Kind::Str { non_empty: true },
            required: false,
            about: "Only records whose measurement name starts with this, e.g. system.network.",
        }],
        read_only: true,
        cancellable: false,
        handler: vitals,
    }
}

/// One published window.
pub struct Window {
    /// The window's timestamp in Unix nanoseconds.
    pub window_ns: u64,
    /// The records, without their timestamp field.
    pub records: Vec<String>,
}

/// Render a window as the vitals file's text. The inverse of `parse`.
pub fn render(window_ns: u64, records: &[String]) -> String {
    let mut text = format!("window_ns={window_ns}\n");
    for record in records {
        text.push_str(record);
        text.push('\n');
    }
    text
}

/// Parse the vitals file's text.
pub fn parse(text: &str) -> Option<Window> {
    let mut lines = text.lines();
    let window_ns = lines.next()?.strip_prefix("window_ns=")?.parse().ok()?;
    Some(Window {
        window_ns,
        records: lines.map(str::to_string).collect(),
    })
}

/// Load the latest window and its age in seconds, or the slug that says why there is none.
pub fn load_fresh(run_dir: &Path) -> Result<(Window, u64), Fail> {
    let path = run_dir.join(VITALS_FILE);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(Fail::new(
                Slug::VitalsUnavailable,
                "no window has been published yet",
            ));
        }
        Err(e) => return Err(Fail::new(Slug::IoError, format!("{}: {e}", path.display()))),
    };
    let window = parse(&text)
        .ok_or_else(|| Fail::new(Slug::VitalsUnavailable, "the vitals file is unreadable"))?;
    let now_s = log::now_unix_ms() / 1000;
    let window_s = window.window_ns / 1_000_000_000;
    let age_s = now_s.abs_diff(window_s);
    if age_s > VITALS_STALE_S {
        return Err(Fail::new(
            Slug::VitalsStale,
            format!(
                "the latest window is {age_s} s from the clock; the limit is {VITALS_STALE_S} s"
            ),
        ));
    }
    Ok((window, age_s))
}

/// The columns of the text table after `measurement` and `tags`: the seven fields of a
/// distribution, then the one field of a point reading.
pub const COLUMNS: [&str; 8] = ["count", "min", "p5", "p50", "p95", "max", "mean", "value"];

/// One line-protocol record, taken apart.
#[derive(Debug, PartialEq)]
pub struct Record {
    /// The measurement name.
    pub measurement: String,
    /// Tag pairs in the order Jitter wrote them.
    pub tags: Vec<(String, String)>,
    /// Field pairs in the order Jitter wrote them.
    pub fields: Vec<(String, Number)>,
}

/// A field value: line protocol marks integers with a trailing `i`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    /// An integer field.
    Int(i64),
    /// A float field.
    Float(f64),
}

impl Number {
    /// The value for the text table: integers exact, floats to four significant digits.
    pub fn short(self) -> String {
        match self {
            Number::Int(n) => n.to_string(),
            Number::Float(x) if x == 0.0 || !x.is_finite() => format!("{x}"),
            Number::Float(x) => {
                // Round to four significant digits at any magnitude, then print without
                // trailing zeros: 12345.6 is 12350, 0.012345 is 0.01235, 2.5 stays 2.5.
                let exponent = x.abs().log10().floor() as i32;
                let scale = 10f64.powi(exponent - 3);
                let rounded = (x / scale).round() * scale;
                let decimals = (3 - exponent).max(0) as usize;
                let text = format!("{rounded:.decimals$}");
                if text.contains('.') {
                    text.trim_end_matches('0').trim_end_matches('.').to_string()
                } else {
                    text
                }
            }
        }
    }

    fn json(self) -> Value {
        match self {
            Number::Int(n) => Value::from(n),
            Number::Float(x) => Value::from(x),
        }
    }
}

/// Take one record apart: `measurement[,tag=value...] field=value[,field=value...]`.
pub fn parse_record(line: &str) -> Option<Record> {
    let (head, fields) = line.split_once(' ')?;
    let mut head = head.split(',');
    let measurement = head.next().filter(|m| !m.is_empty())?.to_string();
    let pair = |item: &str| {
        item.split_once('=')
            .map(|(k, v)| (k.to_string(), v.to_string()))
    };
    let tags = head.map(pair).collect::<Option<Vec<_>>>()?;
    let number = |text: &str| match text.strip_suffix('i') {
        Some(int) => int.parse().ok().map(Number::Int),
        None => text.parse().ok().map(Number::Float),
    };
    let fields = fields
        .split(',')
        .map(|item| {
            let (key, value) = item.split_once('=')?;
            Some((key.to_string(), number(value)?))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Record {
        measurement,
        tags,
        fields,
    })
}

impl Record {
    /// This record as one tab-separated row: measurement, tags, then `COLUMNS`. A field the
    /// record lacks is `-`. A field outside `COLUMNS` is appended as `name=value`.
    pub fn row(&self) -> String {
        let tags: Vec<String> = self.tags.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let tags = if tags.is_empty() {
            "-".to_string()
        } else {
            tags.join(",")
        };
        let mut cells = vec![self.measurement.clone(), tags];
        for column in COLUMNS {
            let found = self.fields.iter().find(|(name, _)| name == column);
            cells.push(found.map_or("-".to_string(), |(_, n)| n.short()));
        }
        for (name, n) in &self.fields {
            if !COLUMNS.contains(&name.as_str()) {
                cells.push(format!("{name}={}", n.short()));
            }
        }
        cells.join("\t")
    }

    /// This record as a JSON object with exact values.
    pub fn json(&self) -> Value {
        let tags: Map<String, Value> = self
            .tags
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(v.as_str())))
            .collect();
        let fields: Map<String, Value> = self
            .fields
            .iter()
            .map(|(k, n)| (k.clone(), n.json()))
            .collect();
        json!({"measurement": self.measurement, "tags": tags, "fields": fields})
    }
}

fn vitals(ctx: &Ctx, args: &Args) -> Outcome {
    if ctx.ready.config.jitter.is_none() {
        return Err(Fail::new(
            Slug::JitterOff,
            "MARIONETTE_JITTER is off for this container",
        ));
    }
    let (window, age_s) = load_fresh(&ctx.run_dir)?;
    let prefix = args.opt_str("prefix").unwrap_or("");
    let mut all_records = Vec::new();
    for line in &window.records {
        let record = parse_record(line).ok_or_else(|| {
            Fail::new(
                Slug::VitalsUnavailable,
                format!("unreadable Jitter record: {line}"),
            )
        })?;
        all_records.push(record);
    }
    let records: Vec<Record> = all_records
        .into_iter()
        .filter(|r| r.measurement.starts_with(prefix))
        .collect();
    let cap = ctx.ready.config.output_max_bytes;
    let column_line = format!("measurement\ttags\t{}\n", COLUMNS.join("\t"));
    let rows: Vec<String> = records.iter().map(Record::row).collect();
    let remaining = cap.saturating_sub(column_line.len());
    let (row_body, shown, truncated) = crate::tools::view::fill(&rows, remaining);
    let body = format!("{column_line}{row_body}");
    let window_text = log::rfc3339_s(window.window_ns / 1_000_000_000);
    let listed: Vec<Value> = records.iter().take(shown).map(Record::json).collect();
    Ok(Reply {
        header: vec![
            ("window", window_text.clone()),
            ("age_s", age_s.to_string()),
            ("records", records.len().to_string()),
            ("shown", shown.to_string()),
            ("truncated", truncated.to_string()),
        ],
        bodies: vec![body],
        structured: Some(json!({
            "window": window_text,
            "age_s": age_s,
            "truncated": truncated,
            "records": listed,
        })),
    })
}
