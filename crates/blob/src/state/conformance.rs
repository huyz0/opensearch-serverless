//! A conformance kit for [`StateStore`] backends. [`check`] runs every
//! guarantee the roles rely on against one client, [`check_size_bound`]
//! checks the backend's `max_value`, and [`check_shared`] runs the
//! cross-client checks against two clients of one store. Each returns the
//! first violation found. A new backend passes all three before any role
//! uses it. The kit is necessary, not sufficient: its sequential checks
//! cannot catch a backend that serves stale reads from a lagging replica;
//! a consensus backend also needs a linearizability checker over
//! concurrent histories. `tests/state_conformance_faults.rs` plants faulty backends and
//! lists, for each check, the fault that makes it fail, or why none can.
//!
//! An `Err` from a write is ambiguous (it may have applied), so the kit
//! treats an error during the race as a lost race and judges the outcome
//! by what a read finds afterwards.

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
        // ALLOC: one short description, on the failure path of a test kit.
        detail: format!("{detail:?}"),
    })
}

fn ok<T>(check: &'static str, r: Result<T, BlobError>) -> Checked<T> {
    r.or_else(|e| fail(check, e))
}

// ALLOC: one short key, the prefix plus a name; the kit writes a dozen.
fn key(prefix: &str, name: &str) -> String {
    format!("{prefix}{name}")
}

type Value = Option<(u64, Vec<u8>)>;

fn read_value(store: &dyn StateStore, key: &str, check: &'static str) -> Checked<Value> {
    let mut buf = [0u8; 64];
    let found = ok(check, store.read(key, &mut buf))?;
    // ALLOC: a value of at most 64 bytes, the kit's own.
    Ok(found.map(|r| (r.generation, buf[..r.len].to_vec())))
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

fn applied(check: &'static str, outcome: Result<SwapOutcome, BlobError>) -> Checked<u64> {
    match ok(check, outcome)? {
        SwapOutcome::Applied(g) if g != ABSENT_GENERATION => Ok(g),
        other => fail(check, other),
    }
}

fn conflicts(check: &'static str, outcome: Result<SwapOutcome, BlobError>) -> Checked<()> {
    match ok(check, outcome)? {
        SwapOutcome::Conflict(_) => Ok(()),
        other => fail(check, other),
    }
}

// A conflict that names a generation names the one held; `None` (an
// object store that was refused without being told) is allowed.
fn conflicts_naming(
    check: &'static str,
    outcome: Result<SwapOutcome, BlobError>,
    held: u64,
) -> Checked<()> {
    match ok(check, outcome)? {
        SwapOutcome::Conflict(None) => Ok(()),
        SwapOutcome::Conflict(Some(g)) if g == held => Ok(()),
        SwapOutcome::Conflict(Some(g)) => fail("conflict_names_held", (g, held)),
        other => fail(check, other),
    }
}

// The length an object store lists for a register of `len` value bytes.
fn stored(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX).saturating_add(8)
}

/// Runs every single-client check against `store`, under keys starting
/// with `prefix`, which must hold no keys yet. Deletes what it wrote when
/// every check passes.
///
/// # Errors
///
/// The first [`Violation`] found.
pub fn check(store: &dyn StateStore, prefix: &str) -> Result<(), Violation> {
    let reg = key(prefix, "reg");
    let g1 = create_then_read(store, &reg)?;
    let g2 = swaps(store, &reg, g1)?;
    let g3 = delete_and_recreate(store, &reg, g1, g2)?;
    let g4 = swap_creates(store, &key(prefix, "fresh"))?;
    race(store, &key(prefix, "race/"))?;
    let listed = listing(store, &key(prefix, "list/"))?;
    let _ = store.delete(&reg, g3);
    let _ = store.delete(&key(prefix, "fresh"), g4);
    for (k, g) in listed {
        let _ = store.delete(&k, g);
    }
    Ok(())
}

