//! `SequenceNumbers`: the sentinel values and the min/max that skip them.

/// The commit user-data key of the local checkpoint.
pub const LOCAL_CHECKPOINT_KEY: &str = "local_checkpoint";
/// The commit user-data key of the highest sequence number.
pub const MAX_SEQ_NO_KEY: &str = "max_seq_no";
/// An operation not yet given a sequence number.
pub const UNASSIGNED_SEQ_NO: i64 = -2;
/// No operation has been performed: the checkpoint before sequence number 0.
pub const NO_OPS_PERFORMED: i64 = -1;
/// A primary term not yet known.
pub const UNASSIGNED_PRIMARY_TERM: i64 = 0;

/// `SequenceNumbers.min`: the lower of the two, where a `current` of
/// [`NO_OPS_PERFORMED`] or [`UNASSIGNED_SEQ_NO`] means "none yet".
///
/// # Errors
///
/// An unassigned `seq_no` against an assigned `current`, which Java refuses.
pub fn min_seq_no(current: i64, seq_no: i64) -> Result<i64, &'static str> {
    pick(current, seq_no, i64::min)
}

/// `SequenceNumbers.max`, as [`min_seq_no`] for the higher.
///
/// # Errors
///
/// As [`min_seq_no`].
pub fn max_seq_no(current: i64, seq_no: i64) -> Result<i64, &'static str> {
    pick(current, seq_no, i64::max)
}

fn pick(current: i64, seq_no: i64, f: fn(i64, i64) -> i64) -> Result<i64, &'static str> {
    if current == NO_OPS_PERFORMED || current == UNASSIGNED_SEQ_NO {
        Ok(seq_no)
    } else if seq_no == UNASSIGNED_SEQ_NO {
        Err("sequence number must be assigned")
    } else {
        Ok(f(current, seq_no))
    }
}

/// `SequenceNumbers.CommitInfo`: what a Lucene commit's user data says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommitInfo {
    /// The highest sequence number in the commit.
    pub max_seq_no: i64,
    /// Every sequence number up to this one is in the commit.
    pub local_checkpoint: i64,
}

/// `SequenceNumbers.loadSeqNoInfoFromLuceneCommit`: both default to
/// [`NO_OPS_PERFORMED`] when absent.
///
/// # Errors
///
/// A value that is not a decimal `long`, as Java's `Long.parseLong` refuses.
pub fn load_commit_info<'a>(
    commit_data: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<CommitInfo, std::num::ParseIntError> {
    let mut info = CommitInfo {
        max_seq_no: NO_OPS_PERFORMED,
        local_checkpoint: NO_OPS_PERFORMED,
    };
    for (key, value) in commit_data {
        if key == LOCAL_CHECKPOINT_KEY {
            info.local_checkpoint = value.parse()?;
        } else if key == MAX_SEQ_NO_KEY {
            info.max_seq_no = value.parse()?;
        }
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported from SequenceNumbersTests.
    #[test]
    fn min_and_max_skip_the_sentinels() {
        assert_eq!(min_seq_no(NO_OPS_PERFORMED, 0), Ok(0));
        assert_eq!(min_seq_no(UNASSIGNED_SEQ_NO, 0), Ok(0));
        assert_eq!(
            min_seq_no(NO_OPS_PERFORMED, UNASSIGNED_SEQ_NO),
            Ok(UNASSIGNED_SEQ_NO)
        );
        assert_eq!(min_seq_no(3, 5), Ok(3));
        assert_eq!(min_seq_no(7, 5), Ok(5));
        assert!(min_seq_no(3, UNASSIGNED_SEQ_NO).is_err());
        assert_eq!(max_seq_no(NO_OPS_PERFORMED, 0), Ok(0));
        assert_eq!(max_seq_no(UNASSIGNED_SEQ_NO, 4), Ok(4));
        assert_eq!(max_seq_no(3, 5), Ok(5));
        assert_eq!(max_seq_no(7, 5), Ok(7));
        assert!(max_seq_no(3, UNASSIGNED_SEQ_NO).is_err());
    }

    #[test]
    fn commit_info_reads_both_keys_and_defaults_the_rest() {
        let info =
            load_commit_info([("local_checkpoint", "4"), ("x", "y"), ("max_seq_no", "9")]).unwrap();
        assert_eq!(
            info,
            CommitInfo {
                max_seq_no: 9,
                local_checkpoint: 4
            }
        );
        let none = load_commit_info([]).unwrap();
        assert_eq!(none.max_seq_no, NO_OPS_PERFORMED);
        assert_eq!(none.local_checkpoint, NO_OPS_PERFORMED);
        assert!(load_commit_info([("max_seq_no", "x")]).is_err());
    }
}
