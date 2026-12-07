//! A conformance kit for [`StateStore`] backends: [`check`] runs every
//! guarantee the roles rely on against one backend and returns the first
//! violation it finds. A new backend passes it before any role uses it;
//! `tests/state_conformance_faults.rs` plants a faulty backend for each kind of check, so
//! the kit itself is seen failing.

use std::fmt;

use super::StateStore;
use crate::error::BlobError;
use crate::register::{ABSENT_GENERATION, SwapOutcome};

/// Threads that race one swap in [`check`].
pub const RACERS: usize = 8;

// One distinct value for each racer.
const RACER_VALUES: [u8; RACERS] = *b"12345678";

/// What a backend got wrong: the check's name and what it saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Violation {
    /// The check that failed, e.g. `"swap_stale_conflicts"`.
    pub check: &'static str,
    /// What the backend answered instead.
    pub detail: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.check, self.detail)
    }
}

impl std::error::Error for Violation {}

type Checked<T> = Result<T, Violation>;

fn fail<T>(check: &'static str, detail: impl fmt::Debug) -> Checked<T> {
    Err(Violation {
        check,
        // ALLOC: the kit's own few short keys and values, test support only.
        detail: format!("{detail:?}"),
    })
}

fn ok<T>(check: &'static str, r: Result<T, BlobError>) -> Checked<T> {
    r.or_else(|e| fail(check, e))
}

/// Runs every check against `store`, under keys starting with `prefix`,
/// which must hold no keys yet. Deletes what it wrote when every check
/// passes.
///
/// # Errors
///
/// The first [`Violation`] found.
pub fn check(store: &dyn StateStore, prefix: &str) -> Result<(), Violation> {
    // ALLOC: the kit's own few short keys and values, test support only.
    let key = format!("{prefix}reg");
    let g1 = create_then_read(store, &key)?;
    let g2 = swaps(store, &key, g1)?;
    let g3 = delete_and_recreate(store, &key, g1, g2)?;
    // ALLOC: the kit's own few short keys and values, test support only.
    race(store, &format!("{prefix}race"))?;
    // ALLOC: the kit's own few short keys and values, test support only.
    let listed = listing(store, &format!("{prefix}list/"))?;
    let _ = store.delete(&key, g3);
    for (k, g) in listed {
        let _ = store.delete(&k, g);
    }
    Ok(())
}

fn read_value(
    store: &dyn StateStore,
    key: &str,
    check: &'static str,
) -> Checked<Option<(u64, Vec<u8>)>> {
    let mut buf = [0u8; 64];
    // ALLOC: the kit's own few short keys and values, test support only.
    Ok(ok(check, store.read(key, &mut buf))?.map(|r| (r.generation, buf[..r.len].to_vec())))
}

fn expect_value(
    store: &dyn StateStore,
    key: &str,
    want: (u64, &[u8]),
    check: &'static str,
) -> Checked<()> {
    match read_value(store, key, check)? {
        Some((g, v)) if g == want.0 && v == want.1 => Ok(()),
        other => fail(check, other),
    }
}

fn create_then_read(store: &dyn StateStore, key: &str) -> Checked<u64> {
    if read_value(store, key, "read_absent")?.is_some() {
        return fail("read_absent", "a register under an unused prefix");
    }
    let g = match ok("create_applies", store.create(key, b"a"))? {
        SwapOutcome::Applied(g) if g != ABSENT_GENERATION => g,
        other => return fail("create_applies", other),
    };
    expect_value(store, key, (g, b"a"), "create_then_read")?;
    match ok("create_present_conflicts", store.create(key, b"x"))? {
        SwapOutcome::Conflict(_) => {}
        other => return fail("create_present_conflicts", other),
    }
    expect_value(store, key, (g, b"a"), "create_present_conflicts")?;
    Ok(g)
}

fn swaps(store: &dyn StateStore, key: &str, g: u64) -> Checked<u64> {
    for stale in [g.wrapping_add(7), ABSENT_GENERATION] {
        match ok("swap_stale_conflicts", store.swap(key, stale, b"x"))? {
            SwapOutcome::Conflict(_) => {}
            other => return fail("swap_stale_conflicts", other),
        }
    }
    expect_value(store, key, (g, b"a"), "swap_stale_conflicts")?;
    let g2 = match ok("swap_current_applies", store.swap(key, g, b"b"))? {
        SwapOutcome::Applied(g2) if g2 != g && g2 != ABSENT_GENERATION => g2,
        other => return fail("swap_current_applies", other),
    };
    expect_value(store, key, (g2, b"b"), "swap_current_applies")?;
    match ok(
        "swap_absent_key_conflicts",
        // ALLOC: the kit's own few short keys and values, test support only.
        store.swap(&format!("{key}-none"), g, b"x"),
    )? {
        SwapOutcome::Conflict(_) => Ok(g2),
        other => fail("swap_absent_key_conflicts", other),
    }
}

