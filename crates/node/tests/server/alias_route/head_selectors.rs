use super::*;

#[test]
fn alias_head_expands_a_concrete_alias_selector_without_listing() {
    let r = rig();
    let adds = r#"{"actions":[{"add":{"index":"a","alias":"chosen"}},{"add":{"indices":["a","b"],"alias":"both"}},{"add":{"index":"b","alias":"outside"}}]}"#;
    let recorded = call(&r, "POST", "/_aliases", Some(adds));
    assert_eq!(recorded.status, 200, "{}", recorded.text());
    for (path, status, gets) in [
        ("/chosen/_alias", 200, 2),
        ("/chosen/_alias/chosen", 200, 2),
        ("/chosen/_alias/both", 200, 3),
        ("/chosen/_alias/outside", 404, 2),
        ("/both/_alias/outside", 200, 3),
        ("/chosen/_alias/absent", 404, 2),
    ] {
        let snapshot = || S3Op::ALL.map(|op| r.store.meter().count(op));
        let before = snapshot();
        let reply = call(&r, "HEAD", path, None);
        assert_eq!(reply.status, status, "{path}: {}", reply.text());
        assert!(reply.body.is_empty(), "{path}");
        for ((op, from), to) in S3Op::ALL.into_iter().zip(before).zip(snapshot()) {
            assert_eq!(
                to - from,
                if op == S3Op::Get { gets } else { 0 },
                "{path}: {op:?}"
            );
        }
    }
}

#[test]
fn alias_head_rejects_wide_membership_before_reading_any_member() {
    use oss_format::AliasRecord;

    let r = rig();
    let names: Vec<String> = (0..65).map(|i| format!("member-{i}")).collect();
    let members: Vec<&str> = names.iter().map(String::as_str).collect();
    let descriptors = DescriptorStore::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Conditional,
    )
    .expect("descriptors");
    descriptors
        .create_alias(&AliasRecord::new("wide", &members), 1, &mut vec![0; BUF])
        .expect("wide alias");
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = counts();
    let reply = call(&r, "HEAD", "/wide/_alias/wide", None);
    assert_eq!(reply.status, 429, "{}", reply.text());
    assert!(reply.body.is_empty());
    for ((op, from), to) in S3Op::ALL.into_iter().zip(before).zip(counts()) {
        assert_eq!(to - from, u64::from(op == S3Op::Get), "{op:?}");
    }
}

#[test]
fn alias_head_selector_fits_the_default_request_body_pool() {
    use oss_format::{AliasRecord, MAX_POINT_IN_TIME_BYTES};
    use oss_mem::{BudgetConfig, Pool};

    let limits = BudgetConfig::new(1 << 30)
        .with_pool(Pool::RequestBodies, 204 << 20)
        .expect("production-sized body pool");
    let r = rig_with_alias_buffer(MAX_POINT_IN_TIME_BYTES, MemoryBudget::new(&limits));
    let descriptors = DescriptorStore::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Conditional,
    )
    .expect("descriptors");
    let mut concrete = oss_format::IndexRecord::new("large", "large-id", 1);
    let mapping = r#"{"properties":{}}"#;
    // ALLOC: one valid mapping at the supported 8 MiB input limit.
    let mut large = String::from(mapping);
    large.extend(std::iter::repeat_n(
        ' ',
        (8usize << 20).saturating_sub(mapping.len()),
    ));
    concrete.mapping = Some(std::borrow::Cow::Owned(large));
    // ALLOC: the 16 MiB production descriptor buffer used to seed the fixture.
    let mut register = vec![0; MAX_POINT_IN_TIME_BYTES];
    descriptors
        .create(&concrete, 1, &mut register)
        .expect("large index descriptor");
    assert_eq!(call(&r, "HEAD", "/large/_alias", None).status, 200);

    for name in ["pick", "filter"] {
        descriptors
            .create_alias(&AliasRecord::new(name, &["large"]), 1, &mut vec![0; BUF])
            .expect("one member");
    }
    let response = call(&r, "HEAD", "/pick/_alias/filter", None);
    assert_eq!(response.status, 200, "{}", response.text());
    assert!(response.body.is_empty());
}
