//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

#[test]
fn buffers_start_small_whatever_the_limits_and_keep_the_limits() {
    let config = Config {
        max_depth: 50_000,
        max_number_len: 4096,
        ..Config::default()
    };
    let t = Tokenizer::new(config);
    assert!(
        t.stack.capacity() <= START_DEPTH.max(32),
        "{}",
        t.stack.capacity()
    );
    assert!(
        t.numbuf.capacity() <= START_NUMBER.max(64),
        "{}",
        t.numbuf.capacity()
    );
    // Under a small limit the start is the limit, not more.
    let small = Tokenizer::new(Config {
        max_depth: 4,
        max_number_len: 8,
        ..Config::default()
    });
    assert!(small.stack.capacity() <= 4 && small.numbuf.capacity() <= 8);
}