/// Checks that a value of exactly `store.max_value()` bytes is stored and
/// one byte more is refused without changing the register.
///
/// # Errors
///
/// The first [`Violation`] found.
pub fn check_size_bound(store: &dyn StateStore, prefix: &str) -> Result<(), Violation> {
    let k = key(prefix, "big");
    let over = key(prefix, "big-over");
    let max = store.max_value();
    // ALLOC: max_value() bytes, plus one more and a read buffer of the same
    // size; test support only.
    let mut value = vec![b'v'; max];
    let mut buf = vec![0u8; max.saturating_add(1)];
    let g = applied("max_value_accepted", store.create(&k, &value))?;
    match store.read(&k, &mut buf) {
        Ok(Some(r)) if r.generation == g && buf.get(..r.len) == Some(&value[..]) => {}
        other => return fail("max_value_reads_back", other.map(|r| r.map(|r| r.len))),
    }
    value.push(b'v');
    if let Ok(SwapOutcome::Applied(g2)) = store.swap(&k, g, &value) {
        let _ = store.delete(&k, g2);
        return fail("over_max_value_refused", max);
    }
    if let Ok(SwapOutcome::Applied(g2)) = store.create(&over, &value) {
        let _ = store.delete(&over, g2);
        return fail("over_max_value_create_refused", max);
    }
    let held = match store.read(&k, &mut buf) {
        Ok(Some(r)) => Some((r.generation, r.len)),
        Ok(None) => None,
        Err(e) => return fail("over_max_value_refused", e),
    };
    if held != Some((g, max)) || !ok("over_max_value_refused", store.delete(&k, g))? {
        return fail("over_max_value_refused", (held, g));
    }
    Ok(())
}

/// Runs the cross-client checks: `a` and `b` are two clients of one store,
/// such as two nodes. A write through one is seen by a read and a listing
/// through the other, and a client that remembers a superseded generation
/// is refused.
///
/// # Errors
///
/// The first [`Violation`] found.
pub fn check_shared(a: &dyn StateStore, b: &dyn StateStore, prefix: &str) -> Result<(), Violation> {
    let k = key(prefix, "shared/k");
    let g1 = applied("shared_create", a.create(&k, b"a"))?;
    expect_value(b, &k, (g1, b"a"), "shared_read_after_write")?;
    if listed_keys(b, &key(prefix, "shared/"), "shared_list_after_write")? != [k.as_str()] {
        return fail("shared_list_after_write", &k);
    }
    let g2 = applied("shared_swap", b.swap(&k, g1, b"b"))?;
    conflicts("shared_stale_swap_conflicts", a.swap(&k, g1, b"x"))?;
    expect_value(a, &k, (g2, b"b"), "shared_read_after_write")?;
    if ok("shared_stale_delete", a.delete(&k, g1))? {
        return fail(
            "shared_stale_delete",
            "deleted at a generation another client replaced",
        );
    }
    if !ok("shared_delete", a.delete(&k, g2))? {
        return fail("shared_delete", "refused at the current generation");
    }
    if let Some(found) = read_value(b, &k, "shared_delete")? {
        return fail("shared_delete", found);
    }
    let left = listed_keys(b, &key(prefix, "shared/"), "shared_list_after_delete")?;
    if !left.is_empty() {
        return fail("shared_list_after_delete", left);
    }
    Ok(())
}

// ALLOC: the keys of one page of at most ten, test support only.
fn listed_keys(store: &dyn StateStore, prefix: &str, check: &'static str) -> Checked<Vec<String>> {
    let mut seen = Vec::with_capacity(4);
    // LIST: one bounded page, the guarantee under check.
    ok(
        check,
        store.list(prefix, None, 10, &mut |k, _| seen.push(key(k, ""))),
    )?;
    Ok(seen)
}

fn create_then_read(store: &dyn StateStore, reg: &str) -> Checked<u64> {
    if let Some(found) = read_value(store, reg, "read_absent")? {
        return fail("read_absent", found);
    }
    let g = applied("create_applies", store.create(reg, b"a"))?;
    expect_value(store, reg, (g, b"a"), "create_then_read")?;
    conflicts_naming("create_present_conflicts", store.create(reg, b"x"), g)?;
    expect_value(store, reg, (g, b"a"), "create_present_conflicts")?;
    Ok(g)
}

fn swaps(store: &dyn StateStore, reg: &str, g: u64) -> Checked<u64> {
    for stale in [g.wrapping_add(7), ABSENT_GENERATION] {
        conflicts("swap_stale_conflicts", store.swap(reg, stale, b"x"))?;
    }
    conflicts_naming(
        "swap_stale_conflicts",
        store.swap(reg, g.wrapping_add(7), b"x"),
        g,
    )?;
    expect_value(store, reg, (g, b"a"), "swap_stale_conflicts")?;
    let g2 = applied("swap_current_applies", store.swap(reg, g, b"b"))?;
    if g2 <= g {
        return fail("swap_generation_increases", (g, g2));
    }
    expect_value(store, reg, (g2, b"b"), "swap_current_applies")?;
    let none = key(reg, "-none");
    conflicts_naming(
        "swap_absent_key_conflicts",
        store.swap(&none, g, b"x"),
        ABSENT_GENERATION,
    )?;
    if let Some(found) = read_value(store, &none, "swap_absent_key_conflicts")? {
        return fail("swap_absent_key_conflicts", found);
    }
    Ok(g2)
}

