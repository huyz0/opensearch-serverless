//! Tests of the custom registry, with a test codec.

use std::any::Any;
use std::sync::Arc;

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::*;
use crate::diff::MapDiff;

/// A custom holding one int, under any name.
#[derive(Debug, Clone, PartialEq)]
struct Counter {
    name: &'static str,
    value: i32,
}

impl Custom for Counter {
    fn name(&self) -> &str {
        self.name
    }
    fn minimal_supported_version(&self) -> WireVersion {
        WireVersion::SHELL
    }
    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        Ok(out.int(self.value)?)
    }
    fn eq_custom(&self, other: &dyn Custom) -> bool {
        other.as_any().downcast_ref::<Self>() == Some(self)
    }
    fn clone_custom(&self) -> Box<dyn Custom> {
        Box::new(self.clone())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Decodes `name`, but builds the custom under `builds`.
struct CounterCodec {
    name: &'static str,
    builds: &'static str,
}

impl CustomCodec for CounterCodec {
    fn name(&self) -> &'static str {
        self.name
    }
    fn read(&self, input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Box<dyn Custom>, StateError> {
        Ok(Box::new(Counter {
            name: self.builds,
            value: input.int("a counter")?,
        }))
    }
    fn read_diff(
        &self,
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
    ) -> Result<Box<dyn CustomDiff>, StateError> {
        Ok(Box::new(CompleteCustomDiff::read(input, ctx, |i, c| {
            self.read(i, c)
        })?))
    }
    fn diff(&self, _: &dyn Custom, after: &dyn Custom) -> Result<Box<dyn CustomDiff>, StateError> {
        Ok(Box::new(CompleteCustomDiff(Some(after.clone_custom()))))
    }
}

fn registry() -> CustomRegistry {
    let mut registry = CustomRegistry::empty();
    registry
        .register(
            CustomScope::Metadata,
            Arc::new(CounterCodec {
                name: "counter",
                builds: "counter",
            }),
        )
        .unwrap();
    registry
        .register(
            CustomScope::Metadata,
            Arc::new(CounterCodec {
                name: "liar",
                builds: "other",
            }),
        )
        .unwrap();
    registry
}

#[test]
fn a_registered_custom_round_trips_by_name() {
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let custom: Box<dyn Custom> = Box::new(Counter {
        name: "counter",
        value: 7,
    });
    let mut buf = Vec::new();
    write_named(custom.as_ref(), &mut Output::new(&mut buf, 64), &ctx).unwrap();
    assert_eq!(
        buf,
        [7, b'c', b'o', b'u', b'n', b't', b'e', b'r', 0, 0, 0, 7]
    );
    let back = read_named(&mut Input::new(&buf), CustomScope::Metadata, &ctx).unwrap();
    assert!(back.eq_custom(custom.as_ref()));
    assert!(PartialEq::eq(&back.clone(), &custom));
    assert_eq!(back.minimal_supported_version(), WireVersion::SHELL);
    assert_eq!(
        registry.names(CustomScope::Metadata).collect::<Vec<_>>(),
        ["counter", "liar"]
    );
    assert_eq!(format!("{registry:?}").matches("Metadata").count(), 2);
    // The other scope knows neither.
    let err = read_named(&mut Input::new(&buf), CustomScope::ClusterState, &ctx).err();
    assert!(matches!(err, Some(StateError::UnknownCustom { .. })));
}

#[test]
fn a_codec_that_builds_another_name_is_refused() {
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let bytes = [0, 0, 0, 1];
    assert!(read_keyed(&mut Input::new(&bytes), CustomScope::Metadata, "liar", &ctx).is_err());
    assert!(
        read_keyed(
            &mut Input::new(&bytes),
            CustomScope::Metadata,
            "counter",
            &ctx
        )
        .is_ok()
    );
}

#[test]
fn a_second_codec_for_a_name_is_refused() {
    let mut registry = registry();
    let err = registry
        .register(
            CustomScope::Metadata,
            Arc::new(CounterCodec {
                name: "counter",
                builds: "counter",
            }),
        )
        .err();
    assert_eq!(
        err,
        Some(StateError::DuplicateCustom {
            scope: CustomScope::Metadata,
            name: "counter".to_owned()
        })
    );
    // The same name in the other scope is another custom.
    registry
        .register(
            CustomScope::ClusterState,
            Arc::new(CounterCodec {
                name: "counter",
                builds: "counter",
            }),
        )
        .unwrap();
}

#[test]
fn a_complete_custom_diff_carries_the_value_or_keeps_the_old_one() {
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let codec = registry.codec(CustomScope::Metadata, "counter").unwrap();
    let before = Counter {
        name: "counter",
        value: 1,
    };
    for (bytes, want, version) in [
        (&[1u8, 0, 0, 0, 9][..], 9, WireVersion::SHELL),
        (&[0u8][..], 1, WireVersion::MIN_COMPAT),
    ] {
        let diff = codec.read_diff(&mut Input::new(bytes), &ctx).unwrap();
        assert_eq!(diff.minimal_supported_version(), version);
        let after = diff.apply(&before).unwrap();
        assert!(after.eq_custom(&Counter {
            name: "counter",
            value: want
        }));
        let mut buf = Vec::new();
        diff.clone()
            .write(&mut Output::new(&mut buf, 64), &ctx)
            .unwrap();
        assert_eq!(buf, bytes);
    }
}

#[test]
fn boxed_customs_compare_by_content_and_scopes_name_their_java_interface() {
    let one: Box<dyn Custom> = Box::new(Counter {
        name: "counter",
        value: 1,
    });
    let two: Box<dyn Custom> = Box::new(Counter {
        name: "counter",
        value: 2,
    });
    assert!(one == one.clone());
    assert!(one != two);
    assert_eq!(CustomScope::Metadata.java_name(), "Metadata.Custom");
    assert_eq!(CustomScope::ClusterState.java_name(), "ClusterState.Custom");
}

#[test]
fn a_customs_map_diff_writes_its_values_and_diffs_by_key() {
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let codec = CustomsCodec {
        scope: CustomScope::Metadata,
        ctx: &ctx,
    };
    let counter = |value| -> Box<dyn Custom> {
        Box::new(Counter {
            name: "counter",
            value,
        })
    };
    let diff: MapDiff<String, Box<dyn Custom>, Box<dyn CustomDiff>> = MapDiff {
        deletes: vec![],
        diffs: vec![(
            "counter".into(),
            Box::new(CompleteCustomDiff(Some(counter(7)))),
        )],
        upserts: vec![("counter".into(), counter(5))],
    };
    let mut buf = Vec::new();
    diff.write(&mut Output::new(&mut buf, 256), &codec).unwrap();
    // No deletes; one diff (key, present, int 7); one upsert (key, int 5):
    // values carry no name.
    let key = [7u8, b'c', b'o', b'u', b'n', b't', b'e', b'r'];
    let mut want = vec![0u8, 1];
    want.extend(key);
    want.extend([1, 0, 0, 0, 7, 1]);
    want.extend(key);
    want.extend([0, 0, 0, 5]);
    assert_eq!(buf, want);
    let back = MapDiff::read(&mut Input::new(&buf), &codec).unwrap();
    let mut before = Map::new();
    before.insert("counter".to_owned(), counter(1));
    let after = back.apply(&before, &codec).unwrap();
    assert!(after.get("counter").unwrap().eq_custom(&Counter {
        name: "counter",
        value: 5
    }));
}

#[test]
fn a_state_diff_with_a_custom_no_codec_reads_is_refused() {
    use crate::metadata::coordination::CoordinationMetadata;
    use crate::metadata::parts::StringMap;
    use crate::metadata::{Metadata, MetadataDiff};
    use crate::wire::generic::GenericValue;
    use crate::wire::settings::Settings;
    let registry = registry();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let metadata = |value: i32| {
        let mut customs: Map<String, Box<dyn Custom>> = Map::new();
        customs.insert(
            "unknown".into(),
            Box::new(Counter {
                name: "unknown",
                value,
            }),
        );
        Metadata {
            version: 1,
            cluster_uuid: "c".into(),
            cluster_uuid_committed: true,
            coordination: CoordinationMetadata::default(),
            transient_settings: Settings::default(),
            persistent_settings: Settings::default(),
            hashes_of_consistent_settings: StringMap(GenericValue::Map {
                tag: 10,
                entries: vec![],
            }),
            indices: Map::new(),
            templates: Map::new(),
            customs,
        }
    };
    assert!(matches!(
        MetadataDiff::between(&metadata(1), &metadata(2), &ctx),
        Err(StateError::UnknownCustom { .. })
    ));
    assert!(MetadataDiff::between(&metadata(1), &metadata(1), &ctx).is_ok());
}
