//! The mirror pointer's round trip, refusals and order; compiled only under `#[cfg(test)]`.

use super::*;

fn pointer() -> MirrorPointer {
    MirrorPointer {
        body: mirror_body_key(b"{}", "n1"),
        body_len: 2,
        cluster_uuid: "c-uuid".to_owned(),
        index_uuid: "i-uuid".to_owned(),
        state: (3, 40),
        docs: [
            Some(DocOrder {
                primary_term: 1,
                seq_no: 0,
            }),
            Some(DocOrder {
                primary_term: 1,
                seq_no: 1,
            }),
            Some(DocOrder {
                primary_term: 1,
                seq_no: 2,
            }),
            Some(DocOrder {
                primary_term: 1,
                seq_no: 3,
            }),
            Some(DocOrder {
                primary_term: 1,
                seq_no: 4,
            }),
            Some(DocOrder {
                primary_term: 1,
                seq_no: 5,
            }),
            Some(DocOrder {
                primary_term: 1,
                seq_no: 6,
            }),
            None,
        ],
        checked_at_millis: 1_000,
        heartbeat_seconds: 60,
        retired: vec![("old-n0".to_owned(), 900)],
    }
}

#[test]
fn a_pointer_reads_back_as_written() {
    let p = pointer();
    let bytes = p.encode().expect("encodes");
    assert_eq!(MirrorPointer::parse(&bytes), Some(p));
}

#[test]
fn a_pointer_that_is_not_one_is_refused() {
    let bytes = pointer().encode().expect("encodes");
    let text = String::from_utf8(bytes).expect("utf8");
    for bad in [
        text.replace("security-mirror 1", "security-mirror 2"),
        text.replace("doc config", "doc audit"),
        text.replace("doc roles 1 2\n", "").replace(
            "doc rolesmapping 1 3\n",
            "doc rolesmapping 1 3\ndoc roles 1 2\n",
        ),
        text.replace("state 3 40", "state 3"),
        text.replace("checked 1000", "checked x"),
        format!("{text}trailing\n"),
    ] {
        assert_eq!(MirrorPointer::parse(bad.as_bytes()), None, "{bad}");
    }
    let mut many = pointer();
    many.retired = (0..=MAX_RETIRED).map(|i| (format!("k-{i}"), 1)).collect();
    assert_eq!(many.encode(), None);
    let mut spaced = pointer();
    spaced.index_uuid = "a b".to_owned();
    assert_eq!(spaced.encode(), None);
}

#[test]
fn under_one_config_index_only_the_documents_order() {
    let current = pointer();
    let mut next = pointer();
    assert_eq!(next.order(&current), MirrorOrder::Same);
    next.state = (1, 1);
    next.docs[2] = Some(DocOrder {
        primary_term: 1,
        seq_no: 9,
    });
    assert_eq!(
        next.order(&current),
        MirrorOrder::Newer,
        "an older state says nothing"
    );
    next.docs[0] = Some(DocOrder {
        primary_term: 0,
        seq_no: 99,
    });
    assert_eq!(
        next.order(&current),
        MirrorOrder::NotNewer,
        "one document went back"
    );
    let mut gone = pointer();
    gone.state = (9, 99);
    gone.docs[1] = None;
    assert_eq!(
        gone.order(&current),
        MirrorOrder::NotNewer,
        "a deleted document went back"
    );
    let mut added = pointer();
    added.docs[7] = Some(DocOrder {
        primary_term: 1,
        seq_no: 0,
    });
    assert_eq!(added.order(&current), MirrorOrder::Newer);
}

#[test]
fn across_config_indices_only_the_cluster_state_orders() {
    let current = pointer();
    let mut recreated = pointer();
    recreated.index_uuid = "j-uuid".to_owned();
    recreated.docs = [None; 8];
    recreated.state = (3, 41);
    assert_eq!(recreated.order(&current), MirrorOrder::Newer);
    recreated.state = (3, 40);
    assert_eq!(recreated.order(&current), MirrorOrder::NotNewer);
    let mut other = pointer();
    other.cluster_uuid = "other".to_owned();
    other.docs[0] = Some(DocOrder {
        primary_term: 9,
        seq_no: 9,
    });
    assert_eq!(
        other.order(&current),
        MirrorOrder::NotNewer,
        "another stock cluster"
    );
}

#[test]
fn a_body_key_names_its_bytes_and_a_fresh_nonce() {
    let key = mirror_body_key(b"body", "abc");
    assert!(key.ends_with("-abc"));
    assert!(mirror_body_matches(&key, b"body"));
    assert!(!mirror_body_matches(&key, b"other"));
    assert_ne!(key, mirror_body_key(b"body", "abd"));
}
