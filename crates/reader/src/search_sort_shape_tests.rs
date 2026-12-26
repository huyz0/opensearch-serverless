//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use std::sync::Arc;

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use super::*;
use crate::dsl::sort::{Missing, NumericType, SortMode};
use crate::{OpenShard, open_shard};

fn shard() -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    let spec = Spec::new("sh", 20).segments_of(10).with_decimals();
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", "sh", 0).expect("opens")
}

fn field(name: &str, ascending: bool, options: FieldSortOptions) -> SortKey {
    SortKey::Field {
        field: name.to_owned(),
        ascending,
        nested: None,
        options,
    }
}

fn one(key: SortKey) -> Result<KeyShape, ShardError> {
    let shard = shard();
    // A lone key after the score, so no key is a sort by score alone.
    let keys = [SortKey::Score { ascending: true }, key];
    shapes(&keys, &shard, "sh").map(|s| s.expect("sorted").remove(1))
}

fn shaped(
    name: &str,
    ty: MergeType,
    missing: MergeMissing,
    reverse: bool,
    format: KeyFormat,
) -> KeyShape {
    KeyShape {
        field: Some(name.to_owned()),
        ty,
        missing,
        reverse,
        format,
    }
}

fn unmapped(ty: &str) -> FieldSortOptions {
    FieldSortOptions {
        unmapped_type: Some(ty.to_owned()),
        ..FieldSortOptions::default()
    }
}

#[test]
fn a_sort_by_descending_score_alone_has_no_shape() {
    let shard = shard();
    assert_eq!(
        shapes(&[SortKey::Score { ascending: false }], &shard, "sh").expect("ok"),
        None
    );
}

#[test]
fn score_and_doc_keys_carry_no_field_and_no_missing_value() {
    let shard = shard();
    let keys = [
        SortKey::Score { ascending: true },
        field("_doc", false, FieldSortOptions::default()),
        SortKey::Score { ascending: false },
    ];
    let got = shapes(&keys, &shard, "sh").expect("ok").expect("sorted");
    let plain = |ty, reverse| KeyShape {
        field: None,
        ty,
        missing: MergeMissing::None,
        reverse,
        format: KeyFormat::Raw,
    };
    assert_eq!(
        got,
        [
            plain(MergeType::Score, true),
            plain(MergeType::Doc, true),
            plain(MergeType::Score, false)
        ]
    );
}

#[test]
fn a_long_merges_as_a_long_with_its_missing_edge() {
    let d = FieldSortOptions::default;
    assert_eq!(
        one(field("n", true, d())).expect("ok"),
        shaped(
            "n",
            MergeType::Long,
            MergeMissing::Long(i64::MAX),
            false,
            KeyFormat::Raw
        )
    );
    assert_eq!(
        one(field("n", false, d())).expect("ok"),
        shaped(
            "n",
            MergeType::Long,
            MergeMissing::Long(i64::MIN),
            true,
            KeyFormat::Raw
        )
    );
    let first = FieldSortOptions {
        missing: Some(Missing::First),
        ..d()
    };
    assert_eq!(
        one(field("n", true, first)).expect("ok").missing,
        MergeMissing::Long(i64::MIN)
    );
    let value = FieldSortOptions {
        missing: Some(Missing::Number("7".to_owned())),
        ..d()
    };
    assert_eq!(
        one(field("n", true, value)).expect("ok").missing,
        MergeMissing::Long(7)
    );
}

#[test]
fn a_keyword_merges_as_a_string_missing_last_unless_asked_first() {
    let d = FieldSortOptions::default;
    assert_eq!(
        one(field("tag", true, d())).expect("ok"),
        shaped(
            "tag",
            MergeType::String,
            MergeMissing::StringLast,
            false,
            KeyFormat::Raw
        )
    );
    // Descending, last is `STRING_FIRST` in the natural order the merge
    // reverses, as `sortMissingLast(missing) ^ reverse` picks it.
    assert_eq!(
        one(field("tag", false, d())).expect("ok").missing,
        MergeMissing::StringFirst
    );
    let first = FieldSortOptions {
        missing: Some(Missing::First),
        ..d()
    };
    assert_eq!(
        one(field("tag", true, first)).expect("ok").missing,
        MergeMissing::StringFirst
    );
}

