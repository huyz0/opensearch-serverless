//! A `docvalue_fields` entry's `format`: the formats this node writes, as
//! `MappedFieldType.docValueFormat` would print them, at OpenSearch 3.10.0
//! (server/src/main/java/org/opensearch/common/time/DateFormatters.java).
//!
//! A date field's `date_time`, `strict_date_time`, `date_optional_time` and
//! `strict_date_optional_time` print with `STRICT_DATE_OPTIONAL_TIME_PRINTER`
//! (or, for `strict_date_time`, a printer giving the same text for an
//! instant of whole milliseconds in UTC), the field's default: Discover asks
//! for `date_time`. Any other format is not served yet; `geo_point` and
//! `boolean` fields refuse a format as OpenSearch does.

use crate::fetch::docvalue_fields::DocValueField;
use crate::mapping::{FieldType, Mapping};
use crate::search::ShardError;

/// The date formats whose text is the default format's.
const AS_DEFAULT: &[&str] = &[
    "date_time",
    "strict_date_time",
    "date_optional_time",
    "strict_date_optional_time",
];

/// Whether `entry`'s format is read as the field mapping's; the refusal of
/// one this node does not write.
pub(super) fn check(
    entry: &DocValueField,
    mapping: &Mapping,
    refuse: impl Fn(String) -> ShardError,
) -> Result<(), ShardError> {
    let Some(format) = entry.format.as_deref() else {
        return Ok(());
    };
    let name = entry.field.as_str();
    let ty = mapping.get(name).map(|f| &f.ty);
    match ty {
        _ if format == "use_field_mapping" => Ok(()),
        Some(FieldType::Date) if AS_DEFAULT.contains(&format) && !name.contains('*') => Ok(()),
        Some(ty @ (FieldType::GeoPoint | FieldType::Boolean)) => {
            let ty = crate::mapping_types::type_name(ty);
            // ALLOC: error path; one message.
            let reason = format!("Field [{name}] of type [{ty}] does not support custom formats");
            Err(refuse(reason))
        }
        _ => Err(refuse(
            // ALLOC: error path; one message.
            "a [docvalue_fields] format is not supported by this node yet".to_owned(),
        )),
    }
}
