//! The pruning digest of a shard's last commit: per point field the mapping
//! types as a digested type, the smallest and largest value of any document.
//!
//! Ported from `ShardPublishing.digestOf` and `PruningDigest.compute`
//! (serverless/shell/src/main/java/org/opensearch/serverless/shard/ShardPublishing.java,
//! serverless/shell/src/main/java/org/opensearch/serverless/store/PruningDigest.java):
//! the bounds are each segment's BKD root bounds, which `.kdm` holds and the
//! shard's reader parses once a segment. The union over the segments covers
//! every document of the commit, deleted ones too, so it is never narrower.

use lucene_search::reader::LeafReader;
use oss_format::{
    DigestBound, DigestField, DigestType, FieldBloom, FieldBlooms, FieldBounds, KeywordBound,
    PruningDigest, TermBloom,
};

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
        self.pruning_digest_with_blooms(0)
    }

    /// [`Shard::pruning_digest`] with a term filter for each keyword or text
    /// field of at most `bloom_max_terms` distinct terms in the commit; 0
    /// writes none.
    #[must_use]
    pub fn pruning_digest_with_blooms(&self, bloom_max_terms: usize) -> Option<PruningDigest> {
        let reader = self.reader.as_ref()?;
        digest_of(&self.mapping, reader.segment_readers(), bloom_max_terms).ok()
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
    bloom_max_terms: usize,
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
    // Bounds the metadata cannot give are left out, never guessed: a failed
    // read gives no `absent` claim either.
    let bounds = bounds_of(mapping, segments).unwrap_or_default();
    // Filters are an extra: a read that fails writes none, never a guess.
    let blooms = blooms_of(mapping, segments, bloom_max_terms).unwrap_or_default();
    Ok(PruningDigest::new(found)
        .with_bounds(bounds)
        .with_blooms(blooms))
}

/// The most term bytes one field may hold in memory while its filter is built.
const MAX_BLOOM_TERM_BYTES: usize = 64 << 10;

