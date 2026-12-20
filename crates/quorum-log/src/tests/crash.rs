//! AC-4: nothing answered is lost at a crash. A random request sequence
//! runs over a `MemDisk` that dies at every mutating call in turn; after
//! the crash and a reopen, every answered append is held with its bytes
//! (or trimmed by a trim some request sent) and every answered seal still
//! fences.

use std::collections::{BTreeMap, BTreeSet};

use super::*;

/// What the sequence sent and what was answered.
#[derive(Default)]
struct Seen {
    /// Answered entries: (writer, epoch, ordinal).
    held: BTreeSet<(&'static str, u64, u64)>,
    /// Answered seals: (writer, epoch).
    sealed: BTreeSet<(&'static str, u64)>,
    /// The highest trim any request sent, by (writer, epoch).
    trims: BTreeMap<(&'static str, u64), u64>,
}

fn bytes(w: &str, e: u64, o: u64) -> Vec<u8> {
    format!(
        "{w} e{e} o{o} {}",
        "x".repeat(
            usize::try_from(o.wrapping_rem(7))
                .unwrap()
                .saturating_mul(40)
        )
    )
    .into_bytes()
}

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0.wrapping_shr(33).checked_rem(n).unwrap_or(0)
    }
}

fn run(r: &QuorumReplica, seed: u64) -> Seen {
    const WRITERS: [&str; 2] = ["a", "b"];
    let mut rng = Lcg(seed);
    let mut seen = Seen::default();
    let mut epoch = [1u64; 2];
    let mut next = [0u64; 2];
    for _ in 0..80 {
        let i = rng.next(2) as usize;
        let w = WRITERS[i];
        let e = epoch[i];
        match rng.next(10) {
            0..=5 => {
                let o = next[i];
                let trim = if rng.next(3) == 0 {
                    o.saturating_sub(1)
                } else {
                    0
                };
                let trim = trim.max(seen.trims.get(&(w, e)).copied().unwrap_or(0));
                let entry = seen.trims.entry((w, e)).or_default();
                *entry = (*entry).max(trim);
                if put_with(r, w, e, 0, o, o.checked_sub(1), trim, &bytes(w, e, o)).is_ok() {
                    seen.held.insert((w, e, o));
                    next[i] = o.saturating_add(1);
                }
            }
            6 | 7 if next[i] > 0 => {
                let o = next[i].saturating_sub(1);
                if put_with(r, w, e, 0, o, o.checked_sub(1), 0, &bytes(w, e, o)).is_ok() {
                    seen.held.insert((w, e, o));
                }
            }
            8 => {
                if r.seal(w, e).is_ok() {
                    seen.sealed.insert((w, e));
                }
                epoch[i] = e.saturating_add(1);
                next[i] = 0;
            }
            _ => {
                let sealed = e.checked_sub(1).filter(|&s| seen.sealed.contains(&(w, s)));
                if let Some(s) = sealed
                    && let Ok(answer) = r.seal(w, s)
                {
                    let o = answer.last.map_or(0, |l| l.saturating_add(1));
                    if recover(r, w, s, 0, o, &bytes(w, s, o)).is_ok() {
                        seen.held.insert((w, s, o));
                    }
                }
            }
        }
    }
    seen
}

fn check(r: &QuorumReplica, seen: &Seen, k: u64) {
    for &(w, e, o) in &seen.held {
        r.seal(w, e).unwrap();
        match read(r, w, e, o, o) {
            Ok((entries, _)) => assert_eq!(
                entries,
                vec![(o, bytes(w, e, o))],
                "crash at op {k}: {w} e{e} o{o}"
            ),
            Err(Refusal::Trimmed { trim }) => {
                let sent = seen.trims.get(&(w, e)).copied().unwrap_or(0);
                assert!(
                    o < trim && trim <= sent,
                    "crash at op {k}: {w} e{e} o{o} trimmed at {trim}, sent {sent}"
                );
            }
            Err(other) => panic!("crash at op {k}: {w} e{e} o{o}: {other:?}"),
        }
    }
    for &(w, e) in &seen.sealed {
        let refused = put_with(r, w, e, 0, 1_000_000, Some(0), 0, b"zombie");
        assert!(
            matches!(refused, Err(Refusal::Fenced { .. })),
            "crash at op {k}: seal of {w} e{e} lost: {refused:?}"
        );
    }
}

#[test]
fn nothing_answered_is_lost_at_a_crash_at_any_call() {
    for seed in [1u64, 7, 42] {
        let d = MemDisk::default();
        let r = replica(&d, 2048);
        let start = d.ops();
        run(&r, seed);
        let total = d.ops().saturating_sub(start);
        drop(r);
        for k in 1..=total {
            let d = MemDisk::default();
            let r = replica(&d, 2048);
            d.fail_from(d.ops().saturating_add(k));
            let seen = run(&r, seed);
            drop(r);
            d.crash();
            let r = replica(&d, 2048);
            check(&r, &seen, k);
        }
    }
}

#[test]
fn a_clean_run_reopens_to_the_same_answers() {
    let d = MemDisk::default();
    let r = replica(&d, 2048);
    let seen = run(&r, 3);
    assert!(
        seen.held.len() > 20,
        "the sequence holds enough entries to mean something"
    );
    drop(r);
    d.crash();
    let r = replica(&d, 2048);
    check(&r, &seen, 0);
}