fn delete_and_recreate(store: &dyn StateStore, reg: &str, g1: u64, g2: u64) -> Checked<u64> {
    let none = key(reg, "-none");
    if ok("delete_absent_is_false", store.delete(&none, g1))?
        || ok(
            "delete_absent_is_false",
            store.delete(&none, ABSENT_GENERATION),
        )?
    {
        return fail(
            "delete_absent_is_false",
            "deleted a key that was never written",
        );
    }
    if ok("delete_wrong_generation", store.delete(reg, g1))? {
        return fail(
            "delete_wrong_generation",
            "deleted at a superseded generation",
        );
    }
    if !ok("delete_current", store.delete(reg, g2))? {
        return fail("delete_current", "refused at the current generation");
    }
    if let Some(found) = read_value(store, reg, "delete_current")? {
        return fail("delete_current", found);
    }
    let g3 = applied("recreate", store.create(reg, b"c"))?;
    for old in [g1, g2] {
        conflicts(
            "recreate_refuses_old_generation",
            store.swap(reg, old, b"x"),
        )?;
    }
    expect_value(store, reg, (g3, b"c"), "recreate_refuses_old_generation")?;
    Ok(g3)
}

// A swap from absent creates, at a generation unlike the one before a
// delete: the ABA case a deterministic first generation would allow.
fn swap_creates(store: &dyn StateStore, fresh: &str) -> Checked<u64> {
    let g1 = applied(
        "swap_from_absent_creates",
        store.swap(fresh, ABSENT_GENERATION, b"f"),
    )?;
    expect_value(store, fresh, (g1, b"f"), "swap_from_absent_creates")?;
    if !ok("swap_from_absent_creates", store.delete(fresh, g1))? {
        return fail(
            "swap_from_absent_creates",
            "refused delete at the current generation",
        );
    }
    let g2 = applied(
        "swap_from_absent_creates",
        store.swap(fresh, ABSENT_GENERATION, b"g"),
    )?;
    conflicts(
        "swap_recreate_refuses_old_generation",
        store.swap(fresh, g1, b"x"),
    )?;
    expect_value(
        store,
        fresh,
        (g2, b"g"),
        "swap_recreate_refuses_old_generation",
    )?;
    Ok(g2)
}

/// Rounds the race may take before one has a winner.
pub const RACE_ROUNDS: usize = 5;

// Races until a round has a winner: a round where every racer's answer was
// ambiguous (an error or `Conflict(None)`) proves nothing about atomicity,
// though its outcome is still checked.
fn race(store: &dyn StateStore, prefix: &str) -> Checked<()> {
    for round in ["0", "1", "2", "3", "4"].iter().take(RACE_ROUNDS) {
        if race_round(store, &key(prefix, round))? {
            return Ok(());
        }
    }
    fail("race_never_settles", RACE_ROUNDS)
}

// One round; true when a racer won.
fn race_round(store: &dyn StateStore, reg: &str) -> Checked<bool> {
    let g = applied("race", store.create(reg, b"0"))?;
    // ALLOC: one outcome a racer, RACERS of them.
    let outcomes: Vec<_> = std::thread::scope(|s| {
        // ALLOC: one handle a racer, RACERS of them.
        let racers: Vec<_> = RACER_VALUES
            .iter()
            .map(|v| {
                (
                    *v,
                    s.spawn(move || store.swap(reg, g, std::slice::from_ref(v))),
                )
            })
            // ALLOC: RACERS handles.
            .collect();
        // ALLOC: RACERS outcomes.
        racers.into_iter().map(|(v, r)| (v, r.join())).collect()
    });
    let mut winner = None;
    let mut ambiguous = 0usize;
    for (value, outcome) in outcomes {
        match outcome {
            Ok(Ok(SwapOutcome::Applied(g2))) if winner.is_none() => winner = Some((g2, value)),
            Ok(Ok(SwapOutcome::Applied(g2))) => return fail("race_one_applies", (winner, g2)),
            Ok(Ok(SwapOutcome::Conflict(Some(_)))) => {}
            Ok(Ok(SwapOutcome::Conflict(None)) | Err(_)) => {
                ambiguous = ambiguous.saturating_add(1);
            }
            Err(_) => return fail("race", "a racer panicked"),
        }
    }
    let found = read_value(store, reg, "race_winner_holds")?;
    let holds = match (winner, &found) {
        (Some((g2, v)), Some((held, value))) => *held == g2 && value[..] == [v],
        // No racer won, some ambiguously: one of their writes may have
        // applied, so the register holds the start or one racer's value
        // at a later generation.
        (None, Some((held, value))) if ambiguous > 0 => {
            (*held == g && value[..] == *b"0")
                || (*held > g && value.len() == 1 && RACER_VALUES.contains(&value[0]))
        }
        _ => false,
    };
    if !holds {
        return fail("race_winner_holds", (winner, found, ambiguous));
    }
    if let Some((held, _)) = found {
        let _ = store.delete(reg, held);
    }
    Ok(winner.is_some())
}

