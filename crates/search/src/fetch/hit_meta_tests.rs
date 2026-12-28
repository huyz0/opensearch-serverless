//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use oss_testkit::index::Spec;

use super::*;

fn shard() -> crate::test_shard::TestShard {
    crate::test_shard::open(&Spec::new("hm", 10).segments_of(10))
}

#[test]
fn a_document_without_the_doc_values_writes_nothing_however_it_is_asked() {
    let shard = shard();
    let readers = shard.reader.segment_readers();
    for meta in [
        HitMeta::default(),
        HitMeta {
            version: true,
            seq_no: false,
        },
        HitMeta {
            version: false,
            seq_no: true,
        },
        HitMeta {
            version: true,
            seq_no: true,
        },
    ] {
        let mut out = Vec::new();
        write_meta(&mut out, meta, &readers[0], 0).expect("writes");
        assert!(
            out.is_empty(),
            "{meta:?}: {}",
            String::from_utf8_lossy(&out)
        );
    }
}
