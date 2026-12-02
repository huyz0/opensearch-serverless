//! The pruning digest of a shard's last commit: per point field the mapping
//! types as a digested type, the smallest and largest value of any document.
//!
//! Ported from `ShardPublishing.digestOf` and `PruningDigest.compute`
//! (serverless/shell/src/main/java/org/opensearch/serverless/shard/ShardPublishing.java,
//! serverless/shell/src/main/java/org/opensearch/serverless/store/PruningDigest.java):
//! the bounds are each segment's BKD root bounds, which `.kdm` holds and the
//! shard's reader parses once a segment. The union over the segments covers
//! every document of the commit, deleted ones too, so it is never narrower.

use oss_format::{DigestBound, DigestField, DigestType, PruningDigest};

use super::Shard;
use crate::mapping::Mapping;

/// The locale tag the Java writes for a date's default `Locale.ROOT`.
const ROOT_LOCALE: &str = "und";

impl Shard<'_> {
    /// The digest of the commit the last [`Shard::refresh`] made: what the
    /// reader it opened holds. None when the shard has no commit, or a
    /// segment's points cannot be read: a manifest without a digest is never
    /// pruned.
    #[must_use]
    pub fn pruning_digest(&self) -> Option<PruningDigest> {
        let reader = self.reader.as_ref()?;
        digest_of(&self.mapping, reader.segment_readers()).ok()
    }
}

/// What one field of the digest is decoded as.
struct Wanted {
    ty: DigestType,
    format: Option<String>,
}

fn wanted(mapping: &Mapping) -> Vec<(String, Wanted)> {
    let mut out: Vec<(String, Wanted)> = mapping
        .leaves()
        .into_iter()
        .filter_map(|(name, leaf)| {
            let ty = DigestType::from_name(leaf.ty().name())?;
            let format = ty.is_date().then(|| {
                leaf.get("format")
                    .and_then(crate::mapping::Value::text)
                    .unwrap_or(crate::mapping::DEFAULT_DATE_FORMAT)
                    // ALLOC: one format a digested date field.
                    .to_owned()
            });
            Some((name, Wanted { ty, format }))
        })
        // ALLOC: one entry a digested leaf, at most the mapping's field limit.
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The digest over `segments`, for the fields `mapping` types as digested.
///
/// # Errors
///
/// A segment's points that do not decode.
pub(crate) fn digest_of(
    mapping: &Mapping,
    segments: &[lucene_search::directory_reader::SegmentReader],
) -> Result<PruningDigest, String> {
    let wanted = wanted(mapping);
    // ALLOC: one entry a digested field with points, at most the mapping's field limit.
    let mut found: Vec<DigestField> = Vec::new();
    for segment in segments {
        let points = segment.points_reader().map_err(|e| e.to_string())?;
        for info in &segment.field_infos().fields {
            if info.point_dimension_count != 1 {
                continue;
            }
            let Ok(at) = wanted.binary_search_by(|w| w.0.as_str().cmp(&info.name)) else {
                continue;
            };
            let Some((name, want)) = wanted.get(at) else {
                continue;
            };
            let Some(field) = points.field(info.number) else {
                continue;
            };
            let bytes = usize::try_from(field.bytes_per_dim).unwrap_or(0);
            let (Some(min), Some(max)) = (
                decode(want.ty, bytes, &field.min_packed_value),
                decode(want.ty, bytes, &field.max_packed_value),
            ) else {
                // A width the type does not have: no bound is better than a wrong one.
                // ALLOC: error path; one message.
                return Err(format!("field [{name}] has points of {bytes} bytes"));
            };
            let segment_field = DigestField {
                name: name.clone(),
                ty: want.ty,
                min,
                max,
                format: want.format.clone(),
                // ALLOC: one tag a digested date field.
                locale: want.ty.is_date().then(|| ROOT_LOCALE.to_owned()),
            };
            match found.iter_mut().find(|f| f.name == *name) {
                Some(existing) => widen(existing, &segment_field),
                None => found.push(segment_field),
            }
        }
    }
    Ok(PruningDigest::new(found))
}

fn widen(existing: &mut DigestField, more: &DigestField) {
    match (existing.min, more.min) {
        (DigestBound::Int(a), DigestBound::Int(b)) => existing.min = DigestBound::Int(a.min(b)),
        (DigestBound::Float(a), DigestBound::Float(b)) => {
            existing.min = DigestBound::Float(oss_format::lower_float(a, b));
        }
        _ => {}
    }
    match (existing.max, more.max) {
        (DigestBound::Int(a), DigestBound::Int(b)) => existing.max = DigestBound::Int(a.max(b)),
        (DigestBound::Float(a), DigestBound::Float(b)) => {
            existing.max = DigestBound::Float(oss_format::upper_float(a, b));
        }
        _ => {}
    }
}

/// A packed point of `bytes` bytes as `ty`'s bound; none for a width the
/// type does not use, or a floating value that is not finite.
fn decode(ty: DigestType, bytes: usize, packed: &[u8]) -> Option<DigestBound> {
    match (ty, bytes) {
        (DigestType::Long | DigestType::Date | DigestType::DateNanos, 8) => {
            Some(DigestBound::Int(sortable_long(packed)?))
        }
        (DigestType::Integer | DigestType::Short | DigestType::Byte, 4) => {
            Some(DigestBound::Int(i64::from(sortable_int(packed)?)))
        }
        (DigestType::Double, 8) => {
            let bits = sortable_long(packed)?;
            // `NumericUtils.sortableLongToDouble`.
            let raw = bits ^ ((bits >> 63) & i64::MAX);
            DigestBound::float(f64::from_bits(raw.cast_unsigned()))
        }
        (DigestType::Float, 4) => {
            let bits = sortable_int(packed)?;
            let raw = bits ^ ((bits >> 31) & i32::MAX);
            DigestBound::float(f64::from(f32::from_bits(raw.cast_unsigned())))
        }
        _ => None,
    }
}

/// `NumericUtils.sortableBytesToLong`.
fn sortable_long(packed: &[u8]) -> Option<i64> {
    let bytes: [u8; 8] = packed.get(..8)?.try_into().ok()?;
    Some(i64::from_be_bytes(bytes) ^ i64::MIN)
}

/// `NumericUtils.sortableBytesToInt`.
fn sortable_int(packed: &[u8]) -> Option<i32> {
    let bytes: [u8; 4] = packed.get(..4)?.try_into().ok()?;
    Some(i32::from_be_bytes(bytes) ^ i32::MIN)
}