type Page = (Vec<(String, u64)>, bool);

fn listing(store: &dyn StateStore, prefix: &str) -> Checked<Vec<(String, u64)>> {
    // ALLOC: four keys the listing writes and later deletes.
    let mut made = Vec::with_capacity(4);
    for (name, value) in [("c", &b"ccc"[..]), ("a", b"a"), ("b", b"bb")] {
        let k = key(prefix, name);
        let g = applied("listing", store.create(&k, value))?;
        made.push((k, g));
    }
    let outside = key(prefix.strip_suffix('/').unwrap_or(prefix), "x");
    if let SwapOutcome::Applied(g) = ok("listing", store.create(&outside, b""))? {
        made.push((outside, g));
    }
    let page = |after: Option<&str>, max: usize| -> Checked<Page> {
        // ALLOC: at most three keys a page.
        let mut seen = Vec::with_capacity(3);
        // LIST: one bounded page, the guarantee under check.
        let got = ok(
            "listing",
            store.list(prefix, after, max, &mut |k, n| seen.push((key(k, ""), n))),
        )?;
        if got.keys != seen.len() {
            return fail("list_counts_keys", (got, seen));
        }
        Ok((seen, got.truncated))
    };
    // ALLOC: at most three expected keys.
    let want = |ks: &[(&str, usize)], more: bool| -> Page {
        (
            ks.iter()
                .map(|(k, n)| (key(prefix, k), stored(*n)))
                // ALLOC: at most three expected keys.
                .collect(),
            more,
        )
    };
    let (a, b, c) = (("a", 1), ("b", 2), ("c", 3));
    let all = page(None, 10)?;
    if all
        .0
        .iter()
        .map(|(k, _)| k)
        .ne(want(&[a, b, c], false).0.iter().map(|(k, _)| k))
    {
        return fail("list_in_byte_order", all);
    }
    if all != want(&[a, b, c], false) {
        return fail("list_reports_size", all);
    }
    let before = prefix.strip_suffix('/').unwrap_or(prefix);
    let from_before = page(Some(before), 10)?;
    if from_before != want(&[a, b, c], false) {
        return fail("list_cursor_before_prefix", from_before);
    }
    let after = page(Some(&key(prefix, "a")), 10)?;
    if after != want(&[b, c], false) {
        return fail("list_after_cursor", after);
    }
    let between = page(Some(&key(prefix, "aa")), 10)?;
    if between != want(&[b, c], false) {
        return fail("list_cursor_between_keys", between);
    }
    let short = page(None, 2)?;
    if short != want(&[a, b], true) {
        return fail("list_page_bound", short);
    }
    let exact = page(None, 3)?;
    if exact != want(&[a, b, c], false) {
        return fail("list_page_exact", exact);
    }
    // ALLOC: one short key.
    let (ka, ga) = made[1].clone();
    let ga2 = applied("list_size_after_swap", store.swap(&ka, ga, b"aaaa"))?;
    made[1].1 = ga2;
    let grown = page(None, 10)?;
    if grown != want(&[("a", 4), b, c], false) {
        return fail("list_size_after_swap", grown);
    }
    let (kb, gb) = made.remove(2);
    if !ok("list_after_delete", store.delete(&kb, gb))? {
        return fail(
            "list_after_delete",
            "refused delete at the current generation",
        );
    }
    let rest = page(None, 10)?;
    if rest != want(&[("a", 4), c], false) {
        return fail("list_after_delete", rest);
    }
    Ok(made)
}
