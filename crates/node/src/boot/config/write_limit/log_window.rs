//! `OSS_LOG_WINDOW_MILLIS`: how long a node's write-log window stays open
//! after its first record. One of 100, 200 or 250 (the values
//! `serverless.wal.node_log.window_millis` allows); 100 by default.
//!
//! `OSS_LOG_MAX_PUTS_PER_SECOND` is the PUT-rate budget: a node whose log
//! would PUT faster than this lengthens its windows (up to 250 ms) to hold
//! the rate; 0 by default (off: every window is the set length), so the
//! budget is an opt-in.

/// The window lengths the node accepts, milliseconds.
const ALLOWED: [u64; 3] = [100, 200, 250];

/// The default window, milliseconds.
const DEFAULT: u64 = 100;

/// The default PUT-rate budget, log PUTs a second; 0 is no budget.
const DEFAULT_BUDGET: u64 = 0;

/// The most a budget may be set to.
const MAX_BUDGET: u64 = 1_000;

/// A node's write-log window and PUT-rate budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogWindow {
    /// The window length, milliseconds.
    pub millis: u64,
    /// Log PUTs a second a busy node holds itself to; 0 is no budget.
    pub max_puts_per_second: u64,
}

/// The committer's configuration with this node's window and budget.
pub(in crate::boot) fn committer(
    config: &super::super::NodeConfig,
) -> oss_writer::log::CommitterConfig {
    let w = config.log_window;
    oss_writer::log::CommitterConfig {
        window: std::time::Duration::from_millis(w.millis),
        put_interval: std::time::Duration::from_millis(
            1_000u64.checked_div(w.max_puts_per_second).unwrap_or(0),
        ),
        ..oss_writer::log::CommitterConfig::default()
    }
}

pub(in crate::boot) fn read(get: &impl Fn(&str) -> Option<String>) -> Result<LogWindow, String> {
    Ok(LogWindow {
        millis: read_millis(get)?,
        max_puts_per_second: read_budget(get)?,
    })
}

fn read_budget(get: &impl Fn(&str) -> Option<String>) -> Result<u64, String> {
    let Some(text) = get("OSS_LOG_MAX_PUTS_PER_SECOND").filter(|v| !v.is_empty()) else {
        return Ok(DEFAULT_BUDGET);
    };
    let n: u64 = text
        .parse()
        .map_err(|e| format!("OSS_LOG_MAX_PUTS_PER_SECOND: {e}"))?;
    if n <= MAX_BUDGET {
        Ok(n)
    } else {
        Err(format!(
            "OSS_LOG_MAX_PUTS_PER_SECOND [{n}] is over {MAX_BUDGET}"
        ))
    }
}

fn read_millis(get: &impl Fn(&str) -> Option<String>) -> Result<u64, String> {
    let Some(text) = get("OSS_LOG_WINDOW_MILLIS").filter(|v| !v.is_empty()) else {
        return Ok(DEFAULT);
    };
    let n: u64 = text
        .parse()
        .map_err(|e| format!("OSS_LOG_WINDOW_MILLIS: {e}"))?;
    if ALLOWED.contains(&n) {
        Ok(n)
    } else {
        Err(format!(
            "OSS_LOG_WINDOW_MILLIS [{n}] is not one of 100, 200 or 250"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(value: Option<&'static str>) -> Result<u64, String> {
        read_millis(&|key| (key == "OSS_LOG_WINDOW_MILLIS").then(|| value.map(str::to_owned))?)
    }

    fn budget(value: Option<&'static str>) -> Result<u64, String> {
        read_budget(&|key| {
            (key == "OSS_LOG_MAX_PUTS_PER_SECOND").then(|| value.map(str::to_owned))?
        })
    }

    #[test]
    fn the_budget_is_off_unless_set() {
        assert_eq!(budget(None), Ok(0));
        assert_eq!(budget(Some("")), Ok(0));
        assert_eq!(budget(Some("0")), Ok(0));
        assert_eq!(budget(Some("5")), Ok(5));
        assert_eq!(budget(Some("1000")), Ok(1000));
        assert!(budget(Some("1001")).is_err());
        let e = budget(Some("many")).expect_err("refused");
        assert!(e.contains("OSS_LOG_MAX_PUTS_PER_SECOND"), "{e}");
    }

    fn committer_with(budget: Option<&str>) -> oss_writer::log::CommitterConfig {
        let lookup = |key: &str| match key {
            "OSS_LOG_MAX_PUTS_PER_SECOND" => budget.map(str::to_owned),
            "OSS_NODE_ID" => Some("n1".to_owned()),
            "OSS_STORE" => Some("fs".to_owned()),
            "OSS_FS_ROOT" => Some("/tmp/x".to_owned()),
            "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
            _ => None,
        };
        committer(&crate::boot::NodeConfig::from_lookup(lookup).expect("valid"))
    }

    #[test]
    fn the_committer_gets_the_window_and_the_interval_of_the_budget() {
        let default = committer_with(None);
        assert_eq!(default.window, std::time::Duration::from_millis(100));
        assert_eq!(default.put_interval, std::time::Duration::ZERO);
        let five = committer_with(Some("5"));
        assert_eq!(five.put_interval, std::time::Duration::from_millis(200));
        assert_eq!(five.window, std::time::Duration::from_millis(100));
        let four = committer_with(Some("4"));
        assert_eq!(four.put_interval, std::time::Duration::from_millis(250));
        let off = committer_with(Some("0"));
        assert_eq!(off.put_interval, std::time::Duration::ZERO);
        assert_eq!(off.window, std::time::Duration::from_millis(100));
    }

    #[test]
    fn the_window_is_100_ms_unless_set() {
        assert_eq!(with(None), Ok(100));
        assert_eq!(with(Some("")), Ok(100));
    }

    #[test]
    fn each_allowed_length_is_taken() {
        assert_eq!(with(Some("200")), Ok(200));
        assert_eq!(with(Some("250")), Ok(250));
    }

    #[test]
    fn another_length_or_a_word_is_refused_by_name() {
        let e = with(Some("150")).expect_err("refused");
        assert!(e.contains("OSS_LOG_WINDOW_MILLIS [150]"), "{e}");
        assert!(with(Some("fast")).is_err());
    }
}