fn delete_and_recreate(store: &dyn StateStore, key: &str, g1: u64, g2: u64) -> Checked<u64> {
    if ok("delete_wrong_generation", store.delete(key, g1))? {
        return fail(
            "delete_wrong_generation",
            "deleted at a superseded generation",
        );
    }
    if !ok("delete_current", store.delete(key, g2))? {
        return fail("delete_current", "refused at the current generation");
    }
    if let Some(found) = read_value(store, key, "delete_current")? {
        return fail("delete_current", found);
    }
    let g3 = match ok("recreate", store.create(key, b"c"))? {
        SwapOutcome::Applied(g3) => g3,
        other => return fail("recreate", other),
    };
    for old in [g1, g2] {
        match ok(
            "recreate_refuses_old_generation",
            store.swap(key, old, b"x"),
        )? {
            SwapOutcome::Conflict(_) => {}
            other => return fail("recreate_refuses_old_generation", other),
        }
    }
    expect_value(store, key, (g3, b"c"), "recreate_refuses_old_generation")?;
    Ok(g3)
}

fn race(store: &dyn StateStore, key: &str) -> Checked<()> {
    let g = match ok("race", store.create(key, b"0"))? {
        SwapOutcome::Applied(g) => g,
        other => return fail("race", other),
    };
    let outcomes: Vec<_> = std::thread::scope(|s| {
        let racers: Vec<_> = RACER_VALUES
            .iter()
            .map(|v| s.spawn(move || store.swap(key, g, std::slice::from_ref(v))))
            // ALLOC: the kit's own few short keys and values, test support only.
            .collect();
        // ALLOC: the kit's own few short keys and values, test support only.
        racers.into_iter().map(|r| r.join()).collect()
    });
    // ALLOC: the kit's own few short keys and values, test support only.
    let mut applied = Vec::new();
    for outcome in outcomes {
        match outcome {
            Ok(Ok(SwapOutcome::Applied(g2))) => applied.push(g2),
            Ok(Ok(SwapOutcome::Conflict(_))) => {}
            other => return fail("race", other),
        }
    }
    let [winner] = applied[..] else {
        return fail("race_one_applies", applied);
    };
    let _ = store.delete(key, winner);
    Ok(())
}

fn listing(store: &dyn StateStore, prefix: &str) -> Checked<Vec<(String, u64)>> {
    // ALLOC: the kit's own few short keys and values, test support only.
    let mut made = Vec::new();
    for name in ["c", "a", "b"] {
        // ALLOC: the kit's own few short keys and values, test support only.
        let key = format!("{prefix}{name}");
        match ok("listing", store.create(&key, b""))? {
            SwapOutcome::Applied(g) => made.push((key, g)),
            other => return fail("listing", other),
        }
    }
    // ALLOC: the kit's own few short keys and values, test support only.
    let outside = format!("{}x", prefix.strip_suffix('/').unwrap_or(prefix));
    if let SwapOutcome::Applied(g) = ok("listing", store.create(&outside, b""))? {
        made.push((outside, g));
    }
    let page = |after: Option<&str>, max: usize| -> Checked<(Vec<String>, bool)> {
        // ALLOC: the kit's own few short keys and values, test support only.
        let mut seen = Vec::new();
        let got = ok(
            "listing",
            // ALLOC: the kit's own few short keys and values, test support only.
            // LIST: one bounded page, the guarantee under check.
            store.list(prefix, after, max, &mut |k| seen.push(k.to_owned())),
        )?;
        if got.keys != seen.len() {
            return fail("list_counts_keys", (got, seen));
        }
        Ok((seen, got.truncated))
    };
    let names =
        // ALLOC: the kit's own few short keys and values, test support only.
        |ks: &[&str]| -> Vec<String> { ks.iter().map(|k| format!("{prefix}{k}")).collect() };
    let all = page(None, 10)?;
    if all != (names(&["a", "b", "c"]), false) {
        return fail("list_in_byte_order", all);
    }
    // ALLOC: the kit's own few short keys and values, test support only.
    let after = page(Some(&format!("{prefix}a")), 10)?;
    if after != (names(&["b", "c"]), false) {
        return fail("list_after_cursor", after);
    }
    let short = page(None, 2)?;
    if short != (names(&["a", "b"]), true) {
        return fail("list_page_bound", short);
    }
    Ok(made)
}
