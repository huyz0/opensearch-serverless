//! Structured logs: one JSON object per line, fields instead of text
//! concatenation, the request context added automatically.
//!
//! Use the [`error!`](crate::error), [`warn!`](crate::warn),
//! [`info!`](crate::info) and [`debug!`](crate::debug) macros:
//! `info!("shard opened", index = name, shard = 3)`. The message is a fixed
//! string; what varies goes in a field. A field expression is evaluated only
//! when the level is enabled.

use crate::context::{self, RequestContext};
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// A log level, most severe first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    /// Something failed.
    Error = 0,
    /// Something is wrong but served.
    Warn = 1,
    /// A normal, notable event.
    Info = 2,
    /// Detail for a developer.
    Debug = 3,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }

    /// Parses `error`, `warn`, `info` or `debug`, any case.
    pub fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "error" => Some(Self::Error),
            "warn" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            _ => None,
        }
    }
}

static MAX_LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);
static NODE: OnceLock<String> = OnceLock::new();

/// Sets the most verbose level written; dynamic.
pub fn set_max_level(level: Level) {
    MAX_LEVEL.store(level as u8, Ordering::Relaxed);
}

/// Whether a line at `level` is written: one relaxed atomic load.
pub fn enabled(level: Level) -> bool {
    level as u8 <= MAX_LEVEL.load(Ordering::Relaxed)
}

/// Names this node in every line; set once, the first call wins.
pub fn set_node(name: &str) {
    let _ = NODE.set(name.to_owned());
}

/// This node's name, when set.
pub fn node() -> Option<&'static str> {
    NODE.get().map(String::as_str)
}

/// A field value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field<'a> {
    /// A string, escaped on output.
    Str(&'a str),
    /// An unsigned number.
    U64(u64),
    /// A signed number.
    I64(i64),
    /// A flag.
    Bool(bool),
}

