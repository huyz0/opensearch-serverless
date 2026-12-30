//! docs/specs/cluster-config/SPEC.md, AC-3 and AC-4: the cluster config
//! register.

use std::sync::Arc;

use oss_blob::S3Op::{Get, GetRange, Put};
use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobError, BlobStore};
use oss_meta::{ClusterConfig, ClusterSettings, MetaError, Setting, SettingsRefused};

use crate::descriptors::probe::{Quirk, Quirky};
use crate::descriptors::{BASE, Backend, all, counted};

// What a Java node stored after two updates (fixtures/cluster-config).
const JAVA_STORED: &str = r#"{"cluster":{"routing":{"allocation":{"enable":"all"}}},"indices":{"recovery":{"max_bytes_per_sec":"50mb"}},"search":{"max_buckets":"20000"}}"#;

fn config(b: &Backend) -> ClusterConfig {
    ClusterConfig::new(Arc::clone(&b.store), BASE).unwrap()
}

fn value(text: &str) -> Setting {
    Setting::Value(text.to_owned())
}

#[test]
fn nothing_set_reads_empty_in_one_request() {
    for b in all() {
        let c = config(&b);
        let (got, sent) = counted(b.meter(), || c.read(&mut [0u8; 1024]).unwrap());
        assert_eq!(got.generation, ABSENT_GENERATION);
        assert_eq!(got.settings, ClusterSettings::default());
        assert_eq!(sent, [(Get, 1)], "{:?}", b.kind);
    }
}

#[test]
fn updates_create_then_swap_and_merge() {
    for b in all() {
        let c = config(&b);
        let mut buf = [0u8; 1024];
        let (written, sent) = counted(b.meter(), || {
            c.update(&[("a", Some("1")), ("b", Some("2"))], &mut buf)
                .unwrap()
        });
        assert_eq!(sent, [(Get, 1), (Put, 1)], "{:?}", b.kind);
        let first = c.read(&mut buf).unwrap();
        assert_ne!(first.generation, ABSENT_GENERATION);
        assert_eq!(first.settings, written);

        let (written, sent) = counted(b.meter(), || {
            c.update(&[("b", None), ("c", Some("3"))], &mut buf)
                .unwrap()
        });
        let swap = b.budget(&[(Get, 1), (Put, 1)], &[(Get, 1), (GetRange, 1), (Put, 1)]);
        assert_eq!(sent, swap, "{:?}", b.kind);
        let second = c.read(&mut buf).unwrap();
        assert_ne!(second.generation, first.generation);
        assert_eq!(second.settings, written);
        assert_eq!(
            second.settings.settings().iter().collect::<Vec<_>>(),
            [
                (&"a".to_owned(), &value("1")),
                (&"c".to_owned(), &value("3"))
            ]
        );
    }
}

#[test]
fn a_value_a_java_node_stored_is_read_and_updated() {
    for b in all() {
        let c = config(&b);
        b.store
            .create_register(
                &format!("{BASE}cluster/config/settings"),
                JAVA_STORED.as_bytes(),
            )
            .unwrap();
        let mut buf = [0u8; 1024];
        let read = c.read(&mut buf).unwrap();
        assert_eq!(
            read.settings.get("indices.recovery.max_bytes_per_sec"),
            Some(&value("50mb"))
        );
        c.update(&[("search.max_buckets", None)], &mut buf).unwrap();
        // The flat form the Java's `flat_settings` writes for the same
        // settings, which a Java node reads back as them.
        let generation = b
            .store
            .read_register(&format!("{BASE}cluster/config/settings"), &mut buf)
            .unwrap()
            .unwrap();
        assert_eq!(
            std::str::from_utf8(&buf[..generation.len]).unwrap(),
            r#"{"cluster.routing.allocation.enable":"all","indices.recovery.max_bytes_per_sec":"50mb"}"#
        );
    }
}

