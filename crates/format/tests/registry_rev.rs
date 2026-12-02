//! docs/specs/job-framework slice 2: the registry's revision register.

use oss_format::{
    FormatError, MAX_REGISTRY_ENTRIES, MAX_REV_BYTES, RegistryRevs, RegistryShard,
    registry_rev_key_in, registry_shard_key_in,
};

#[test]
fn a_counter_is_bumped_in_byte_order_and_reads_back_what_was_written() {
    let mut revs = RegistryRevs::new();
    assert_eq!(revs.bump("zeta").unwrap(), 1);
    assert_eq!(revs.bump("alpha").unwrap(), 1);
    assert_eq!(revs.bump("zeta").unwrap(), 2);
    assert_eq!(revs.to_bytes(), b"alpha 1\nzeta 2\n");
    let back = RegistryRevs::parse(&revs.to_bytes()).unwrap();
    assert_eq!(back, revs);
    assert_eq!(back.rev("zeta"), Some(2));
    assert_eq!(back.rev("beta"), None);
}

#[test]
fn a_counter_wraps_and_stays_within_ten_digits() {
    let mut revs = RegistryRevs::parse(b"t 4294967295\n").unwrap();
    assert_eq!(revs.bump("t").unwrap(), 0);
    assert_eq!(revs.to_bytes(), b"t 0\n");
}

#[test]
fn a_damaged_register_is_refused() {
    for bad in [
        &b"a 1"[..],                // no newline
        b"a\n",                     // no counter
        b"a \n",                    // empty counter
        b"a 01\n",                  // leading zero
        b"a 1x\n",                  // not a number
        b"a 4294967296\n",          // past 32 bits
        b"a 12345678901\n",         // eleven digits
        b"b 1\na 1\n",              // out of order
        b"a 1\na 2\n",              // repeated
        b"a/b 1\n",                 // not a tenant id
        &[0xff, b' ', b'1', b'\n'], // not UTF-8
    ] {
        assert!(RegistryRevs::parse(bad).is_err(), "{bad:?}");
    }
    assert!(RegistryRevs::parse(b"").unwrap().is_empty());
}

#[test]
fn the_bounds_hold() {
    let mut revs = RegistryRevs::new();
    for n in 0..MAX_REGISTRY_ENTRIES {
        revs.bump(&format!("{n:064}")).unwrap();
    }
    assert!(matches!(
        revs.bump("one-more"),
        Err(FormatError::TooLarge { .. })
    ));
    assert!(revs.to_bytes().len() <= MAX_REV_BYTES);
    assert!(RegistryRevs::parse(&vec![b'a'; MAX_REV_BYTES + 1]).is_err());
}

#[test]
fn the_key_sits_beside_its_shard_and_the_shard_bytes_are_unchanged() {
    assert_eq!(
        registry_rev_key_in("b/", "alerting", 7).unwrap(),
        "b/alerting/registry/007.rev"
    );
    assert_eq!(
        registry_shard_key_in("b/", "alerting", 7).unwrap(),
        "b/alerting/registry/007"
    );
    assert!(registry_rev_key_in("b/", "alerting", 256).is_err());
    assert!(registry_rev_key_in("b", "alerting", 0).is_err());
    // An older build parses the shard a newer one writes as it always did: the
    // counters are in another register, so no tenant id gains a suffix.
    let mut shard = RegistryShard::new();
    shard.insert("acme").unwrap();
    let mut buf = vec![0u8; 64];
    let n = shard.write(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"acme\n");
}

#[test]
fn an_id_with_spaces_round_trips_and_a_pruned_tenant_restarts_where_told() {
    let mut revs = RegistryRevs::new();
    for id in ["a b", "x 1", "plain"] {
        revs.bump(id).unwrap();
    }
    let back = RegistryRevs::parse(&revs.to_bytes()).unwrap();
    assert_eq!(back, revs);
    assert_eq!(back.rev("x 1"), Some(1));
    assert!(revs.remove("a b"));
    assert!(!revs.remove("a b"));
    assert_eq!(revs.bump_from("a b", 777).unwrap(), 777);
    assert_eq!(
        revs.bump_from("a b", 5).unwrap(),
        778,
        "a counted tenant just counts on"
    );
    assert_eq!(revs.retain(|id| id == "plain"), 2);
    assert_eq!(revs.len(), 1);
}

fn why(bytes: &[u8]) -> String {
    RegistryRevs::parse(bytes).expect_err("refused").to_string()
}

#[test]
fn each_way_a_counter_can_be_wrong_is_refused_for_its_own_reason() {
    // A counter is refused as not a plain decimal, whichever way it is not one.
    for bad in [
        &b"a \n"[..],       // empty
        b"a 12345678901\n", // eleven digits
        b"a 1x\n",          // not all digits
        b"a 01\n",          // a leading zero
        b"a -1\n",          // a sign
    ] {
        assert!(why(bad).contains("plain decimal"), "{bad:?}: {}", why(bad));
    }
    // A plain decimal past 32 bits is refused for its size.
    assert!(why(b"a 4294967296\n").contains("32 bits"));
    // A lone zero is a counter; a longer run led by zero is not.
    assert_eq!(RegistryRevs::parse(b"a 0\n").unwrap().rev("a"), Some(0));
    assert!(RegistryRevs::parse(b"a 00\n").is_err());
}

#[test]
fn the_byte_bound_is_the_most_a_full_register_can_hold() {
    assert_eq!(MAX_REV_BYTES, 4096 * 76);
    // 4,096 entries of a 64-byte id and a ten-digit counter fill it exactly.
    let mut full = String::new();
    for n in 0..MAX_REGISTRY_ENTRIES {
        full.push_str(&format!("{n:064} 4000000000\n"));
    }
    assert_eq!(full.len(), MAX_REV_BYTES);
    assert_eq!(
        RegistryRevs::parse(full.as_bytes()).unwrap().len(),
        MAX_REGISTRY_ENTRIES
    );
    // One byte more is refused for its size, before anything is read.
    full.push('\n');
    assert!(matches!(
        RegistryRevs::parse(full.as_bytes()),
        Err(FormatError::TooLarge { .. })
    ));
}
