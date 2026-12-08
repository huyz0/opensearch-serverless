//! A held shard's copies joined into runs: the files of a set not on disk
//! yet, touching files of one blob read with one GET and kept under one
//! local key, each file checked against its own footer
//! (docs/specs/ebs-holder-copies).

use oss_blob::copy::plan_runs;

use super::named::Run;
use super::{LocalCopies, Owned};

/// The most bytes one joined run reads: a larger file goes alone. Bounds
/// how long one paced GET stays open and what a corrupt byte costs again.
pub(super) const MAX_RUN_BYTES: u64 = 16 << 20;

/// `files` (sorted, as a set holds them) joined into runs of touching
/// files of one blob, each at most [`MAX_RUN_BYTES`] unless one file is
/// larger, with each run's files' lengths.
pub(super) fn runs(files: &[&Run]) -> Vec<(Owned, Vec<u64>)> {
    let planned = plan_runs(&mut files.iter().map(|(k, o, l)| (&**k, *o, *l)));
    // ALLOC: at most one run a file of the set, bounded by the request.
    let mut out: Vec<(Owned, Vec<u64>)> = Vec::with_capacity(planned.len());
    for run in planned {
        let mut offset = run.offset;
        // ALLOC: one length a file, bounded by the request.
        let mut lens: Vec<u64> = Vec::new();
        let mut len = 0_u64;
        for file in run.files {
            if !lens.is_empty() && len.saturating_add(file) > MAX_RUN_BYTES {
                // ALLOC: one key a run, bounded by the request's files.
                out.push(((run.key.to_owned(), offset, len), std::mem::take(&mut lens)));
                offset = offset.saturating_add(len);
                len = 0;
            }
            len = len.saturating_add(file);
            lens.push(file);
        }
        if !lens.is_empty() {
            // ALLOC: one key a run, bounded by the request's files.
            out.push(((run.key.to_owned(), offset, len), lens));
        }
    }
    out
}

impl LocalCopies {
    /// The extents of `set` not held on disk now, by a run of their own or
    /// a wider one: a file already held splits the runs around it.
    pub(super) fn not_on_disk<'a>(&self, set: &'a [Run]) -> Vec<&'a Run> {
        set.iter()
            .filter(|run| {
                let (key, offset, len) = (&*run.0, run.1, run.2);
                self.extents.covering(key, offset, len).is_none_or(|held| {
                    // ALLOC: one key a held file checked, bounded by the request.
                    let file = (key.to_owned(), offset, len);
                    // A copy of exactly this extent may still be running (the
                    // index takes it before the GET): wait for it rather than
                    // read the file again in a run of another shape. No claim
                    // is held here, so this cannot wait in a ring.
                    if held == (offset, len) {
                        drop(self.shared.claim(&file));
                    }
                    !self.on_disk(&file, held)
                })
            })
            // ALLOC: one borrowed entry a file of the set.
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn run(key: &str, offset: u64, len: u64) -> Run {
        (Arc::from(key), offset, len)
    }

    #[test]
    fn touching_files_join_up_to_the_bound_and_a_large_file_goes_alone() {
        let set = [
            run("a", 0, 10),
            run("a", 10, 20),
            run("a", 40, 5), // a gap: a run of its own
            run("b", 0, MAX_RUN_BYTES - 1),
            run("b", MAX_RUN_BYTES - 1, 2), // past the bound: apart
            run("c", 0, MAX_RUN_BYTES + 1), // larger than the bound: alone
            run("c", MAX_RUN_BYTES + 1, 1),
            // Exactly the bound joins; three splits keep each offset.
            run("d", 0, MAX_RUN_BYTES / 2),
            run("d", MAX_RUN_BYTES / 2, MAX_RUN_BYTES / 2),
            run("d", MAX_RUN_BYTES, 3),
            run("d", MAX_RUN_BYTES + 3, MAX_RUN_BYTES),
            run("d", 2 * MAX_RUN_BYTES + 3, 7),
        ];
        let borrowed: Vec<&Run> = set.iter().collect();
        let got = runs(&borrowed);
        let want: Vec<(Owned, Vec<u64>)> = vec![
            (("a".to_owned(), 0, 30), vec![10, 20]),
            (("a".to_owned(), 40, 5), vec![5]),
            (
                ("b".to_owned(), 0, MAX_RUN_BYTES - 1),
                vec![MAX_RUN_BYTES - 1],
            ),
            (("b".to_owned(), MAX_RUN_BYTES - 1, 2), vec![2]),
            (
                ("c".to_owned(), 0, MAX_RUN_BYTES + 1),
                vec![MAX_RUN_BYTES + 1],
            ),
            (("c".to_owned(), MAX_RUN_BYTES + 1, 1), vec![1]),
            (
                ("d".to_owned(), 0, MAX_RUN_BYTES),
                vec![MAX_RUN_BYTES / 2, MAX_RUN_BYTES / 2],
            ),
            (("d".to_owned(), MAX_RUN_BYTES, 3), vec![3]),
            (
                ("d".to_owned(), MAX_RUN_BYTES + 3, MAX_RUN_BYTES),
                vec![MAX_RUN_BYTES],
            ),
            (("d".to_owned(), 2 * MAX_RUN_BYTES + 3, 7), vec![7]),
        ];
        assert_eq!(got, want);
    }
}
