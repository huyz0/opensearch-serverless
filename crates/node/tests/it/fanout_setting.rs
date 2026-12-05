//! docs/specs/search-fanout-setting: how many shards one search asks at once
//! is a setting, and the requests a search makes do not depend on it.

use std::time::Duration;

use oss_node::search::fanout_cap::FANOUT_SHARDS;

use std::sync::Arc;

use oss_blob::{Emulator, PooledStore, Rounds};

use crate::prune::{IN, QUIET, node, node_with};
use crate::support::loaded_sized;

/// What a cold search over three shards made at `width`: its requests, its
/// sequential round-trip depth and the total hits it reported.
fn at(width: &str) -> (u64, usize, String) {
    let on = node(false, |_| QUIET);
    on.set(2, &[(FANOUT_SHARDS.key(), width)]);
    on.store.store().reset(Duration::from_millis(20));
    let (body, requests) = on.search(IN);
    assert!(body.contains(r#""hits""#), "{body}");
    let total = body
        .split(r#""total":"#)
        .nth(1)
        .and_then(|t| t.split('}').next())
        .unwrap_or_default()
        .to_owned();
    (requests, on.store.store().depth(), total)
}

// AC-2 and AC-3: the same search makes the same requests and answers the
// same hits at every width, and a wider fan-out is shallower.
#[test]
fn the_width_changes_the_depth_of_a_search_and_not_its_requests_or_answer() {
    let (narrow, wide, widest) = (at("1"), at("8"), at("64"));
    assert!(narrow.0 > 0, "the search read nothing: {narrow:?}");
    assert_eq!(
        (narrow.0, &narrow.2),
        (wide.0, &wide.2),
        "{narrow:?} {wide:?}"
    );
    assert_eq!(
        (wide.0, &wide.2),
        (widest.0, &widest.2),
        "{wide:?} {widest:?}"
    );
    assert!(
        narrow.1 > wide.1,
        "one shard at a time is deeper: {} against {}",
        narrow.1,
        wide.1
    );
    assert!(
        wide.1 < usize::try_from(wide.0).unwrap(),
        "shards overlap at width 8: {wide:?}"
    );
}

/// The depth of one cold search over 128 shards, the width unset or `width`.
fn depth_of_wide(width: Option<&str>) -> usize {
    let store: Arc<PooledStore<Rounds<Emulator>>> = loaded_sized(
        Rounds::new(Emulator::new(64 << 20, 1)),
        64,
        Duration::from_secs(5),
    );
    let on = node_with(128, false, |_| QUIET, store);
    if let Some(width) = width {
        on.set(2, &[(FANOUT_SHARDS.key(), width)]);
    }
    on.store.store().reset(Duration::from_millis(20));
    let (body, _) = on.search(IN);
    assert!(body.contains(r#""failed":0"#), "{body}");
    on.store.store().depth()
}

// AC-5: unset, the width is 16, and 8 stays one setting away.
#[test]
fn the_default_width_is_sixteen_and_eight_is_still_available() {
    let (unset, sixteen, eight) = (
        depth_of_wide(None),
        depth_of_wide(Some("16")),
        depth_of_wide(Some("8")),
    );
    // The setting's own default is exact; the depths below are measured under a delay, so
    // two runs of one width differ by a round or two and are compared by which width they sit nearer.
    assert_eq!(FANOUT_SHARDS.default(), 16);
    assert!(
        eight > sixteen.max(unset),
        "8 is not shallower than 16: {eight} against {sixteen} and {unset}"
    );
    assert!(
        unset.abs_diff(sixteen) < unset.abs_diff(eight),
        "unset is not 16: unset {unset}, 16 {sixteen}, 8 {eight}"
    );
}
