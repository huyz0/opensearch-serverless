//! What each name of a `_names` page is, read from its catalog register on
//! the source: an index, an alias, a data stream, or gone (no register, a
//! tombstone, or an alias still being created). For an alias or data stream
//! the page names the first members outside the span; for an index, the
//! first aliases outside the span that name it, each hint on the index
//! confirmed by a read of the alias, since hints may outlive the alias's
//! membership. One read a name, one more an out-of-span hint, on a few
//! readers at once, each with its own buffer.

use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_meta::{DescriptorStore, MetaError, Target};

/// The readers a page's names are read on at once.
pub(super) const READERS: usize = 8;
/// The most one register read takes: a data stream with many members, an
/// index with a large mapping.
pub(super) const RECORD_BYTES: usize = 1 << 20;
/// The names outside the span a page shows for one name: enough to say
/// why a span is refused.
pub(super) const SHOWN: usize = 2;

/// What one listed name is.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// An index, with the first aliases outside the span naming it.
    Index(Vec<String>),
    /// An alias, with its first members outside the span.
    Alias(Vec<String>),
    /// A data stream, with its first backing indices outside the span.
    Stream(Vec<String>),
    /// No register, a tombstone, or an alias still being created.
    Gone,
}

impl Kind {
    /// The word the page answers.
    pub(super) fn word(&self) -> &'static str {
        match self {
            Self::Index(_) => "index",
            Self::Alias(_) => "alias",
            Self::Stream(_) => "stream",
            Self::Gone => "gone",
        }
    }

    /// The names outside the span it shows.
    pub(super) fn outside(&self) -> &[String] {
        match self {
            Self::Index(outside) | Self::Alias(outside) | Self::Stream(outside) => outside,
            Self::Gone => &[],
        }
    }
}

/// The kind of each of `names`, in order, read from `descriptors` on at
/// most [`READERS`] threads; `inside` says whether a name's slot is in the
/// span.
///
/// # Errors
///
/// The first read that failed.
pub(super) fn kinds(
    descriptors: &DescriptorStore,
    names: &[&str],
    inside: &(dyn Fn(&str) -> bool + Sync),
) -> Result<Vec<Kind>, MetaError> {
    let next = AtomicUsize::new(0);
    let readers = READERS.min(names.len());
    let mut found: Vec<(usize, Result<Kind, MetaError>)> = Vec::new();
    // ALLOC: one entry a listed name, at most MAX_LIST_KEYS.
    found.reserve_exact(names.len());
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..readers)
            .map(|_| {
                scope.spawn(|| {
                    // ALLOC: RECORD_BYTES a reader, reserved by the page.
                    let mut buf = vec![0u8; RECORD_BYTES];
                    let mut read = Vec::new();
                    loop {
                        let at = next.fetch_add(1, Ordering::Relaxed);
                        let Some(name) = names.get(at) else {
                            return read;
                        };
                        let kind = kind_of(descriptors, name, inside, &mut buf);
                        let failed = kind.is_err();
                        read.push((at, kind));
                        if failed {
                            // The page fails: no more reads for it.
                            next.store(names.len(), Ordering::Relaxed);
                            return read;
                        }
                    }
                })
            })
            .collect();
        for worker in workers {
            match worker.join() {
                Ok(read) => found.extend(read),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    found.sort_unstable_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, kind)| kind).collect()
}

/// What `name` is: one read of its register, and one of each alias outside
/// the span its record names until [`SHOWN`] are confirmed.
fn kind_of(
    descriptors: &DescriptorStore,
    name: &str,
    inside: &(dyn Fn(&str) -> bool + Sync),
    buf: &mut [u8],
) -> Result<Kind, MetaError> {
    let hints: Vec<String> = match descriptors.resolve(name, buf)?.target {
        Target::Absent => return Ok(Kind::Gone),
        Target::Alias(alias) => {
            let outside = first_outside(alias.indices.iter().map(Cow::as_ref), inside);
            return Ok(if alias.data_stream {
                Kind::Stream(outside)
            } else {
                Kind::Alias(outside)
            });
        }
        Target::Index(index) => index
            .aliased_by
            .iter()
            .filter(|alias| !inside(alias))
            .map(|alias| alias.to_string())
            .collect(),
    };
    let mut outside = Vec::new();
    for alias in hints {
        if outside.len() >= SHOWN {
            break;
        }
        let names_it = match descriptors.resolve(&alias, buf)?.target {
            Target::Alias(record) => record.indices.iter().any(|member| member == name),
            Target::Index(_) | Target::Absent => false,
        };
        if names_it {
            outside.push(alias);
        }
    }
    Ok(Kind::Index(outside))
}

