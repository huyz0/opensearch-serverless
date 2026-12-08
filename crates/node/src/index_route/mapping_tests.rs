//! Mapping update swaps and comparison admission under descriptor races.

//! docs/specs/node-index-mapping-put AC-5: a lost swap.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_meta::{DeleteMode, DescriptorStore, PitClock};

use super::*;

const BUF: usize = 1 << 16;

fn store() -> Arc<Emulator> {
    Arc::new(Emulator::new(1 << 24, 5))
}

fn descriptors(store: &Arc<Emulator>) -> DescriptorStore {
    DescriptorStore::new(
        Arc::clone(store) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Conditional,
    )
    .expect("names")
}

fn service(store: &Arc<Emulator>) -> IndexService {
    let clock: PitClock = Arc::new(|| 1);
    IndexService::new(descriptors(store), clock, BUF)
}

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &oss_mem::BudgetConfig::new(8 << 20)
            .with_pool(Pool::RequestBodies, 8 << 20)
            .expect("pool"),
    )
}

fn create(store: &Arc<Emulator>) {
    let mut record = oss_format::IndexRecord::new("logs", "u1", 1);
    record.mapping = Some(Cow::Borrowed(r#"{"properties":{"a":{"type":"keyword"}}}"#));
    let mut buf = vec![0u8; BUF];
    descriptors(store)
        .create(&record, 1, &mut buf)
        .expect("created");
}

fn stored(store: &Arc<Emulator>) -> (String, i64) {
    let mut buf = vec![0u8; BUF];
    let record = descriptors(store)
        .get("logs", &mut buf)
        .expect("read")
        .expect("there");
    (
        record.mapping.as_deref().unwrap_or("").to_owned(),
        record.mapping_version,
    )
}

#[test]
fn a_swap_lost_to_another_update_reads_again_and_keeps_both_fields() {
    let store = store();
    create(&store);
    let svc = service(&store);
    let rival = service(&store);
    let before = stored(&store).1;
    let lost = std::cell::Cell::new(false);
    svc.update_mapping(
        "logs",
        br#"{"properties":{"b":{"type":"integer"}}}"#,
        &budget(),
        &|_| {
            if !lost.replace(true) {
                rival
                    .update_mapping(
                        "logs",
                        br#"{"properties":{"c":{"type":"integer"}}}"#,
                        &budget(),
                        &|_| {},
                    )
                    .expect("the rival wins the first swap");
            }
        },
    )
    .expect("the second attempt wins");
    let (mapping, version) = stored(&store);
    for field in ["\"a\"", "\"b\"", "\"c\""] {
        assert!(mapping.contains(field), "{field} in {mapping}");
    }
    assert_eq!(version, before + 2, "one move for each update");
}

#[test]
fn four_lost_swaps_are_a_conflict() {
    let store = store();
    create(&store);
    let svc = service(&store);
    let rival = service(&store);
    let n = std::cell::Cell::new(0_u32);
    let err = svc
        .update_mapping(
            "logs",
            br#"{"properties":{"b":{"type":"integer"}}}"#,
            &budget(),
            &|attempt| {
                n.set(n.get() + 1);
                let body = format!(r#"{{"properties":{{"r{attempt}":{{"type":"integer"}}}}}}"#);
                rival
                    .update_mapping("logs", body.as_bytes(), &budget(), &|_| {})
                    .expect("the rival wins");
            },
        )
        .expect_err("every swap is lost");
    assert_eq!(n.get(), ATTEMPTS, "each attempt was tried");
    assert!(format!("{err:?}").contains("409"), "{err:?}");
    assert!(!stored(&store).0.contains("\"b\""), "{}", stored(&store).0);
}

#[test]
fn a_lost_swap_rechecks_the_rivals_removed_faiss_template_eligibility() {
    let store = store();
    let raw = r#"{"properties":{"a":{"type":"keyword"}},"dynamic_templates":[{"v":{"match":"v*","mapping":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"faiss"}}}}]}"#;
    let mut original = oss_format::IndexRecord::new("logs", "u1", 1);
    original.mapping = Some(Cow::Borrowed(raw));
    descriptors(&store)
        .create(&original, 1, &mut vec![0; BUF])
        .unwrap();
    let off = || Arc::new(std::sync::atomic::AtomicBool::new(false));
    let svc = service(&store)
        .with_knn(true)
        .with_knn_faiss_hnsw_gate(off());
    let rival = service(&store)
        .with_knn(true)
        .with_knn_faiss_hnsw_gate(off());
    let before = stored(&store).1;
    let body = raw.replace(
        r#""a":{"type":"keyword"}"#,
        r#""a":{"type":"keyword"},"b":{"type":"integer"}"#,
    );
    let calls = std::cell::Cell::new(0);
    let error = svc
        .update_mapping("logs", body.as_bytes(), &budget(), &|_| {
            calls.set(calls.get() + 1);
            assert_eq!(calls.get(), 1, "retry refuses before another swap");
            rival
                .update_mapping(
                    "logs",
                    br#"{"dynamic_templates":[{"k":{"match":"*","mapping":{"type":"keyword"}}}]}"#,
                    &budget(),
                    &|_| {},
                )
                .unwrap();
        })
        .expect_err("the old eligibility disappeared");
    assert!(format!("{error:?}").contains("501"), "{error:?}");
    let (after, version) = stored(&store);
    assert_eq!(version, before + 1, "only the rival persisted a change");
    assert!(!after.contains(r#""name":"hnsw""#));
    assert!(!after.contains(r#""b""#));
}