impl<'a> From<&'a str> for Field<'a> {
    fn from(v: &'a str) -> Self {
        Self::Str(v)
    }
}
impl<'a> From<&'a String> for Field<'a> {
    fn from(v: &'a String) -> Self {
        Self::Str(v)
    }
}
impl<'a> From<&'a std::sync::Arc<str>> for Field<'a> {
    fn from(v: &'a std::sync::Arc<str>) -> Self {
        Self::Str(v)
    }
}
impl From<bool> for Field<'_> {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
macro_rules! unsigned {
    ($($t:ty),*) => {$(impl From<$t> for Field<'_> { fn from(v: $t) -> Self { Self::U64(u64::from(v)) } })*};
}
macro_rules! signed {
    ($($t:ty),*) => {$(impl From<$t> for Field<'_> { fn from(v: $t) -> Self { Self::I64(i64::from(v)) } })*};
}
unsigned!(u8, u16, u32, u64);
signed!(i8, i16, i32, i64);
impl From<usize> for Field<'_> {
    fn from(v: usize) -> Self {
        Self::U64(v as u64)
    }
}

/// Appends `text` as a JSON string body: quotes, backslashes and control
/// characters escaped.
pub(crate) fn escape(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
}

fn string_field(out: &mut String, key: &str, value: &str) {
    out.push_str(",\"");
    escape(out, key);
    out.push_str("\":\"");
    escape(out, value);
    out.push('"');
}

/// `1970-01-01T00:00:00.000Z` for epoch milliseconds.
// ARITH: calendar arithmetic on days since the epoch, bounded by `u64` milliseconds
// (at most about 2e11 years of days); every intermediate fits an `i64`.
#[allow(clippy::arithmetic_side_effects)]
fn iso(out: &mut String, ms: u64) {
    let days = (ms / 86_400_000) as i64;
    let rem = ms % 86_400_000;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let _ = write!(
        out,
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000
    );
}

/// What a line says before its fields.
#[derive(Clone, Copy, Debug)]
pub struct Head<'a> {
    /// Epoch milliseconds.
    pub ts_ms: u64,
    /// The level.
    pub level: Level,
    /// The module that logged.
    pub target: &'a str,
    /// The node's name, when set.
    pub node: Option<&'a str>,
    /// The fixed message.
    pub msg: &'a str,
}

/// Renders one line, without the trailing newline: `ts`, `level`, `target`,
/// `node`, `msg`, the context's `trace_id`, `opaque_id` and `tenant` when
/// present, then `fields` in order.
pub fn render(
    out: &mut String,
    head: &Head<'_>,
    ctx: Option<&RequestContext>,
    fields: &[(&str, Field<'_>)],
) {
    let Head {
        ts_ms,
        level,
        target,
        node,
        msg,
    } = *head;
    out.push_str("{\"ts\":\"");
    iso(out, ts_ms);
    out.push_str("\",\"level\":\"");
    out.push_str(level.name());
    out.push('"');
    string_field(out, "target", target);
    if let Some(node) = node {
        string_field(out, "node", node);
    }
    string_field(out, "msg", msg);
    if let Some(ctx) = ctx {
        let _ = write!(out, ",\"trace_id\":\"{}\"", ctx.trace_id);
        if !ctx.opaque_id.is_empty() {
            string_field(out, "opaque_id", &ctx.opaque_id);
        }
        if !ctx.tenant.is_empty() {
            string_field(out, "tenant", &ctx.tenant);
        }
    }
    for (key, value) in fields {
        match value {
            Field::Str(s) => string_field(out, key, s),
            Field::U64(n) => {
                let _ = write!(out, ",\"{key}\":{n}");
            }
            Field::I64(n) => {
                let _ = write!(out, ",\"{key}\":{n}");
            }
            Field::Bool(b) => {
                let _ = write!(out, ",\"{key}\":{b}");
            }
        }
    }
    out.push('}');
}

/// Writes one line to standard error. Called by the macros after the level
/// check; a failed write is dropped.
pub fn emit(level: Level, target: &str, msg: &str, fields: &[(&str, Field<'_>)]) {
    let line = build_line(level, target, msg, fields);
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

/// The newline-ended JSON line `emit` writes, with the current request's
/// context.
fn build_line(level: Level, target: &str, msg: &str, fields: &[(&str, Field<'_>)]) -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    // ALLOC: one line, a few hundred bytes, freed after the write.
    let mut line = String::with_capacity(256);
    context::with_current(|ctx| {
        let head = Head {
            ts_ms: ts,
            level,
            target,
            node: NODE.get().map(String::as_str),
            msg,
        };
        render(&mut line, &head, ctx, fields);
    });
    line.push('\n');
    line
}

/// Logs at `$level` when enabled; fields are evaluated only then.
#[macro_export]
macro_rules! log {
    ($level:expr, $msg:expr $(, $key:ident = $value:expr)* $(,)?) => {
        if $crate::log::enabled($level) {
            $crate::log::emit(
                $level,
                module_path!(),
                $msg,
                &[$((stringify!($key), $crate::log::Field::from($value))),*],
            );
        }
    };
}

/// Logs at error level; see [`log!`](crate::log!).
#[macro_export]
macro_rules! error { ($($t:tt)*) => { $crate::log!($crate::log::Level::Error, $($t)*) }; }
/// Logs at warn level; see [`log!`](crate::log!).
#[macro_export]
macro_rules! warn { ($($t:tt)*) => { $crate::log!($crate::log::Level::Warn, $($t)*) }; }
/// Logs at info level; see [`log!`](crate::log!).
#[macro_export]
macro_rules! info { ($($t:tt)*) => { $crate::log!($crate::log::Level::Info, $($t)*) }; }
/// Logs at debug level; see [`log!`](crate::log!).
#[macro_export]
macro_rules! debug { ($($t:tt)*) => { $crate::log!($crate::log::Level::Debug, $($t)*) }; }

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// The level is process-wide: the tests that change it take turns.
    static LEVEL: Mutex<()> = Mutex::new(());

    fn line(ctx: Option<&RequestContext>, fields: &[(&str, Field<'_>)]) -> String {
        let mut out = String::new();
        let head = Head {
            ts_ms: 1_700_000_000_123,
            level: Level::Warn,
            target: "t",
            node: Some("n1"),
            msg: "hello",
        };
        render(&mut out, &head, ctx, fields);
        out
    }

    #[test]
    fn timestamps_are_right_across_leap_days_and_century_years() {
        let cases: [(u64, &str); 9] = [
            (0, "1970-01-01T00:00:00.000Z"),
            (946684799999, "1999-12-31T23:59:59.999Z"),
            (951827445678, "2000-02-29T12:30:45.678Z"),
            (951868800000, "2000-03-01T00:00:00.000Z"),
            (1709186828009, "2024-02-29T06:07:08.009Z"),
            (4107538800001, "2100-02-28T23:00:00.001Z"),
            (4107542400000, "2100-03-01T00:00:00.000Z"),
            (1700000000123, "2023-11-14T22:13:20.123Z"),
            (13601005323004, "2400-12-31T01:02:03.004Z"),
        ];
        for (ms, want) in cases {
            let mut out = String::new();
            iso(&mut out, ms);
            assert_eq!(out, want, "{ms}");
        }
    }

    #[test]
    fn a_space_is_kept_and_the_control_below_it_is_escaped() {
        let mut out = String::new();
        escape(&mut out, "a b\u{1f}\u{20}");
        assert_eq!(out, "a b\\u001f ");
    }

    #[test]
    fn an_emitted_line_ends_in_a_newline_and_carries_its_fields() {
        let text = build_line(Level::Info, "tgt", "said", &[("shard", Field::U64(3))]);
        assert!(text.ends_with("}\n"), "{text}");
        assert!(text.contains("\"msg\":\"said\""), "{text}");
        assert!(text.contains("\"shard\":3"), "{text}");
        assert!(text.contains("\"target\":\"tgt\""), "{text}");
    }

    #[test]
    fn a_line_has_the_base_fields_and_no_context_without_one() {
        assert_eq!(
            line(None, &[]),
            r#"{"ts":"2023-11-14T22:13:20.123Z","level":"WARN","target":"t","node":"n1","msg":"hello"}"#
        );
    }

    #[test]
    fn the_context_and_fields_are_added() {
        let ctx = RequestContext::from_headers(
            Some("00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"),
            Some("op-9"),
            Some("acme"),
        );
        let out = line(
            Some(&ctx),
            &[
                ("shard", Field::U64(3)),
                ("index", Field::Str("logs")),
                ("ok", Field::Bool(true)),
                ("d", Field::I64(-4)),
            ],
        );
        assert!(out.contains(r#""trace_id":"4bf92f3577b34da6a3ce929d0e0e4736","opaque_id":"op-9","tenant":"acme","shard":3,"index":"logs","ok":true,"d":-4}"#), "{out}");
    }

    #[test]
    fn values_are_escaped_so_a_line_stays_one_object() {
        let out = line(None, &[("x", Field::Str("a\"b\\c\nd\u{1}e"))]);
        assert!(out.contains(r#""x":"a\"b\\c\nd\u0001e""#), "{out}");
        assert!(!out.contains('\n'));
    }

    #[test]
    fn the_date_is_right_across_a_leap_day_and_the_epoch() {
        let mut s = String::new();
        iso(&mut s, 0);
        assert_eq!(s, "1970-01-01T00:00:00.000Z");
        let mut s = String::new();
        iso(&mut s, 1_709_208_000_000);
        assert_eq!(s, "2024-02-29T12:00:00.000Z");
    }

    #[test]
    fn a_disabled_level_does_not_evaluate_its_fields() {
        let _turn = LEVEL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_max_level(Level::Error);
        let mut evaluated = false;
        crate::debug!(
            "quiet",
            x = {
                evaluated = true;
                1u32
            }
        );
        assert!(!evaluated);
        set_max_level(Level::Info);
    }

    #[test]
    fn levels_parse_and_order() {
        assert_eq!(Level::parse("WARN"), Some(Level::Warn));
        assert_eq!(Level::parse("trace"), None);
        assert!(Level::Error < Level::Debug);
    }

    #[test]
    fn field_conversions_cover_the_common_types() {
        let s = String::from("a");
        let a: Arc<str> = Arc::from("b");
        assert_eq!(Field::from(&s), Field::Str("a"));
        assert_eq!(Field::from(&a), Field::Str("b"));
        assert_eq!(Field::from("c"), Field::Str("c"));
        assert_eq!(Field::from(true), Field::Bool(true));
        assert_eq!(Field::from(7usize), Field::U64(7));
        assert_eq!(Field::from(7u8), Field::U64(7));
        assert_eq!(Field::from(7u16), Field::U64(7));
        assert_eq!(Field::from(7u32), Field::U64(7));
        assert_eq!(Field::from(7u64), Field::U64(7));
        assert_eq!(Field::from(-1i8), Field::I64(-1));
        assert_eq!(Field::from(-1i16), Field::I64(-1));
        assert_eq!(Field::from(-1i32), Field::I64(-1));
        assert_eq!(Field::from(-1i64), Field::I64(-1));
    }

    #[test]
    fn every_level_has_its_name() {
        let names: Vec<&str> = [Level::Error, Level::Warn, Level::Info, Level::Debug]
            .iter()
            .map(|l| l.name())
            .collect();
        assert_eq!(names, ["ERROR", "WARN", "INFO", "DEBUG"]);
        assert_eq!(Level::parse("error"), Some(Level::Error));
        assert_eq!(Level::parse("Info"), Some(Level::Info));
        assert_eq!(Level::parse("debug"), Some(Level::Debug));
    }

    #[test]
    fn the_macros_write_a_line_when_enabled() {
        let _turn = LEVEL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_node("test-node");
        let _scope = context::scope_from_headers(None, Some("macro-op"), None);
        let (shard, index) = (3u32, String::from("logs"));
        crate::error!("an error", shard = shard);
        crate::warn!("a warning", index = &index);
        crate::info!("a note");
        set_max_level(Level::Debug);
        crate::debug!("a detail", ok = true);
        set_max_level(Level::Info);
        assert!(enabled(Level::Info) && !enabled(Level::Debug));
    }
}