#[test]
fn decimals_merge_as_their_reduced_types() {
    let d = FieldSortOptions::default;
    assert_eq!(
        one(field("d", true, d())).expect("ok"),
        shaped(
            "d",
            MergeType::Double,
            MergeMissing::Double(f64::INFINITY),
            false,
            KeyFormat::Raw
        )
    );
    assert_eq!(
        one(field("f", false, d())).expect("ok"),
        shaped(
            "f",
            MergeType::Float,
            MergeMissing::Float(f32::NEG_INFINITY),
            true,
            KeyFormat::Raw
        )
    );
    // Custom comparators: their reduced type, and no missing value, as
    // `XFieldComparatorSource.missingValue(reverse)` answers null.
    assert_eq!(
        one(field("h", true, d())).expect("ok"),
        shaped(
            "h",
            MergeType::Float,
            MergeMissing::None,
            false,
            KeyFormat::Raw
        )
    );
    assert_eq!(
        one(field("s", false, d())).expect("ok"),
        shaped(
            "s",
            MergeType::Double,
            MergeMissing::None,
            true,
            KeyFormat::Raw
        )
    );
    let cast = FieldSortOptions {
        numeric_type: Some(NumericType::Double),
        ..d()
    };
    assert_eq!(
        one(field("n", true, cast)).expect("ok"),
        shaped(
            "n",
            MergeType::Double,
            MergeMissing::None,
            false,
            KeyFormat::Raw
        )
    );
}

#[test]
fn unmapped_keys_take_their_types_shape_and_format() {
    let shape = |ty: &str| one(field("nope", true, unmapped(ty))).expect("ok");
    assert_eq!(
        shape("date"),
        shaped(
            "__anonymous_date",
            MergeType::Long,
            MergeMissing::Long(i64::MAX),
            false,
            KeyFormat::Date
        )
    );
    assert_eq!(
        shape("boolean"),
        shaped(
            "__anonymous_boolean",
            MergeType::Int,
            MergeMissing::Int(i32::MAX),
            false,
            KeyFormat::Boolean
        )
    );
    assert_eq!(
        shape("integer"),
        shaped(
            "__anonymous_integer",
            MergeType::Int,
            MergeMissing::Int(i32::MAX),
            false,
            KeyFormat::Raw
        )
    );
    assert_eq!(shape("keyword").ty, MergeType::String);
}

#[test]
fn keys_not_shaped_are_refused_by_name() {
    let refused = |key| one(key).expect_err("refused").failure.reason;
    assert!(refused(field("_id", true, FieldSortOptions::default())).contains("[_id]"));
    let shard = shard();
    let nested = SortKey::Field {
        field: "c.n".to_owned(),
        ascending: true,
        nested: Some(crate::dsl::sort::NestedSort {
            path: "c".to_owned(),
            filter: None,
        }),
        options: FieldSortOptions::default(),
    };
    // Unmapped here: the engine refuses it before it is shaped.
    assert!(shapes(&[nested], &shard, "sh").is_err());
}

#[test]
fn an_int_missing_value_narrows_to_the_int_edges() {
    assert_eq!(narrow(i64::MAX), i32::MAX);
    assert_eq!(narrow(i64::MIN), i32::MIN);
    assert_eq!(narrow(-5), -5);
    assert_eq!(narrow(i64::from(i32::MAX) + 1), i32::MAX);
}

#[test]
fn merge_types_have_lucenes_ordinals() {
    let all = [
        MergeType::Score,
        MergeType::Doc,
        MergeType::String,
        MergeType::Int,
        MergeType::Float,
        MergeType::Long,
        MergeType::Double,
    ];
    let ordinals: Vec<u8> = all.iter().map(|t| t.ordinal()).collect();
    assert_eq!(ordinals, [0, 1, 2, 3, 4, 5, 6]);
}

#[test]
fn a_cast_or_a_summing_mode_is_a_custom_key_without_a_missing_value() {
    let d = FieldSortOptions::default;
    // A long as a long or a date as a date stays a plain field.
    let same = FieldSortOptions {
        numeric_type: Some(NumericType::Long),
        ..d()
    };
    assert_eq!(
        one(field("n", true, same)).expect("ok").missing,
        MergeMissing::Long(i64::MAX)
    );
    // A boolean as a long is a long key, not the boolean's int.
    let cast = |ty: &str| FieldSortOptions {
        numeric_type: Some(NumericType::Long),
        unmapped_type: Some(ty.to_owned()),
        ..d()
    };
    for ty in ["boolean", "integer"] {
        let got = one(field("nope", true, cast(ty))).expect("ok");
        assert_eq!(
            (got.ty, got.missing),
            (MergeType::Long, MergeMissing::None),
            "{ty}"
        );
    }
    let date_as_long = FieldSortOptions {
        numeric_type: Some(NumericType::Long),
        unmapped_type: Some("date".to_owned()),
        ..d()
    };
    let got = one(field("nope", true, date_as_long)).expect("ok");
    assert_eq!((got.ty, got.missing), (MergeType::Long, MergeMissing::None));
    for mode in [SortMode::Sum, SortMode::Avg, SortMode::Median] {
        let summed = FieldSortOptions {
            mode: Some(mode),
            ..d()
        };
        let got = one(field("n", true, summed)).expect("ok");
        assert_eq!(
            (got.ty, got.missing),
            (MergeType::Long, MergeMissing::None),
            "{mode:?}"
        );
    }
    let max = FieldSortOptions {
        mode: Some(SortMode::Max),
        ..d()
    };
    assert_eq!(
        one(field("n", true, max)).expect("ok").missing,
        MergeMissing::Long(i64::MAX)
    );
}