/// A filter of each keyword or text field of `mapping` whose distinct terms
/// over `segments` number at most `max_terms`. The sum of the segments' term
/// counts, read from metadata, bounds the distinct count first, so a field
/// over the cap is never enumerated; a count that is unknown skips the field.
/// Terms of deleted documents stay in until a merge drops them, so a filter
/// only ever widens.
fn blooms_of(
    mapping: &Mapping,
    segments: &[lucene_search::directory_reader::SegmentReader],
    max_terms: usize,
) -> Result<FieldBlooms, String> {
    if max_terms == 0 {
        return Ok(FieldBlooms::default());
    }
    let max_terms = max_terms.min(oss_format::MAX_BLOOM_TERMS);
    // ALLOC: one filter a capped keyword or text field, at most the mapping's field limit.
    let mut out = Vec::new();
    for (name, leaf) in mapping.leaves() {
        if !matches!(leaf.ty().name(), "keyword" | "text") {
            continue;
        }
        let mut total = 0usize;
        let mut readable = true;
        // ALLOC: one handle a segment holding the field.
        let mut held = Vec::new();
        for segment in segments {
            // ALLOC: error path; one message.
            let Some(terms) = segment.terms(&name).map_err(|e| e.to_string())? else {
                continue;
            };
            match usize::try_from(terms.size()) {
                Ok(n) => total = total.saturating_add(n),
                Err(_) => readable = false,
            }
            held.push(terms);
            if !readable || total > max_terms {
                break;
            }
        }
        if !readable || total == 0 || total > max_terms {
            continue;
        }
        // ALLOC: at most max_terms distinct terms, at most MAX_BLOOM_TERMS.
        let mut distinct: std::collections::BTreeSet<Vec<u8>> = std::collections::BTreeSet::new();
        let mut spent = 0usize;
        for terms in &held {
            // ALLOC: error path; one message.
            let mut it = terms.iterator().map_err(|e| e.to_string())?;
            // ALLOC: error path; one message.
            while let Some(term) = it.next().map_err(|e| e.to_string())? {
                spent = spent.saturating_add(term.len());
                if spent > MAX_BLOOM_TERM_BYTES {
                    break;
                }
                // ALLOC: one term, bounded by MAX_BLOOM_TERM_BYTES in all.
                distinct.insert(term.to_vec());
            }
        }
        if spent > MAX_BLOOM_TERM_BYTES || distinct.is_empty() || distinct.len() > max_terms {
            continue;
        }
        out.push(FieldBloom {
            name,
            terms: u32::try_from(distinct.len()).unwrap_or(u32::MAX),
            bloom: TermBloom::build(distinct.len(), distinct.iter().map(Vec::as_slice)),
        });
    }
    Ok(FieldBlooms::new(out))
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

/// The mapping types whose Lucene field is named as the mapping names it, so
/// that a field no segment holds can be called absent.
const NAMED_AS_MAPPED: &[&str] = &[
    "keyword",
    "text",
    "long",
    "integer",
    "short",
    "byte",
    "double",
    "float",
    "half_float",
    "scaled_float",
    "date",
    "date_nanos",
    "boolean",
    "ip",
];

/// One keyword field's bound while the segments are folded in.
struct Folding {
    name: String,
    /// Smallest and largest term so far; none once a segment's cannot be used.
    range: Option<(Vec<u8>, Vec<u8>)>,
    spoiled: bool,
}

/// The keyword bounds and absent fields of `segments` under `mapping`: from
/// each segment's field infos and terms metadata, which the segment's open
/// has read already. Fails on a read that fails, so an unread segment never
/// makes a field look absent.
fn bounds_of(
    mapping: &Mapping,
    segments: &[lucene_search::directory_reader::SegmentReader],
) -> Result<FieldBounds, String> {
    let mut mapped: Vec<(String, bool)> = mapping
        .leaves()
        .into_iter()
        .filter(|(_, leaf)| NAMED_AS_MAPPED.contains(&leaf.ty().name()))
        // ALLOC: one entry a mapped leaf, at most the mapping's field limit.
        .map(|(name, leaf)| (name, leaf.ty().name() == "keyword"))
        .collect();
    mapped.sort_by(|a, b| a.0.cmp(&b.0));
    // ALLOC: one flag a mapped leaf, at most the mapping's field limit.
    let mut held = vec![false; mapped.len()];
    // ALLOC: one entry a keyword field with terms, at most the mapping's field limit.
    let mut folding: Vec<Folding> = Vec::new();
    for segment in segments {
        for info in &segment.field_infos().fields {
            let Ok(at) = mapped.binary_search_by(|m| m.0.as_str().cmp(&info.name)) else {
                continue;
            };
            let Some(((name, keyword), seen)) = mapped.get(at).zip(held.get_mut(at)) else {
                continue;
            };
            if holds_something(info) {
                *seen = true;
            }
            if !*keyword {
                continue;
            }
            // ALLOC: error path; one message.
            let Some(terms) = segment.terms(name).map_err(|e| e.to_string())? else {
                continue;
            };
            let (min, max) = (
                // ALLOC: error path; one message.
                terms.min().map_err(|e| e.to_string())?,
                // ALLOC: error path; one message.
                terms.max().map_err(|e| e.to_string())?,
            );
            let slot = match folding.iter().position(|f| f.name == *name) {
                Some(slot) => slot,
                None => {
                    // ALLOC: one entry a keyword field with terms, at most the mapping's field limit.
                    folding.push(Folding {
                        name: name.clone(),
                        range: None,
                        spoiled: false,
                    });
                    folding.len().saturating_sub(1)
                }
            };
            let Some(entry) = folding.get_mut(slot) else {
                continue;
            };
            match (min, max) {
                (Some(min), Some(max)) => match entry.range.as_mut() {
                    None if !entry.spoiled => entry.range = Some((min, max)),
                    Some((lo, hi)) => {
                        if min < *lo {
                            *lo = min;
                        }
                        if max > *hi {
                            *hi = max;
                        }
                    }
                    None => {}
                },
                // A segment with terms and no bounds: no claim for the field.
                _ => {
                    entry.spoiled = true;
                    entry.range = None;
                }
            }
        }
    }
    let keywords = folding
        .into_iter()
        .filter_map(|f| {
            let (min, max) = f.range?;
            Some(KeywordBound {
                name: f.name,
                min: String::from_utf8(min).ok()?,
                max: String::from_utf8(max).ok()?,
            })
        })
        // ALLOC: one entry a bounded keyword field.
        .collect();
    let absent = mapped
        .into_iter()
        .zip(held)
        .filter(|(_, seen)| !seen)
        .map(|((name, _), _)| name)
        // ALLOC: one name an absent field, capped by `FieldBounds::new`.
        .collect();
    Ok(FieldBounds::new(keywords, absent))
}

/// Whether a segment's field info says the segment holds the field in any
/// structure at all.
fn holds_something(info: &lucene_codecs::field_infos::FieldInfo) -> bool {
    use lucene_codecs::field_infos::{DocValuesType, IndexOptions};
    info.index_options != IndexOptions::None
        || info.doc_values_type != DocValuesType::None
        || info.point_dimension_count > 0
        || info.vector_dimension > 0
}