#[test]
fn an_update_retries_while_others_move_the_register() {
    let store = Arc::new(Quirky::new(Quirk::ConflictSwaps(3)));
    let c = ClusterConfig::new(Arc::clone(&store) as Arc<dyn BlobStore>, BASE).unwrap();
    let mut buf = [0u8; 1024];
    let (_, sent) = counted(store.meter(), || {
        c.update(&[("a", Some("1"))], &mut buf).unwrap()
    });
    // Three lost attempts and the one that lands, the lost ones refused
    // before they reach the store, with no pause between.
    assert_eq!(sent, [(Get, 4), (Put, 1)]);
    assert_eq!(
        c.read(&mut buf).unwrap().settings.get("a"),
        Some(&value("1"))
    );

    let store = Arc::new(Quirky::new(Quirk::ConflictSwaps(u32::MAX)));
    let c = ClusterConfig::new(Arc::clone(&store) as Arc<dyn BlobStore>, BASE).unwrap();
    let started = std::time::Instant::now();
    let (got, sent) = counted(store.meter(), || c.update(&[("a", Some("1"))], &mut buf));
    assert!(matches!(got, Err(MetaError::Contended)), "{got:?}");
    assert_eq!(sent, [(Get, 10)]);
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn an_update_the_java_would_refuse_writes_nothing() {
    for b in all() {
        let c = config(&b);
        let mut buf = [0u8; 1024];
        c.update(&[("y", Some("1"))], &mut buf).unwrap();
        let before = c.read(&mut buf).unwrap();
        for asked in [
            &[("x.0", Some("p"))][..],
            &[("z", Some("s")), ("z.0", Some("q"))],
        ] {
            let (got, sent) = counted(b.meter(), || c.update(asked, &mut buf));
            assert!(
                matches!(
                    &got,
                    Err(MetaError::SettingsRefused(
                        SettingsRefused::List { .. } | SettingsRefused::Conflict { .. }
                    ))
                ),
                "{got:?}"
            );
            assert_eq!(sent, [(Get, 1)], "{:?}", b.kind);
        }
        assert_eq!(c.read(&mut buf).unwrap(), before);
    }
}

// docs/specs/dynamic-commit-and-painless-limits AC-9
#[test]
fn a_checked_update_judges_the_merged_result_and_writes_nothing_it_refuses() {
    for b in all() {
        let c = config(&b);
        let mut buf = [0u8; 1024];
        c.update(&[("a", Some("1"))], &mut buf).unwrap();
        let before = c.read(&mut buf).unwrap();
        // The check sees what the register holds as well as what changes.
        let both = |s: &ClusterSettings| {
            if s.get("a").is_some() && s.get("b").is_some() {
                Err("a and b do not stand together".to_owned())
            } else {
                Ok(())
            }
        };
        let (got, sent) = counted(b.meter(), || {
            c.update_checked(&[("b", Some("2"))], &mut buf, &both)
        });
        match &got {
            Err(MetaError::SettingsRefused(SettingsRefused::Invalid { reason })) => {
                assert_eq!(reason, "a and b do not stand together");
                assert_eq!(got.as_ref().unwrap_err().to_string(), *reason);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(sent, [(Get, 1)], "{:?}", b.kind);
        assert_eq!(c.read(&mut buf).unwrap(), before);
        let written = c
            .update_checked(&[("a", None), ("b", Some("2"))], &mut buf, &both)
            .unwrap();
        assert_eq!(written.get("b"), Some(&value("2")));
        assert_eq!(written.get("a"), None);
    }
}

// docs/specs/serverless-clusters AC-3
#[test]
fn a_judged_update_sees_the_value_it_replaces() {
    for b in all() {
        let c = config(&b);
        let mut buf = [0u8; 1024];
        // Set once: a judge comparing before and after.
        let once = |before: &ClusterSettings, after: &ClusterSettings| match before.get("id") {
            Some(was) if after.get("id") != Some(was) => Err("id is set once".to_owned()),
            _ => Ok(()),
        };
        c.update_judged(&[("id", Some("x"))], &mut buf, &once)
            .unwrap();
        c.update_judged(&[("id", Some("x"))], &mut buf, &once)
            .unwrap();
        let held = c.read(&mut buf).unwrap();
        let (got, sent) = counted(b.meter(), || {
            c.update_judged(&[("id", Some("y"))], &mut buf, &once)
        });
        assert!(
            matches!(&got, Err(MetaError::SettingsRefused(SettingsRefused::Invalid { reason })) if reason == "id is set once"),
            "{got:?}"
        );
        assert_eq!(sent, [(Get, 1)], "{:?}", b.kind);
        assert_eq!(c.read(&mut buf).unwrap(), held);
    }
}

#[test]
fn a_value_too_long_for_the_buffer_is_refused() {
    for b in all() {
        let c = config(&b);
        let mut buf = [0u8; 1024];
        c.update(&[("k", Some(&"v".repeat(100)))], &mut buf)
            .unwrap();
        // Reading into a short buffer is the store's refusal.
        assert!(
            matches!(
                c.read(&mut [0u8; 16]),
                Err(MetaError::Blob(BlobError::InvalidArgument(_)))
            ),
            "{:?}",
            b.kind
        );
        // Writing a longer value than fits says how long it must be.
        let (got, sent) = counted(b.meter(), || {
            c.update(&[("j", Some(&"w".repeat(1000)))], &mut buf)
        });
        assert!(
            matches!(
                got,
                Err(MetaError::Format(oss_format::FormatError::TooLarge { .. }))
            ),
            "{got:?}"
        );
        assert_eq!(sent, [(Get, 1)], "{:?}", b.kind);
    }
}

#[test]
fn a_malformed_value_or_base_is_refused() {
    for b in all() {
        b.store
            .create_register(&format!("{BASE}cluster/config/settings"), b"[]")
            .unwrap();
        assert!(matches!(
            config(&b).read(&mut [0u8; 64]),
            Err(MetaError::Format(_))
        ));
        assert!(matches!(
            ClusterConfig::new(Arc::clone(&b.store), "no-slash"),
            Err(MetaError::Format(_))
        ));
    }
}

/// `set_once` writes a value only into a register that holds none, reads
/// nothing more when the read it is given holds one, and keeps what a
/// writer that got there first wrote.
#[test]
fn a_value_set_once_is_kept_by_every_later_writer() {
    for b in all() {
        let c = config(&b);
        let mut buf = [0u8; 1024];
        let first = c.read(&mut buf).unwrap();
        let stale = first.clone();
        let (wrote, sent) = counted(b.meter(), || {
            c.set_once("k.formed", "group", first, &mut buf).unwrap()
        });
        assert_eq!(wrote, "group");
        assert_eq!(sent, [(Put, 1)], "{:?}: one create", b.kind);
        // A writer that read before the first wrote loses its write and
        // takes the value held.
        let (kept, sent) = counted(b.meter(), || {
            c.set_once("k.formed", "blob", stale, &mut buf).unwrap()
        });
        assert_eq!(kept, "group", "{:?}", b.kind);
        assert_eq!(
            sent,
            [(Get, 1), (Put, 1)],
            "{:?}: a lost write, a re-read",
            b.kind
        );
        let now = c.read(&mut buf).unwrap();
        assert_eq!(now.settings.get("k.formed"), Some(&value("group")));
        let (again, sent) = counted(b.meter(), || {
            c.set_once("k.formed", "blob", now, &mut buf).unwrap()
        });
        assert_eq!(again, "group");
        assert!(sent.is_empty(), "{:?}: nothing more sent: {sent:?}", b.kind);
    }
}

/// A `set_once` whose last allowed attempt lands answers the value it
/// wrote, not a contention.
#[test]
fn a_value_set_once_on_the_last_attempt_is_answered() {
    let store = Arc::new(Quirky::new(Quirk::ConflictSwaps(9)));
    let c = ClusterConfig::new(Arc::clone(&store) as Arc<dyn BlobStore>, BASE).unwrap();
    let mut buf = [0u8; 1024];
    let first = c.read(&mut buf).unwrap();
    let wrote = c.set_once("k.formed", "group", first, &mut buf).unwrap();
    assert_eq!(wrote, "group");
    let now = c.read(&mut buf).unwrap();
    assert_eq!(now.settings.get("k.formed"), Some(&value("group")));
}

/// `set_once_each_or` writes a key's own value into a register that holds
/// none of the keys, and the `absent` value into one that holds another,
/// also when it learns of the other only from a lost write.
#[test]
fn a_key_missing_beside_an_earlier_record_is_written_as_absent() {
    for b in all() {
        let c = config(&b);
        let mut buf = [0u8; 1024];
        let empty = c.read(&mut buf).unwrap();
        let held = c
            .set_once_each_or(&[("k.a", "group")], Some("blob"), empty.clone(), &mut buf)
            .unwrap();
        assert_eq!(held, ["group"], "{:?}: no earlier record", b.kind);
        // A writer that read the empty register loses to the first and
        // learns of its record from the re-read.
        let pairs = [("k.a", "group"), ("k.b", "group")];
        let held = c
            .set_once_each_or(&pairs, Some("blob"), empty, &mut buf)
            .unwrap();
        assert_eq!(held, ["group", "blob"], "{:?}", b.kind);
        let now = c.read(&mut buf).unwrap();
        assert_eq!(now.settings.get("k.b"), Some(&value("blob")));
    }
}
