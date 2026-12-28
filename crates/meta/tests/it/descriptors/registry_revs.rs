//! docs/specs/job-framework slice 2: the registry's change counters over the
//! three backends.

use oss_blob::S3Op::Put;
use oss_format::{MAX_REGISTRY_ENTRIES, registry_shard_of};
use oss_meta::AlertRegistry;

use crate::descriptors::{BASE, Backend, all, counted};

fn total(sent: &[(oss_blob::S3Op, u64)]) -> u64 {
    sent.iter().map(|(_, n)| n).sum()
}

fn registry(b: &Backend) -> AlertRegistry {
    AlertRegistry::new(std::sync::Arc::clone(&b.store), BASE).unwrap()
}

/// Tenants of one shard, for a test that needs two in the same register.
fn same_shard(first: &str, count: usize) -> Vec<String> {
    let shard = registry_shard_of(first);
    (0..)
        .map(|i| format!("peer-{i}"))
        .filter(|t| registry_shard_of(t) == shard)
        .take(count)
        .collect()
}

fn revs_registry(b: &Backend) -> AlertRegistry {
    registry(b).with_revs()
}

fn rev_of(r: &AlertRegistry, tenant: &str) -> Option<u32> {
    r.revs(registry_shard_of(tenant))
        .unwrap()
        .and_then(|(revs, _)| revs.rev(tenant))
}

/// docs/specs/job-framework slice 2: every kind of change moves the tenant's
/// counter, and a registry without counters writes no register for them.
#[test]
fn a_change_moves_the_tenants_counter_and_a_registry_without_counters_writes_none() {
    for b in all() {
        let r = revs_registry(&b);
        assert_eq!(rev_of(&r, "acme"), None);
        r.register("acme").unwrap();
        let first = rev_of(&r, "acme").expect("counted");
        r.register("acme").unwrap();
        assert_eq!(rev_of(&r, "acme"), Some(first + 1), "{:?}", b.kind);
        r.touch("acme").unwrap();
        assert_eq!(rev_of(&r, "acme"), Some(first + 2));
        // A removal is a change, and its counter is then dropped.
        assert!(r.unregister_unless("acme", &mut || Ok(false)).unwrap());
        assert_eq!(rev_of(&r, "acme"), None, "pruned with the tenant");
        // A removal that is refused changes nothing it has to count.
        r.register("acme").unwrap();
        let again = rev_of(&r, "acme").expect("counted");
        assert!(!r.unregister_unless("acme", &mut || Ok(true)).unwrap());
        assert_eq!(rev_of(&r, "acme"), Some(again));
        r.register("other").unwrap();
        assert!(rev_of(&r, "other").is_some());

        let plain = registry(&b);
        plain.register("quiet").unwrap();
        plain.touch("quiet").unwrap();
        assert_eq!(
            rev_of(&plain, "quiet"),
            None,
            "no counter without with_revs"
        );
    }
}

/// A reader that finds the shard's generation moved reads the counters and
/// finds the change in them.
#[test]
fn a_shard_that_moved_has_a_counter_that_moved_with_it() {
    for b in all() {
        let r = revs_registry(&b);
        r.register("acme").unwrap();
        let shard = registry_shard_of("acme");
        let (before_revs, before) = r.revs(shard).unwrap().unwrap();
        r.touch("acme").unwrap();
        let (revs, after) = r.revs(shard).unwrap().unwrap();
        assert_ne!(before, after, "{:?}", b.kind);
        assert_ne!(revs.rev("acme"), before_revs.rev("acme"));
    }
}

/// A tenant no shard names gets no counter, so touching ids at random cannot
/// fill the register.
#[test]
fn touching_a_tenant_no_shard_names_counts_and_names_nothing() {
    for b in all() {
        let r = revs_registry(&b);
        r.touch("ghost").unwrap();
        assert!(!r.is_registered("ghost").unwrap());
        assert_eq!(rev_of(&r, "ghost"), None);
        // A shard that exists without the tenant does not count it either.
        r.register("acme").unwrap();
        let mate = same_shard("acme", 1).remove(0);
        r.touch(&mate).unwrap();
        assert_eq!(rev_of(&r, &mate), None, "{:?}", b.kind);
    }
}

