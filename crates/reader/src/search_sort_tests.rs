//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test sizes are small constants; an overflow panics the test, which
// fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use lucene_search::top_field::{SortField, SortType};
use lucene_util::numeric_utils::{double_to_sortable_long, float_to_sortable_int};

use super::*;
use crate::{OpenShard, open_shard};

fn shard() -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    let spec = Spec::new("so", 20).segments_of(10).with_keywords(2);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", "so", 0).expect("opens")
}

#[test]
fn a_doc_sort_reads_the_document_id_in_either_direction() {
    let shard = shard();
    for reverse in [false, true] {
        let (f, kind) = field_sort("_doc", reverse, &shard, "so").expect("sorts");
        assert_eq!(kind, KeyKind::Numeric);
        assert_eq!(f.reverse, reverse);
        assert_eq!(f.ty, SortType::Doc);
    }
}

#[test]
fn a_keyword_sorts_its_missing_values_last_in_either_direction() {
    let shard = shard();
    let (asc, kind) = field_sort("tag", false, &shard, "so").expect("sorts");
    assert_eq!((kind, asc.missing, asc.reverse), (KeyKind::Term, 1, false));
    let (desc, _) = field_sort("tag", true, &shard, "so").expect("sorts");
    assert_eq!((desc.missing, desc.reverse), (0, true));
}

#[test]
fn a_seq_no_sort_is_a_long_sort_with_missing_values_last() {
    let shard = shard();
    let (asc, kind) = field_sort("_seq_no", false, &shard, "so").expect("sorts");
    assert_eq!(kind, KeyKind::Numeric);
    assert_eq!(
        (asc.ty, asc.reverse, asc.missing),
        (SortType::Long, false, i64::MAX)
    );
    let (desc, _) = field_sort("_seq_no", true, &shard, "so").expect("sorts");
    assert_eq!((desc.reverse, desc.missing), (true, i64::MIN));
}

