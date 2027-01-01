//! What each name of a `_names` page is, read from its catalog register on
//! the source: an index, an alias, a data stream, or gone (no register, a
//! tombstone, or an alias still being created). For an alias or data stream
//! the page names the first members outside the span, with the members a
//! pending change adds, each confirmed to be an index (an alias keeps
//! naming its last member once that is deleted). For an index, the first
//! aliases outside the span that name it or are adding it, each hint on
//! the index confirmed by a read of the alias, since hints may outlive the
//! alias's membership. One read a name, and at most [`CONFIRMS`] more for
//! the names outside the span it reaches, on a few readers at once, each
//! with its own buffer.

use std::borrow::Cow;
use std::sync::Mutex;

use oss_meta::{DescriptorStore, MetaError, Target};

/// The readers a page's names are read on at once.
pub(super) const READERS: usize = 8;
/// The most one register read takes: a data stream with many members, an
/// index with a large mapping.
pub(super) const RECORD_BYTES: usize = 1 << 20;
/// The names outside the span a page shows for one name: enough to say
/// why a span is refused.
pub(super) const SHOWN: usize = 2;
/// The reads one name spends confirming the names outside the span it
/// reaches. Past them the next name not read is shown as unconfirmed, so a
/// span is refused rather than moved on a guess.
pub(super) const CONFIRMS: usize = 16;
/// How a name shown without its read is marked.
pub(super) const UNCONFIRMED: &str = " (not confirmed)";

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
/// most [`READERS`] threads, each read counted to the caller's request;
/// `inside` says whether a name's slot is in the span.
///
/// # Errors
///
/// Why a read failed, or that a reader panicked.
pub(super) fn kinds(
    descriptors: &DescriptorStore,
    names: &[&str],
    inside: &(dyn Fn(&str) -> bool + Sync),
) -> Result<Vec<Kind>, String> {
    // ALLOC: READERS buffers of RECORD_BYTES, reserved by the page; each
    // read takes one and gives it back.
    let buffers: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::with_capacity(READERS));
    let read = oss_meta::fan_out(READERS, names, |name| {
        let taken = buffers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop();
        // ALLOC: at most READERS at once, as above.
        let mut buf = taken.unwrap_or_else(|| vec![0u8; RECORD_BYTES]);
        let kind = kind_of(descriptors, name, inside, &mut buf);
        buffers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(buf);
        kind
    });
    read.into_iter()
        .map(|kind| match kind {
            Some(kind) => kind.map_err(|e| e.to_string()),
            // ALLOC: error path; one message.
            None => Err("a reader of a name's kind failed".to_owned()),
        })
        .collect()
}

/// What `name` is: one read of its register, and at most [`CONFIRMS`] of
/// the names outside the span it reaches.
fn kind_of(
    descriptors: &DescriptorStore,
    name: &str,
    inside: &(dyn Fn(&str) -> bool + Sync),
    buf: &mut [u8],
) -> Result<Kind, MetaError> {
    // ALLOC: at most CONFIRMS + 1 names copied out of the record.
    let (candidates, alias): (Vec<String>, Option<bool>) =
        match descriptors.resolve_raw(name, buf)?.target {
            Target::Absent => return Ok(Kind::Gone),
            Target::Alias(alias) if alias.creation_pending() => return Ok(Kind::Gone),
            Target::Alias(alias) => (
                first(
                    alias
                        .indices
                        .iter()
                        .chain(alias.pending_additions())
                        .map(Cow::as_ref),
                    inside,
                ),
                Some(alias.data_stream),
            ),
            Target::Index(index) => (
                first(index.aliased_by.iter().map(Cow::as_ref), inside),
                None,
            ),
        };
    let mut outside = Vec::new();
    for (read, other) in candidates.into_iter().enumerate() {
        if outside.len() >= SHOWN {
            break;
        }
        if read >= CONFIRMS {
            // ALLOC: one name and a fixed mark.
            outside.push(format!("{other}{UNCONFIRMED}"));
            break;
        }
        let reaches = match descriptors.resolve_raw(&other, buf)?.target {
            // A member still standing.
            Target::Index(_) => alias.is_some(),
            // An alias naming the index, or adding it.
            Target::Alias(record) => alias.is_none() && record.protects_hint(name),
            // A stream's backing index that is gone: the carry refuses it
            // (AC-43), so the listing does too.
            Target::Absent => alias == Some(true),
        };
        if reaches {
            outside.push(other);
        }
    }
    Ok(match alias {
        None => Kind::Index(outside),
        Some(true) => Kind::Stream(outside),
        Some(false) => Kind::Alias(outside),
    })
}

