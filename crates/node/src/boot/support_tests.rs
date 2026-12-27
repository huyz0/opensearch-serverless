//! The first write-log epoch's number.

use oss_format::NodeLogEpoch;

use super::next_epoch;

#[test]
fn the_first_epoch_is_above_every_named_one_and_never_below_the_clock() {
    let named = |epoch| NodeLogEpoch {
        epoch,
        trim: 0,
        landed: 0,
    };
    assert_eq!(next_epoch(&[], 5_000), 5_000, "nothing named: the clock");
    assert_eq!(next_epoch(&[named(7)], 5_000), 5_000, "the clock above");
    assert_eq!(next_epoch(&[named(9_000), named(3)], 5_000), 9_001);
    assert_eq!(next_epoch(&[], -1), 1, "a clock before 1970: one");
}