/// The first [`SHOWN`] of `members` outside the span.
fn first_outside<'a>(
    members: impl Iterator<Item = &'a str>,
    inside: &(dyn Fn(&str) -> bool + Sync),
) -> Vec<String> {
    members
        .filter(|member| !inside(member))
        .take(SHOWN)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;

    use oss_blob::{BlobStore, Emulator};
    use oss_format::{AliasRecord, IndexRecord};
    use oss_meta::{AliasClock, AliasMutations, DeleteMode};

    #[test]
    fn an_index_shows_only_the_outside_aliases_that_name_it() {
        let store = Arc::new(Emulator::new(1 << 24, 3)) as Arc<dyn BlobStore>;
        let descriptors = DescriptorStore::new(store, "", DeleteMode::Conditional).expect("names");
        let mut buf = vec![0u8; 1 << 16];
        for name in ["in-a", "out-b"] {
            descriptors
                .create(&IndexRecord::new(name, "u", 1), 1, &mut buf)
                .expect("created");
        }
        let now = || 1_000;
        let pause = |_: std::time::Duration| {};
        let mut mutations = AliasMutations::new(
            &descriptors,
            AliasClock {
                now_millis: &now,
                pause: &pause,
            },
            30_000,
            1 << 16,
        );
        for (alias, members) in [
            ("out-names", &["in-a"][..]),
            ("out-left", &["out-b"][..]),
            ("in-both", &["in-a", "out-b"][..]),
        ] {
            mutations
                .create_alias(&AliasRecord::new(alias, members))
                .expect("alias");
        }
        // A hint left by an alias that no longer names the index, and one
        // naming an alias that is gone.
        let mut stale = IndexRecord::new("in-c", "u", 1);
        stale.aliased_by = ["out-left", "out-gone", "out-names"]
            .into_iter()
            .map(Cow::Borrowed)
            .collect();
        descriptors.create(&stale, 1, &mut buf).expect("created");
        let inside = |name: &str| name.starts_with("in-");
        let names = ["in-a", "in-both", "in-c", "in-none", "out-names"];
        let read = kinds(&descriptors, &names, &inside).expect("read");
        assert_eq!(
            read,
            vec![
                Kind::Index(vec!["out-names".to_owned()]),
                Kind::Alias(vec!["out-b".to_owned()]),
                Kind::Index(Vec::new()),
                Kind::Gone,
                Kind::Alias(Vec::new()),
            ]
        );
        assert!(kinds(&descriptors, &[], &inside).expect("none").is_empty());
    }

    #[test]
    fn only_the_first_members_outside_the_span_are_shown() {
        let inside = |name: &str| name.starts_with("in");
        let members = ["in-1", "out-1", "in-2", "out-2", "out-3"];
        assert_eq!(
            first_outside(members.into_iter(), &inside),
            vec!["out-1".to_owned(), "out-2".to_owned()]
        );
        assert!(first_outside(["in-1"].into_iter(), &inside).is_empty());
    }

    #[test]
    fn each_kind_answers_its_word_and_what_it_shows() {
        let shown = vec!["x".to_owned()];
        assert_eq!(Kind::Index(shown.clone()).word(), "index");
        assert_eq!(Kind::Alias(shown.clone()).word(), "alias");
        assert_eq!(Kind::Stream(shown.clone()).word(), "stream");
        assert_eq!(Kind::Gone.word(), "gone");
        assert_eq!(Kind::Stream(shown.clone()).outside(), shown.as_slice());
        assert!(Kind::Gone.outside().is_empty());
    }
}
