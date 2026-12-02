//! `OSS_LOG_WINDOW_MILLIS`: how long a node's write-log window stays open
//! after its first record. One of 100, 200 or 250 (the values
//! `serverless.wal.node_log.window_millis` allows); 100 by default.

/// The window lengths the node accepts, milliseconds.
const ALLOWED: [u64; 3] = [100, 200, 250];

/// The default window, milliseconds.
const DEFAULT: u64 = 100;

/// The committer's configuration with this node's window.
pub(in crate::boot) fn committer(
    config: &super::super::NodeConfig,
) -> oss_writer::log::CommitterConfig {
    oss_writer::log::CommitterConfig {
        window: std::time::Duration::from_millis(config.log_window_millis),
        ..oss_writer::log::CommitterConfig::default()
    }
}

pub(in crate::boot) fn read(get: &impl Fn(&str) -> Option<String>) -> Result<u64, String> {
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
        read(&|key| (key == "OSS_LOG_WINDOW_MILLIS").then(|| value.map(str::to_owned))?)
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