#[test]
fn a_plain_sort_on_a_geo_point_is_refused_as_stock_does() {
    let mut shard = shard();
    shard.meta.mapping = Arc::new(
        crate::SharedMapping::from_json(r#"{"properties":{"loc":{"type":"geo_point"}}}"#)
            .expect("mapping"),
    );
    let e = field_sort("loc", false, &shard, "so").expect_err("refused");
    assert_eq!(
        e.failure.reason,
        "can't sort on geo_point field without using specific sorting feature, like geo_distance"
    );
}

// docs/specs/sort-field-options AC-2 to AC-5.

use crate::dsl::sort::{FieldSortOptions, Missing, NumericType, SortMode};
use crate::search_sort_field::field_sort_with;
use lucene_search::top_field::Selector;

fn with(f: impl FnOnce(&mut FieldSortOptions)) -> FieldSortOptions {
    let mut o = FieldSortOptions::default();
    f(&mut o);
    o
}

fn sorted(
    shard: &OpenShard<Emulator>,
    name: &str,
    reverse: bool,
    o: &FieldSortOptions,
) -> (SortField, KeyKind) {
    field_sort_with(name, reverse, o, shard, "so").expect("sorts")
}

fn refused(
    shard: &OpenShard<Emulator>,
    name: &str,
    o: &FieldSortOptions,
) -> (&'static str, String) {
    let e = field_sort_with(name, false, o, shard, "so").expect_err("refused");
    (e.failure.kind, e.failure.reason)
}

#[test]
fn an_unmapped_field_sorts_as_its_unmapped_type_with_every_value_missing() {
    let shard = shard();
    let (kind, reason) = refused(&shard, "@timestamp", &FieldSortOptions::default());
    assert_eq!(kind, "query_shard_exception");
    assert_eq!(
        reason,
        "No mapping found for [@timestamp] in order to sort on"
    );
    let boolean = with(|o| o.unmapped_type = Some("boolean".into()));
    let (desc, kind) = sorted(&shard, "@timestamp", true, &boolean);
    assert_eq!(kind, KeyKind::Numeric);
    assert_eq!(
        (desc.field.as_str(), desc.ty, desc.missing),
        ("__anonymous_boolean", SortType::Int, i64::from(i32::MIN))
    );
    let (asc, _) = sorted(&shard, "@timestamp", false, &boolean);
    assert_eq!(asc.missing, i64::from(i32::MAX));
    let string = with(|o| o.unmapped_type = Some("string".into()));
    assert_eq!(
        sorted(&shard, "nope", false, &string).0.field,
        "__anonymous_keyword"
    );
    let keyword = with(|o| o.unmapped_type = Some("keyword".into()));
    let (k, kind) = sorted(&shard, "nope", false, &keyword);
    assert_eq!(
        (kind, k.ty, k.missing),
        (KeyKind::Term, SortType::String, 1)
    );
    let int = with(|o| o.unmapped_type = Some("integer".into()));
    let (i, _) = sorted(&shard, "nope", false, &int);
    assert_eq!((i.ty, i.missing), (SortType::Int, i64::from(i32::MAX)));
    // A mapped field ignores the unmapped type.
    let (n, _) = sorted(&shard, "n", false, &keyword);
    assert_eq!((n.field.as_str(), n.ty), ("n", SortType::Long));
    let ty = |t: &str| refused(&shard, "nope", &with(|o| o.unmapped_type = Some(t.into())));
    assert_eq!(
        ty("bogus"),
        (
            "illegal_argument_exception",
            "No mapper found for type [bogus]".into()
        )
    );
    assert_eq!(
        ty("scaled_float"),
        (
            "mapper_parsing_exception",
            "Field [scaling_factor] is required".into()
        )
    );
    assert!(ty("ip").1.contains("is not supported by this node yet"));
    assert!(
        ty("text")
            .1
            .contains("set fielddata=true on [__anonymous_text]")
    );
}

#[test]
fn the_mode_picks_a_value_and_defaults_by_the_order() {
    let shard = shard();
    let none = FieldSortOptions::default();
    assert_eq!(sorted(&shard, "n", false, &none).0.selector, Selector::Min);
    assert_eq!(sorted(&shard, "n", true, &none).0.selector, Selector::Max);
    assert_eq!(sorted(&shard, "tag", true, &none).0.selector, Selector::Max);
    for (mode, selector) in [
        (SortMode::Min, Selector::Min),
        (SortMode::Max, Selector::Max),
        (SortMode::Sum, Selector::Sum),
        (SortMode::Avg, Selector::Avg),
        (SortMode::Median, Selector::Median),
    ] {
        let o = with(|o| o.mode = Some(mode));
        assert_eq!(
            sorted(&shard, "n", true, &o).0.selector,
            selector,
            "{mode:?}"
        );
    }
    let min = with(|o| o.mode = Some(SortMode::Min));
    assert_eq!(sorted(&shard, "tag", true, &min).0.selector, Selector::Min);
    assert_eq!(
        refused(&shard, "tag", &with(|o| o.mode = Some(SortMode::Sum))),
        (
            "query_shard_exception",
            "we only support AVG, MEDIAN and SUM on number based fields".into()
        )
    );
}

#[test]
fn a_missing_value_sorts_first_last_or_as_the_value_given() {
    let shard = shard();
    let m = |v: Missing| with(|o| o.missing = Some(v));
    assert_eq!(
        sorted(&shard, "n", false, &m(Missing::First)).0.missing,
        i64::MIN
    );
    assert_eq!(
        sorted(&shard, "n", true, &m(Missing::First)).0.missing,
        i64::MAX
    );
    assert_eq!(
        sorted(&shard, "n", true, &m(Missing::Last)).0.missing,
        i64::MIN
    );
    assert_eq!(
        sorted(&shard, "n", false, &m(Missing::Number("7".into())))
            .0
            .missing,
        7
    );
    assert_eq!(
        sorted(&shard, "n", false, &m(Missing::Number("7.9".into())))
            .0
            .missing,
        7
    );
    assert_eq!(
        sorted(&shard, "n", false, &m(Missing::Text("-3".into())))
            .0
            .missing,
        -3
    );
    assert_eq!(
        sorted(&shard, "_seq_no", false, &m(Missing::First))
            .0
            .missing,
        i64::MIN
    );
    assert_eq!(
        refused(&shard, "n", &m(Missing::Text("7.5".into()))),
        (
            "number_format_exception",
            "For input string: \"7.5\"".into()
        )
    );
    assert_eq!(
        refused(&shard, "n", &m(Missing::Text("true".into()))),
        (
            "number_format_exception",
            "For input string: \"true\"".into()
        )
    );
    let unmapped_int = |v: Missing| {
        with(|o| {
            o.unmapped_type = Some("integer".into());
            o.missing = Some(v);
        })
    };
    assert_eq!(
        sorted(
            &shard,
            "x",
            false,
            &unmapped_int(Missing::Text("12".into()))
        )
        .0
        .missing,
        12
    );
    assert_eq!(
        refused(
            &shard,
            "x",
            &unmapped_int(Missing::Text("3000000000".into()))
        )
        .0,
        "number_format_exception"
    );
    // A decimal narrows to an int saturated, an integer by its low 32 bits.
    let int_number = |t: &str| unmapped_int(Missing::Number(t.into()));
    assert_eq!(
        sorted(&shard, "x", false, &int_number("3000000000.5"))
            .0
            .missing,
        i64::from(i32::MAX)
    );
    assert_eq!(
        sorted(&shard, "x", false, &int_number("4294967297"))
            .0
            .missing,
        1
    );
    assert_eq!(
        refused(&shard, "x", &unmapped_int(Missing::Text(" ".into()))),
        ("number_format_exception", "For input string: \" \"".into())
    );
    let blank_double = with(|o| {
        o.unmapped_type = Some("double".into());
        o.missing = Some(Missing::Text(" ".into()));
    });
    assert_eq!(
        refused(&shard, "x", &blank_double),
        ("number_format_exception", "empty String".into())
    );
    let seq_no = with(|o| o.numeric_type = Some(NumericType::Double));
    assert_eq!(sorted(&shard, "_seq_no", false, &seq_no).1, KeyKind::Double);
    let unmapped_double = with(|o| {
        o.unmapped_type = Some("double".into());
        o.missing = Some(Missing::Text(" 2.5 ".into()));
    });
    let (d, kind) = sorted(&shard, "x", false, &unmapped_double);
    assert_eq!(
        (kind, d.missing),
        (KeyKind::Double, double_to_sortable_long(2.5))
    );
    let unmapped_float = with(|o| {
        o.unmapped_type = Some("float".into());
        o.missing = Some(Missing::First);
    });
    let (f, _) = sorted(&shard, "x", false, &unmapped_float);
    assert_eq!(
        f.missing,
        i64::from(float_to_sortable_int(f32::NEG_INFINITY))
    );
    // A keyword's missing values go first or last; a value is not served.
    let (k, _) = sorted(&shard, "tag", false, &m(Missing::First));
    assert_eq!(k.missing, 0);
    let (k, _) = sorted(&shard, "tag", true, &m(Missing::First));
    assert_eq!(k.missing, 1);
    assert!(
        refused(&shard, "tag", &m(Missing::Text("zz".into())))
            .1
            .contains("is not supported by this node yet")
    );
}

#[test]
fn a_numeric_type_casts_the_values_where_it_can() {
    let shard = shard();
    let t = |ty: NumericType| with(|o| o.numeric_type = Some(ty));
    let (d, kind) = sorted(&shard, "n", false, &t(NumericType::Double));
    assert_eq!(kind, KeyKind::Double);
    assert!(matches!(d.ty, SortType::Custom(_)) && d.no_pruning, "{d:?}");
    let (l, kind) = sorted(&shard, "n", true, &t(NumericType::Long));
    assert_eq!(
        (kind, l.ty, l.selector),
        (KeyKind::Numeric, SortType::Long, Selector::Max)
    );
    let (l, _) = sorted(&shard, "n", false, &t(NumericType::Date));
    assert_eq!(l.ty, SortType::Long);
    let int = with(|o| {
        o.unmapped_type = Some("short".into());
        o.numeric_type = Some(NumericType::Long);
    });
    let (i, kind) = sorted(&shard, "x", false, &int);
    assert_eq!(
        (kind, i.ty, i.missing, i.no_pruning),
        (KeyKind::Numeric, SortType::Long, i64::MAX, true)
    );
    assert_eq!(
        refused(&shard, "tag", &t(NumericType::Long)),
        (
            "query_shard_exception",
            "[numeric_type] option cannot be set on a non-numeric field, got keyword".into()
        )
    );
    assert!(
        refused(&shard, "n", &t(NumericType::DateNanos))
            .1
            .contains("not supported by this node yet")
    );
    let double_as_long = with(|o| {
        o.unmapped_type = Some("double".into());
        o.numeric_type = Some(NumericType::Long);
    });
    assert!(
        refused(&shard, "x", &double_as_long)
            .1
            .contains("[numeric_type] [long]")
    );
    let double_as_double = with(|o| {
        o.unmapped_type = Some("double".into());
        o.numeric_type = Some(NumericType::Double);
    });
    assert_eq!(
        sorted(&shard, "x", false, &double_as_double).0.ty,
        SortType::Double
    );
}