/// The first [`CONFIRMS`] + 1 of `names` outside the span, each once.
fn first<'a>(
    names: impl Iterator<Item = &'a str>,
    inside: &(dyn Fn(&str) -> bool + Sync),
) -> Vec<String> {
    // ALLOC: at most CONFIRMS + 1 names.
    let mut out: Vec<String> = Vec::new();
    for name in names.filter(|name| !inside(name)) {
        if out.len() > CONFIRMS {
            break;
        }
        if !out.iter().any(|seen| seen == name) {
            out.push(name.to_owned());
        }
    }
    out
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
        // An outside alias adding in-d, its hint written, not yet
        // published; an inside alias adding out-b; one still being created.
        let mut adding = IndexRecord::new("in-d", "u", 1);
        adding.aliased_by = vec![Cow::Borrowed("out-adding")];
        descriptors.create(&adding, 1, &mut buf).expect("created");
        let base = AliasRecord::new("out-adding", &["out-b"]);
        let pending = base
            .preparing(vec![Cow::Borrowed("in-d")], 60_000, false)
            .expect("reserved");
        descriptors
            .create_alias(&pending, 1, &mut buf)
            .expect("alias");
        let base = AliasRecord::new("in-growing", &["in-a"]);
        let pending = base
            .preparing(vec![Cow::Borrowed("out-b")], 60_000, false)
            .expect("reserved");
        descriptors
            .create_alias(&pending, 1, &mut buf)
            .expect("alias");
        let base = AliasRecord::new("in-new", &["out-b"]);
        let creating = base
            .preparing(vec![Cow::Borrowed("out-b")], 60_000, true)
            .expect("reserved");
        descriptors
            .create_alias(&creating, 1, &mut buf)
            .expect("alias");
        // A stream, and an alias naming a deleted index outside the span.
        let mut stream = AliasRecord::new("in-logs", &["in-a", "out-gone", "out-b"]);
        stream.data_stream = true;
        descriptors
            .create_alias(&stream, 1, &mut buf)
            .expect("stream");
        descriptors
            .create_alias(&AliasRecord::new("in-stale", &["out-deleted"]), 1, &mut buf)
            .expect("alias");
        let inside = |name: &str| name.starts_with("in-");
        let names = [
            "in-a",
            "in-both",
            "in-c",
            "in-none",
            "out-names",
            "in-d",
            "in-growing",
            "in-new",
            "in-logs",
            "in-stale",
        ];
        let read = kinds(&descriptors, &names, &inside).expect("read");
        let out_b = || vec!["out-b".to_owned()];
        assert_eq!(
            read,
            vec![
                Kind::Index(vec!["out-names".to_owned()]),
                Kind::Alias(out_b()),
                Kind::Index(Vec::new()),
                Kind::Gone,
                Kind::Alias(Vec::new()),
                Kind::Index(vec!["out-adding".to_owned()]),
                Kind::Alias(out_b()),
                Kind::Gone,
                Kind::Stream(vec!["out-gone".to_owned(), "out-b".to_owned()]),
                Kind::Alias(Vec::new()),
            ]
        );
        assert!(kinds(&descriptors, &[], &inside).expect("none").is_empty());
        // Past the reads, the next name outside is shown unconfirmed.
        let mut hinted = IndexRecord::new("in-many", "u", 1);
        hinted.aliased_by = (0..20).map(|n| Cow::Owned(format!("out-{n:02}"))).collect();
        descriptors.create(&hinted, 1, &mut buf).expect("created");
        assert_eq!(
            kinds(&descriptors, &["in-many"], &inside).expect("read"),
            vec![Kind::Index(vec![format!("out-{CONFIRMS:02}{UNCONFIRMED}")])]
        );
    }

    #[test]
    fn the_names_outside_the_span_are_taken_once_up_to_the_reads() {
        let inside = |name: &str| name.starts_with("in");
        let members = ["in-1", "out-1", "in-2", "out-2", "out-1", "out-3"];
        assert_eq!(
            first(members.into_iter(), &inside),
            ["out-1", "out-2", "out-3"]
        );
        assert!(first(["in-1"].into_iter(), &inside).is_empty());
        let many: Vec<String> = (0..40).map(|n| format!("out-{n}")).collect();
        assert_eq!(
            first(many.iter().map(String::as_str), &inside).len(),
            CONFIRMS + 1
        );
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
