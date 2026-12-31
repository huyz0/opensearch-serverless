//! How a stock copy's search reads its index's refresh interval.

use super::search::refresh_every;

#[test]
fn the_refresh_interval_reads_as_stock_writes_it() {
    use std::time::Duration;
    assert_eq!(refresh_every(None), Some(Duration::from_secs(1)));
    assert_eq!(refresh_every(Some("-1")), None);
    assert_eq!(refresh_every(Some(" -1 ")), None);
    assert_eq!(
        refresh_every(Some("500ms")),
        Some(Duration::from_millis(500))
    );
    assert_eq!(refresh_every(Some("2h")), Some(Duration::from_secs(7_200)));
    assert_eq!(refresh_every(Some("0")), Some(Duration::ZERO));
    assert_eq!(refresh_every(Some("soon")), Some(Duration::from_secs(1)));
}
