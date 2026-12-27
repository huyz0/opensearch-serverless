//! The fields a migration's query may name. The copy and the tail decide
//! membership from `_source` (the subset rule), and the check before the
//! cutover counts the source with an indexed search: a field on which the
//! two could disagree is refused at the start, so a run that moved every
//! document it should is never failed by its check.

use std::collections::HashMap;

use oss_doc::mapping::{DEFAULT_DATE_FORMAT, FieldType, Formats, Leaf, Mapping, NumType, Value};

use crate::writer::migrate::subset::{Kind, Subset};

/// How each field `subset` names is compared, after refusing a field the
/// subset rule and an indexed count of the source could read differently,
/// or one the target maps differently from the source.
///
/// # Errors
///
/// The refusal, for a 400.
pub(super) fn kinds(
    subset: &Subset,
    source: &Mapping,
    target: &Mapping,
) -> Result<HashMap<String, Kind>, String> {
    // ALLOC: one entry a field the query names, bounded by MAX_CLAUSES.
    let mut fields = Vec::new();
    subset.fields(&mut fields);
    // ALLOC: one entry a field the query names.
    let mut kinds = HashMap::new();
    for field in fields {
        let from = leaf(source, field, "source")?;
        let to = leaf(target, field, "target")?;
        if from.type_name() != to.type_name() || from.get("format") != to.get("format") {
            // ALLOC: error path; one message.
            return Err(format!(
                "field [{field}] is mapped differently in the source and the target"
            ));
        }
        kinds.insert(field.to_owned(), kind_of(field, from)?);
    }
    dates(subset, &kinds)?;
    Ok(kinds)
}

/// The leaf `field` names in `mapping`, refused when an indexed search of
/// it can differ from what `_source` says.
fn leaf<'a>(mapping: &'a Mapping, field: &str, side: &str) -> Result<&'a Leaf, String> {
    let refused = |why: &str| -> String {
        // ALLOC: error path; one message.
        format!("field [{field}] {why} in the {side}: a migration query cannot name it")
    };
    let leaves = mapping.leaves();
    let (_, found) = leaves
        .iter()
        .find(|(name, _)| name == field)
        .ok_or_else(|| refused("is not mapped"))?;
    if leaves.iter().any(|(name, l)| {
        field
            .strip_prefix(name.as_str())
            .and_then(|r| r.strip_prefix('.'))
            .is_some_and(|sub| l.multi_fields().iter().any(|(n, _)| n == sub))
    }) {
        return Err(refused("is a multi-field, which `_source` does not hold"));
    }
    if mapping.nested_paths().iter().any(|p| {
        field
            .strip_prefix(p.as_str())
            .is_some_and(|r| r.starts_with('.'))
    }) {
        return Err(refused("is inside a nested object"));
    }
    if leaves
        .iter()
        .any(|(_, l)| l.copy_to().iter().any(|c| c == field))
    {
        return Err(refused("is filled by copy_to"));
    }
    let set = |name: &str, default: &Value| found.get(name).is_some_and(|v| v != default);
    if matches!(
        found.get("index"),
        Some(Value::Bool(false) | Value::Explicit(false, _))
    ) {
        return Err(refused("is not indexed"));
    }
    if set("ignore_above", &Value::Int(i32::MAX)) {
        return Err(refused("has ignore_above"));
    }
    if set("null_value", &Value::Null) {
        return Err(refused("has a null_value"));
    }
    if matches!(
        found.get("ignore_malformed"),
        Some(Value::Bool(true) | Value::Explicit(true, _))
    ) {
        return Err(refused("ignores malformed values"));
    }
    Ok(found)
}

/// How `leaf` compares, or why its type is refused.
fn kind_of(field: &str, leaf: &Leaf) -> Result<Kind, String> {
    let named = |what: &str| -> String {
        // ALLOC: error path; one message.
        format!(
            "field [{field}] is {what}: a migration query compares keyword, numeric, date or boolean fields"
        )
    };
    match leaf.ty() {
        FieldType::Keyword => {
            let normalizer = leaf.get("normalizer").and_then(|v| v.text());
            if normalizer.is_some_and(|n| n != "default") {
                return Err(named("a keyword with a normalizer"));
            }
            Ok(Kind::Keyword)
        }
        FieldType::Number(NumType::HalfFloat | NumType::ScaledFloat | NumType::Float) => Err(
            named("a float, half_float or scaled_float, whose values the index rounds"),
        ),
        FieldType::Number(t) => Ok(Kind::of_number(t)),
        FieldType::Date => {
            let pattern = leaf
                .get("format")
                .and_then(|v| v.text())
                .unwrap_or(DEFAULT_DATE_FORMAT);
            Formats::parse(pattern)
                .map(Kind::Date)
                .ok_or_else(|| named("a date in formats this node cannot read"))
        }
        FieldType::Boolean => Ok(Kind::Boolean),
        _ => Err(named(leaf.type_name())),
    }
}

/// Refuses a `term` or `terms` on a date field, and a `gt` or `lte` bound
/// on one: the index rounds a partial date in those up to the end of the
/// time it names, and the subset rule reads it at its start.
fn dates(subset: &Subset, kinds: &HashMap<String, Kind>) -> Result<(), String> {
    let is_date = |field: &str| matches!(kinds.get(field), Some(Kind::Date(_)));
    let refused = |field: &str, what: &str| -> String {
        // ALLOC: error path; one message.
        format!(
            "field [{field}] is a date: a migration query compares a date with a range's gte and lt only, not {what}"
        )
    };
    match subset {
        Subset::Term { field, .. } | Subset::Terms { field, .. } if is_date(field) => {
            Err(refused(field, "a term"))
        }
        Subset::Range { field, gt, lte, .. }
            if is_date(field) && (gt.is_some() || lte.is_some()) =>
        {
            Err(refused(field, "gt or lte"))
        }
        Subset::Bool { all, none, any, .. } => all
            .iter()
            .chain(none)
            .chain(any)
            .try_for_each(|c| dates(c, kinds)),
        _ => Ok(()),
    }
}
