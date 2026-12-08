//! New HNSW engine contracts and existing stored formats have separate admission.

use oss_doc::mapping::{DynType, Mapping, ParseOptions};

const LEGACY: &str = r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw","parameters":{"m":4,"ef_search":19}}}}}"#;

fn on() -> ParseOptions {
    ParseOptions {
        knn: Some(true),
        ..ParseOptions::default()
    }
}

#[test]
fn fresh_faiss_and_default_engine_methods_refuse_without_redefining_methodless() {
    for raw in [
        LEGACY.to_owned(),
        LEGACY.replace(r#""engine":"faiss","#, ""),
    ] {
        for options in [on(), ParseOptions::STORED] {
            let error =
                Mapping::parse_with(raw.as_bytes(), options).expect_err("native Faiss unavailable");
            assert!(
                error.reason.contains("native Faiss graph storage"),
                "{error:?}"
            );
        }
        let error = Mapping::parse_pinned(raw.as_bytes(), on()).unwrap_err();
        assert!(error.reason.contains("native Faiss graph storage"));
    }
    assert!(
        Mapping::parse_with(
            LEGACY
                .replace("faiss", "lucene")
                .replace(r#","ef_search":19"#, "")
                .as_bytes(),
            on()
        )
        .is_ok()
    );
    assert!(
        Mapping::parse_with(
            br#"{"properties":{"v":{"type":"knn_vector","dimension":3}}}"#,
            on()
        )
        .is_ok()
    );
}

#[test]
fn legacy_privilege_is_at_the_existing_leaf_not_its_parent_or_sibling() {
    let stored = Mapping::from_descriptor(Some(LEGACY)).expect("legacy");
    let echo = stored
        .parse_update(LEGACY.as_bytes(), on())
        .expect("existing method echo");
    assert_eq!(stored.merge(&echo).unwrap(), stored);
    let scalar = stored
        .parse_update(br#"{"properties":{"tag":{"type":"keyword"}}}"#, on())
        .unwrap();
    assert!(
        stored
            .merge(&scalar)
            .unwrap()
            .to_json()
            .contains("ef_search")
    );
    for raw in [LEGACY.replace("\"v\":", "\"new\":"),
        r#"{"properties":{"o":{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw","parameters":{"m":4,"ef_search":19}}}}}}}"#.to_owned(),
        r#"{"properties":{"tag":{"type":"text","fields":{"v":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw"}}}}}}"#.to_owned()] {
        let error = stored.parse_update(raw.as_bytes(), on()).expect_err("new leaf is not legacy");
        assert!(error.reason.contains("native Faiss graph storage"), "{raw}: {error:?}");
    }
    let changed = stored
        .parse_update(LEGACY.replace(r#""m":4"#, r#""m":8"#).as_bytes(), on())
        .unwrap();
    assert!(
        stored.merge(&changed).is_err(),
        "legacy cannot change immutable method"
    );
}

#[test]
fn existing_object_and_multifield_vectors_keep_only_their_own_legacy_privilege() {
    let root = oss_doc::mapping::json::parse(LEGACY.as_bytes()).unwrap();
    let field = root.get("properties").unwrap().get("v").unwrap().to_json();
    for omitted in [false, true] {
        let field = if omitted {
            field.replace(r#""engine":"faiss","#, "")
        } else {
            field.clone()
        };
        for body in [
            format!(r#"{{"properties":{{"o":{{"properties":{{"v":{field}}}}}}}}}"#),
            format!(r#"{{"properties":{{"t":{{"type":"text","fields":{{"v":{field}}}}}}}}}"#),
        ] {
            let stored = Mapping::from_descriptor(Some(&body)).unwrap();
            let echo = stored.parse_update(body.as_bytes(), on()).unwrap();
            let merged = stored.merge(&echo).unwrap();
            assert_eq!(merged, stored);
            assert_eq!(
                Mapping::from_descriptor(Some(&merged.to_json())).unwrap(),
                stored
            );
            let moved = body.replace(r#""v":"#, r#""new":"#);
            let error = stored.parse_update(moved.as_bytes(), on()).unwrap_err();
            assert!(error.is_unsupported());
            assert!(error.reason.contains("native Faiss graph storage"));
        }
    }
}

#[test]
fn unrelated_and_explicit_lucene_multifield_templates_remain_accepted() {
    for field in [
        r#"{"type":"long","fields":{"raw":{"type":"keyword"}}}"#,
        r#"{"type":"long","fields":{"v":{"type":"knn_vector","dimension":1,"method":{"engine":"lucene","name":"hnsw"}}}}"#,
    ] {
        let raw = format!(
            r#"{{"dynamic_templates":[{{"numbers":{{"match_mapping_type":"long","mapping":{field}}}}}]}}"#
        );
        let mapping = Mapping::parse_with(raw.as_bytes(), on()).unwrap();
        let leaf = mapping.templates()[0].build("n", DynType::Long).unwrap();
        assert_eq!(leaf.ty().name(), "long");
        if field.contains("raw") {
            let parsed = oss_doc::document::parse(&mapping, "one", br#"{"n":7}"#).unwrap();
            assert!(parsed.fields.iter().any(|(name, value)| name == "n.raw"
                && matches!(value, oss_doc::document::FieldValue::Keyword(v) if v == "7")));
        } else {
            assert_eq!(
                leaf.multi_fields()[0].1.ty(),
                oss_doc::mapping::FieldType::Knn
            );
        }
    }
}

#[test]
fn template_substitutions_cannot_create_fresh_faiss_but_legacy_instantiation_remains() {
    let template = r#"{"dynamic_templates":[{"v":{"match":"v*","mapping":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw","parameters":{"m":4}}}}}]}"#;
    for raw in [
        template.to_owned(),
        template.replace("hnsw", "HnSw").replace("faiss", "FAISS"),
        template.replace("faiss", "{name}"),
        template.replace("hnsw", "{name}"),
        template.replace(r#""engine":"faiss","#, ""),
    ] {
        assert!(Mapping::parse_with(raw.as_bytes(), on()).is_err(), "{raw}");
    }
    let stored = Mapping::from_descriptor(Some(template)).unwrap();
    assert!(stored.templates()[0].build("v1", DynType::Double).is_ok());
    let reordered = r#"{"dynamic_templates":[{"v":{"mapping":{"method":{"parameters":{"m":4},"name":"hnsw","engine":"faiss"},"dimension":3,"type":"knn_vector"},"match":"v*"}}]}"#;
    let echo = stored
        .parse_update(reordered.as_bytes(), on())
        .expect("object order does not change a template");
    assert!(stored.merge(&echo).is_ok());
    let changed = template.replace("v*", "changed*");
    assert!(stored.parse_update(changed.as_bytes(), on()).is_err());
    let removal = stored
        .parse_update(
            br#"{"dynamic_templates":[{"k":{"match":"*","mapping":{"type":"keyword"}}}]}"#,
            on(),
        )
        .expect("removing every Faiss template needs no legacy exception");
    let empty = stored
        .parse_update(br#"{"dynamic_templates":[]}"#, on())
        .unwrap();
    assert_eq!(
        stored.merge(&empty).unwrap(),
        stored,
        "the pre-existing empty-list merge limitation is not a removal claim"
    );
    let removed = stored.merge(&removal).unwrap();
    assert!(
        removed.parse_update(template.as_bytes(), on()).is_err(),
        "removing a template removes its grandfathered eligibility"
    );
    let binary = template.replace(r#""m":4"#, r#""m":4,"encoder":{"name":"binary"}"#);
    let legacy = Mapping::from_descriptor(Some(&binary)).unwrap();
    assert!(legacy.templates()[0].build("v1", DynType::Double).is_err());
}

#[test]
fn comparison_reservation_is_lazy_and_unrelated_tail_templates_keep_legacy_priority() {
    let raw = r#"{"dynamic_templates":[{"v":{"match":"v*","mapping":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw"}}}}]}"#;
    let stored = Mapping::from_descriptor(Some(raw)).unwrap();
    let fail = &mut |_| {
        Err(oss_doc::mapping::MappingError::illegal_state(
            "comparison denied",
        ))
    };
    assert!(
        stored
            .parse_update_with_reservation(
                br#"{"properties":{"tag":{"type":"keyword"}}}"#,
                on(),
                fail
            )
            .is_ok()
    );
    assert!(
        stored
            .parse_update_with_reservation(raw.as_bytes(), on(), fail)
            .is_ok(),
        "identical template needs no sort arrays"
    );
    for different in [
        raw.replace(r#""v":{"match":"#, r#""renamed":{"match":"#),
        raw.replace(
            r#""match":"v*","#,
            r#""match":"v*","match_mapping_type":"double","#,
        ),
    ] {
        let error = stored
            .parse_update_with_reservation(different.as_bytes(), on(), fail)
            .unwrap_err();
        assert!(
            error.is_unsupported(),
            "obvious prefix mismatch needs no scratch: {error:?}"
        );
        assert!(
            error
                .reason
                .contains("retained Faiss HNSW dynamic-template prefix")
        );
    }
    let reordered = r#"{"dynamic_templates":[{"v":{"mapping":{"method":{"name":"hnsw","engine":"faiss"},"dimension":3,"type":"knn_vector"},"match":"v*"}}]}"#;
    let error = stored
        .parse_update_with_reservation(reordered.as_bytes(), on(), fail)
        .unwrap_err();
    assert_eq!(error.reason, "comparison denied");
    let mut charges = Vec::new();
    let echo = stored
        .parse_update_with_reservation(reordered.as_bytes(), on(), &mut |bytes| {
            charges.push(bytes);
            Ok(())
        })
        .unwrap();
    assert!(stored.merge(&echo).is_ok());
    assert_eq!(charges.len(), 1);
    assert!(
        charges[0] > 0 && charges[0] <= raw.len().saturating_add(reordered.len()).saturating_mul(4)
    );
    let appended = raw.replace(
        "]}",
        r#",{"other":{"match":"*","mapping":{"type":"keyword"}}}]}"#,
    );
    let next = stored
        .parse_update(appended.as_bytes(), on())
        .expect("safe lower-priority non-Faiss addition");
    let merged = stored.merge(&next).unwrap();
    let shortened = merged.parse_update(raw.as_bytes(), on()).unwrap_err();
    assert!(shortened.is_unsupported());
    assert!(
        shortened
            .reason
            .contains("retained Faiss HNSW dynamic-template prefix")
    );
    let added_faiss = raw.replace(
        "]}",
        r#",{"extra":{"match":"extra*","mapping":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw"}}}}]}"#,
    );
    let error = stored
        .parse_update(added_faiss.as_bytes(), on())
        .unwrap_err();
    assert!(error.is_unsupported());
    assert!(error.reason.contains("native Faiss graph storage"));
    let refused =
        oss_doc::document::parse(&merged, "one", br#"{"v1":[1,2,3],"k1":"text"}"#).unwrap_err();
    assert!(
        refused
            .caused_by
            .as_deref()
            .is_some_and(|e| e.reason
                == "a dynamic template that maps the object or array [v1] to [knn_vector]"),
        "the higher-priority vector template still wins, retaining its existing array refusal: {refused:?}"
    );
    assert_eq!(
        merged.templates()[0]
            .build("v1", DynType::Double)
            .unwrap()
            .ty(),
        oss_doc::mapping::FieldType::Knn
    );
    assert_eq!(
        merged.templates()[1]
            .build("k1", DynType::String)
            .unwrap()
            .ty(),
        oss_doc::mapping::FieldType::Keyword
    );
}

#[test]
fn template_array_order_and_duplicate_json_refusals_are_preserved() {
    let raw = r#"{"dynamic_templates":[{"v":{"match":["a*","b*"],"mapping":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw"}}}}]}"#;
    let stored = Mapping::from_descriptor(Some(raw)).unwrap();
    let same = r#"{"dynamic_templates":[{"v":{"mapping":{"type":"knn_vector","dimension":3,"method":{"name":"hnsw","engine":"faiss"}},"match":["a*","b*"]}}]}"#;
    assert!(stored.parse_update(same.as_bytes(), on()).is_ok());
    let changed = same.replace(r#"["a*","b*"]"#, r#"["b*","a*"]"#);
    assert!(
        stored.parse_update(changed.as_bytes(), on()).is_err(),
        "retained template arrays keep their existing order"
    );
    let duplicate = raw.replace(r#""match":["a*","b*"]"#, r#""match":"a*","match":"b*""#);
    let error = Mapping::from_descriptor(Some(&duplicate)).unwrap_err();
    assert!(error.reason.contains("Duplicate field 'match'"));
    let error = stored.parse_update(duplicate.as_bytes(), on()).unwrap_err();
    assert!(error.reason.contains("Duplicate field 'match'"));
}

fn admitting() -> ParseOptions {
    ParseOptions {
        faiss_hnsw: true,
        ..on()
    }
}

#[test]
fn with_the_setting_on_a_new_faiss_hnsw_field_is_admitted_as_the_stock_plugin_does() {
    for raw in [
        LEGACY.to_owned(),
        LEGACY.replace(r#""engine":"faiss","#, ""),
    ] {
        let mapping = Mapping::parse_with(raw.as_bytes(), admitting()).expect("admitted");
        assert!(mapping.parse_update(raw.as_bytes(), admitting()).is_ok());
        assert!(Mapping::parse_pinned(raw.as_bytes(), admitting()).is_ok());
        // Off again, a fresh request refuses while the stored mapping stays readable.
        assert!(Mapping::parse_with(raw.as_bytes(), on()).is_err());
        assert!(Mapping::from_descriptor(Some(&raw)).is_ok());
    }
}

#[test]
fn with_the_setting_on_a_faiss_template_is_admitted_and_off_it_refuses() {
    let raw = r#"{"dynamic_templates":[{"t":{"match":"vec*","mapping":{"type":"knn_vector","dimension":3,"method":{"engine":"faiss","name":"hnsw"}}}}]}"#;
    assert!(Mapping::parse_with(raw.as_bytes(), admitting()).is_ok());
    assert!(Mapping::parse_with(raw.as_bytes(), on()).is_err());
}
