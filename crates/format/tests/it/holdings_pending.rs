//! The pending repairs register's bytes (docs/specs/ebs-repair AC-3).

#![allow(clippy::disallowed_methods)]

use oss_format::{
    FormatError, MAX_PENDING, PendingRepair, decode_pending_repairs, encode_pending_repairs,
    pending_repairs_key,
};

fn entry(node: &str, ephemeral: &str, since: i64) -> PendingRepair {
    PendingRepair {
        node_id: node.to_owned(),
        ephemeral_id: ephemeral.to_owned(),
        dead_since: since,
    }
}

fn corrupt(bytes: &str) -> bool {
    matches!(
        decode_pending_repairs(bytes.as_bytes()),
        Err(FormatError::Corrupt { .. })
    )
}

// docs/specs/ebs-repair AC-3
#[test]
fn entries_round_trip_in_node_order() {
    assert_eq!(
        pending_repairs_key("b/").unwrap(),
        "b/cluster/holdings/pending"
    );
    assert!(pending_repairs_key("b").is_err());
    let none = encode_pending_repairs(&[]).unwrap();
    assert_eq!(none, "v1\n");
    assert!(decode_pending_repairs(none.as_bytes()).unwrap().is_empty());
    let two = [entry("n1", "e1", 1_700_000_000_000), entry("n2", "e-2", -5)];
    let text = encode_pending_repairs(&two).unwrap();
    assert_eq!(text, "v1\nn1 e1 1700000000000\nn2 e-2 -5\n");
    assert_eq!(decode_pending_repairs(text.as_bytes()).unwrap(), two);
}

// docs/specs/ebs-repair AC-3
#[test]
fn a_malformed_register_or_entry_set_is_refused() {
    for bad in [
        "",
        "v2\n",
        "v1\nn1 e1\n",
        "v1\nn1 e1 5 x\n",
        "v1\nn1 e1 five\n",
        "v1\nn/1 e1 5\n",
        "v1\nn1  5\n",
        "v1\nn2 e 1\nn1 e 1\n",
        "v1\nn1 e 1\nn1 f 2\n",
    ] {
        assert!(corrupt(bad), "{bad:?}");
    }
    assert!(decode_pending_repairs(&[0xff]).is_err());
    let unordered = [entry("n2", "e", 1), entry("n1", "e", 1)];
    assert!(encode_pending_repairs(&unordered).is_err());
    assert!(encode_pending_repairs(&[entry("n1", "e 1", 1)]).is_err());
    let full: Vec<PendingRepair> = (0..=MAX_PENDING)
        .map(|i| entry(&format!("n{i:05}"), "e", 1))
        .collect();
    assert!(encode_pending_repairs(&full).is_err());
    let at_bound = encode_pending_repairs(&full[..MAX_PENDING]).unwrap();
    assert_eq!(
        decode_pending_repairs(at_bound.as_bytes()).unwrap().len(),
        MAX_PENDING
    );
    let past = format!("{at_bound}n99999 e 1\n");
    assert!(corrupt(&past));
}
