//! docs/specs/doc-set-lost-swap/SPEC.md, AC-1 to AC-5: a marker swap whose answer
//! was lost may have applied, so a change never deletes the content blob
//! such a swap may have named, and one that finds its own swap landed is
//! done.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_blob::S3Op::{Delete, Get, Put};
use oss_meta::{AlertRegistry, DocKind, DocSet, MetaError, Monitors, PutGuard, PutOutcome};

use crate::descriptors::probe::{Quirk, Quirky};
use crate::descriptors::{BASE, counted};

const DOC: &str = r#"{"index_patterns":["logs-*"]}"#;
const MONITOR: &[u8] = br#"{"name":"m"}"#;

fn store(quirk: Quirk) -> Arc<dyn BlobStore> {
    Arc::new(Quirky::new(quirk))
}

fn doc_set(store: &Arc<dyn BlobStore>) -> DocSet {
    DocSet::new(Arc::clone(store), BASE, DocKind::IndexTemplate).unwrap()
}

fn marker() -> Vec<u8> {
    vec![0u8; oss_meta::MAX_DOC_SET_MARKER_BYTES]
}

fn read_doc(set: &DocSet) -> Result<Option<String>, MetaError> {
    let mut body = vec![0u8; 4096];
    Ok(set
        .get("logs", &mut marker(), &mut body)?
        .map(|n| String::from_utf8(body[..n].to_vec()).unwrap()))
}

fn put_doc(set: &DocSet, require_absent: bool) -> Result<(), MetaError> {
    set.put("logs", DOC.as_bytes(), require_absent, &mut marker())
}

fn put_monitor(m: &Monitors, enabled: bool, guard: PutGuard) -> Result<PutOutcome, MetaError> {
    m.put("m1", MONITOR, enabled, "period:1:MINUTES", 1_000, guard)
}

fn read_monitor(m: &Monitors) -> Result<Option<Vec<u8>>, MetaError> {
    let mut buf = vec![0u8; 4096];
    Ok(m.get("m1", &mut buf)?.map(|(_, n)| buf[..n].to_vec()))
}

#[test]
fn a_document_put_whose_swap_answer_was_lost_keeps_its_content() {
    let store = store(Quirk::LoseSwap(1));
    let set = doc_set(&store);
    assert!(put_doc(&set, false).is_err());
    // The swap applied: the marker names the document, and its bytes are there.
    assert_eq!(read_doc(&set).unwrap().as_deref(), Some(DOC));
}

#[test]
fn a_document_create_that_finds_its_own_swap_landed_is_done() {
    // The first create applied but answered a conflict; the retry reads a
    // marker naming this put's own content.
    let store = store(Quirk::LoseSwapAsConflict(1));
    let set = doc_set(&store);
    put_doc(&set, true).unwrap();
    assert_eq!(read_doc(&set).unwrap().as_deref(), Some(DOC));
}

#[test]
fn a_fenced_put_that_finds_its_own_swap_landed_is_done() {
    let store = store(Quirk::LoseSwapAsConflict(2));
    let set = doc_set(&store);
    put_doc(&set, false).unwrap();
    let mut body = vec![0u8; 4096];
    let (_, token) = set
        .get_versioned("logs", &mut marker(), &mut body)
        .unwrap()
        .unwrap();
    assert!(
        set.put_if_unchanged("logs", b"{}", &token, &mut marker())
            .unwrap()
    );
    assert_eq!(read_doc(&set).unwrap().as_deref(), Some("{}"));
}

#[test]
fn an_update_whose_swap_landed_unseen_is_applied_once() {
    for (quirk, answers) in [
        (Quirk::LoseSwapAsConflict(1), true),
        (Quirk::LoseSwap(1), false),
    ] {
        let store = store(quirk);
        let set = doc_set(&store);
        let mut body = vec![0u8; 4096];
        let mut calls = 0;
        let got = set.update("logs", &mut marker(), &mut body, &mut |old| {
            calls += 1;
            let mut next = old.unwrap_or_default().to_vec();
            next.push(b'x');
            Ok(Some(next))
        });
        // A lost answer is an error; a refusal hiding the landed swap is done.
        assert_eq!(got.is_ok(), answers, "{got:?}");
        assert_eq!(calls, 1);
        assert_eq!(read_doc(&set).unwrap().as_deref(), Some("x"));
    }
}

#[test]
fn a_monitor_put_whose_swap_answer_was_lost_is_stored_and_registered() {
    let store = store(Quirk::LoseSwap(1));
    let m = Monitors::new(&store, BASE, "acme").unwrap();
    let got = put_monitor(&m, true, PutGuard::Any);
    assert!(matches!(got, Ok(PutOutcome::Stored(_))), "{got:?}");
    assert_eq!(read_monitor(&m).unwrap().as_deref(), Some(MONITOR));
    let registry = AlertRegistry::new(Arc::clone(&store), BASE).unwrap();
    assert!(registry.is_registered("acme").unwrap());
}

#[test]
fn a_monitor_create_that_finds_its_own_swap_landed_is_stored() {
    let store = store(Quirk::LoseSwapAsConflict(1));
    let m = Monitors::new(&store, BASE, "acme").unwrap();
    let got = put_monitor(&m, false, PutGuard::Absent);
    assert!(matches!(got, Ok(PutOutcome::Stored(_))), "{got:?}");
    assert_eq!(read_monitor(&m).unwrap().as_deref(), Some(MONITOR));
}

#[test]
fn a_monitor_put_whose_swap_failed_unapplied_drops_its_body_after_a_read() {
    // Requests: the body, the index read, the index create (fails before
    // the store), then one index read showing the body unnamed.
    let quirky = Arc::new(Quirky::new(Quirk::FailRequest(3)));
    let store: Arc<dyn BlobStore> = Arc::clone(&quirky) as Arc<dyn BlobStore>;
    let m = Monitors::new(&store, BASE, "acme").unwrap();
    let (got, sent) = counted(quirky.meter(), || put_monitor(&m, false, PutGuard::Any));
    assert!(got.is_err());
    assert_eq!(sent, [(Get, 2), (Put, 1), (Delete, 1)]);
    assert_eq!(read_monitor(&m).unwrap(), None);
}

#[test]
fn a_landed_put_over_a_document_says_it_replaced_one() {
    // The second swap (the replace) applied and answered Conflict(None).
    let store = store(Quirk::LoseSwapAsConflict(2));
    let set = doc_set(&store);
    put_doc(&set, false).unwrap();
    let put = set
        .put_counted("logs", b"{}", false, &mut marker())
        .unwrap();
    assert!(put.replaced);
    assert_eq!(read_doc(&set).unwrap().as_deref(), Some("{}"));
}

#[test]
fn a_fenced_put_whose_swap_answer_was_lost_keeps_its_content() {
    let store = store(Quirk::LoseSwap(2));
    let set = doc_set(&store);
    put_doc(&set, false).unwrap();
    let mut body = vec![0u8; 4096];
    let (_, token) = set
        .get_versioned("logs", &mut marker(), &mut body)
        .unwrap()
        .unwrap();
    assert!(
        set.put_if_unchanged("logs", b"{}", &token, &mut marker())
            .is_err()
    );
    assert_eq!(read_doc(&set).unwrap().as_deref(), Some("{}"));
}
