//! #[cfg(test)] What a blob key names, from its spelling alone
//! (docs/specs/ebs-holder-routing H2).

use super::{Named, named};

#[test]
fn a_term_blob_names_its_shard_under_any_base() {
    for base in ["", "base/", "a/segments/"] {
        for blob in ["blob", "packed/name/x"] {
            let key = format!("{base}segments/logs#u1#3/t=7/{blob}");
            assert_eq!(named(&key), Named::Shard("logs", "u1", "3"), "{key}");
        }
    }
}

#[test]
fn a_node_pack_is_a_pack_under_any_base() {
    for base in ["", "base/"] {
        let key = format!("{base}packs/n1/e=00000000000000000001/00000000000000000002");
        assert_eq!(named(&key), Named::Pack, "{key}");
    }
}

#[test]
fn other_keys_name_nothing() {
    for key in [
        "segments/logs#u1#3/manifest",
        "segments/logs#u1/t=1/b",
        "segments/logs#u1#3#4/t=1/b",
        "segments/logs#u1#x/t=1/b",
        "segments/#u1#3/t=1/b",
        "segments/logs##3/t=1/b",
        "segments/logs#u1#/t=1/b",
        "xsegments/logs#u1#3/t=1/b",
        "other/logs#u1#3/t=1/b",
        "segments/logs#u1#3/x=1/b",
        "segments/logs#u1#3/t=1/",
        "segments/logs#u1#3/t=1",
        "xpacks/n1/e=1/2",
        "packs/n1/x=1/2",
        "indices/logs",
        "seg/a",
        "",
    ] {
        assert_eq!(named(key), Named::Other, "{key}");
    }
}