/// Registering and removing more tenants of one shard than a register holds
/// never fills the counters: each is pruned with its tenant.
#[test]
fn churning_past_the_bound_leaves_the_counters_room() {
    let b = all().into_iter().next().expect("a backend");
    let r = revs_registry(&b);
    let shard = registry_shard_of("seed");
    let tenants: Vec<String> = (0..)
        .map(|i| format!("churn {i}"))
        .filter(|t| registry_shard_of(t) == shard)
        .take(MAX_REGISTRY_ENTRIES + 8)
        .collect();
    for t in &tenants {
        r.register(t).unwrap();
        assert!(r.unregister_unless(t, &mut || Ok(false)).unwrap());
    }
    let (revs, _) = r.revs(shard).unwrap().unwrap();
    assert!(revs.is_empty(), "{}", revs.len());
    r.register("seed").unwrap();
}

/// A register left full of counters whose tenants are gone (a removal that
/// stopped after its swap) is pruned by the next change instead of refusing it.
#[test]
fn a_register_full_of_dead_counters_is_pruned_by_the_next_change() {
    let b = all().into_iter().next().expect("a backend");
    let r = revs_registry(&b);
    let shard = registry_shard_of("seed");
    let mut full = oss_format::RegistryRevs::new();
    let ghosts: Vec<String> = (0..)
        .map(|i| format!("ghost-{i}"))
        .filter(|t| registry_shard_of(t) == shard)
        .take(MAX_REGISTRY_ENTRIES)
        .collect();
    for g in &ghosts {
        full.bump(g).unwrap();
    }
    let key = oss_format::registry_rev_key_in(BASE, "alerting", shard).unwrap();
    b.store.create_register(&key, &full.to_bytes()).unwrap();
    r.register("seed").unwrap();
    let (revs, _) = r.revs(shard).unwrap().unwrap();
    assert_eq!(revs.len(), 1, "only the named tenant keeps a counter");
    assert!(revs.rev("seed").is_some());
}

/// The cost of counters: a change adds one read and one swap of the register,
/// and a registry without them adds nothing.
#[test]
fn counters_add_one_read_and_one_write_to_a_change_and_none_when_off() {
    for b in all() {
        let off = registry(&b);
        off.register("warm").unwrap();
        let (_, plain) = counted(b.meter(), || off.register("acme").unwrap());
        let on = revs_registry(&b);
        on.register("warm").unwrap();
        let (_, with) = counted(b.meter(), || on.register("acme").unwrap());
        let puts = |sent: &[(oss_blob::S3Op, u64)]| {
            sent.iter()
                .filter(|(op, _)| *op == Put)
                .map(|(_, n)| n)
                .sum::<u64>()
        };
        assert_eq!(
            puts(&with),
            puts(&plain) + 1,
            "{:?}: one more write",
            b.kind
        );
        // One more read, which a backend may count as a get and a range get.
        let extra = total(&with) - total(&plain);
        assert!(
            (2..=3).contains(&extra),
            "{:?}: {with:?} against {plain:?}",
            b.kind
        );
    }
}

/// docs/specs/job-framework slice 2a: a reader racing a writer's `touch`
/// never sees the shard move without the counter having moved at least as
/// often. Every generation the reader observes is one swap, and every swap is
/// preceded by a bump, so the counter read after the shard is at least the
/// starting counter plus the distinct moves seen.
#[test]
fn a_reader_racing_touches_never_sees_the_shard_ahead_of_its_counter() {
    const TOUCHES: u32 = 40;
    for b in all() {
        let writer = revs_registry(&b);
        writer.register("acme").unwrap();
        let shard = registry_shard_of("acme");
        let start = rev_of(&writer, "acme").expect("counted");
        let (_, mut seen) = writer.tenants_at(shard).unwrap();
        let reader = revs_registry(&b);
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                for _ in 0..TOUCHES {
                    writer.touch("acme").unwrap();
                }
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            });
            let mut moves = 0u32;
            loop {
                let finished = done.load(std::sync::atomic::Ordering::SeqCst);
                let (_, generation) = reader.tenants_at(shard).unwrap();
                if generation != seen {
                    seen = generation;
                    moves += 1;
                    let rev = rev_of(&reader, "acme").expect("counted");
                    assert!(
                        rev >= start + moves,
                        "{:?}: {moves} moves but counter {rev} from {start}",
                        b.kind
                    );
                }
                if finished {
                    break;
                }
            }
            assert!(moves > 0, "{:?}: the reader saw no move", b.kind);
        });
        assert_eq!(rev_of(&reader, "acme"), Some(start + TOUCHES));
    }
}
