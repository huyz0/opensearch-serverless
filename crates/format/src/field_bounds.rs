//! What a published commit's keyword fields range over, and which mapped
//! fields it holds nothing of: two more facts, beside the numeric
//! [`PruningDigest`](crate::PruningDigest), that let a search skip a cold
//! shard its query cannot match.
//!
//! They ride in the commit manifest under their own top-level key,
//! `field_bounds`, which the Java manifest reader skips; a Java writer's
//! republish drops it, which only means the shard is not pruned on it.
//!
//! ```text
//! "field_bounds":{"keywords":{"region":{"min":"ap","max":"us"}},"absent":["legacy_id"]}
//! ```
//!
//! A bound is only ever as wide as its commit or wider, and a field the
//! object does not name is judged as "maybe": every cap here drops entries,
//! never narrows one.

use crate::error::{FormatError, corrupt};
use crate::geo_bounds::{self, GeoBound};
use crate::json::{Reader, Token};
use crate::json_write::push_string;

const WHAT: &str = "field bounds";

/// The longest keyword bound written, in bytes; a field with a longer bound
/// has no entry.
pub const MAX_BOUND_BYTES: usize = 32;

/// The most absent field names written.
pub const MAX_ABSENT_FIELDS: usize = 64;

/// The most bytes of entries the object holds in all: keyword bounds up to
/// three quarters of it, absent names up to the rest.
pub const MAX_FIELD_BOUNDS_BYTES: usize = 2048;

/// A keyword field's smallest and largest term in a commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeywordBound {
    /// The field's full name.
    pub name: String,
    /// The smallest term any segment holds, bytewise.
    pub min: String,
    /// The largest.
    pub max: String,
}

/// A commit's keyword bounds and absent fields, each in name order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FieldBounds {
    keywords: Vec<KeywordBound>,
    absent: Vec<String>,
    geo: Vec<GeoBound>,
}

impl FieldBounds {
    /// Bounds of `keywords` and `absent`: sorted by name, the first of a name
    /// kept, a bound that is empty-named, over [`MAX_BOUND_BYTES`] or out of
    /// order dropped, and entries past the byte and name caps dropped.
    #[must_use]
    pub fn new(mut keywords: Vec<KeywordBound>, mut absent: Vec<String>) -> Self {
        keywords.retain(|k| {
            !k.name.is_empty()
                && k.min.len() <= MAX_BOUND_BYTES
                && k.max.len() <= MAX_BOUND_BYTES
                && k.min <= k.max
        });
        keywords.sort_by(|a, b| a.name.cmp(&b.name));
        keywords.dedup_by(|b, a| a.name == b.name);
        let mut spent = 0usize;
        keywords.retain(|k| {
            spent = spent
                .saturating_add(json_len(&k.name))
                .saturating_add(json_len(&k.min))
                .saturating_add(json_len(&k.max))
                .saturating_add(24);
            spent <= MAX_FIELD_BOUNDS_BYTES / 4 * 3
        });
        absent.retain(|a| !a.is_empty());
        absent.sort();
        absent.dedup();
        absent.truncate(MAX_ABSENT_FIELDS);
        let mut spent = 0usize;
        absent.retain(|a| {
            spent = spent.saturating_add(json_len(a)).saturating_add(1);
            spent <= MAX_FIELD_BOUNDS_BYTES / 4
        });
        Self {
            keywords,
            absent,
            // ALLOC: empty until `with_geo`.
            geo: Vec::new(),
        }
    }

    /// These bounds with the geo boxes `geo` (sorted, capped by [`geo_bounds::MAX_GEO_FIELDS`] and
    /// [`geo_bounds::MAX_GEO_BYTES`], whole entries dropped past them).
    #[must_use]
    pub fn with_geo(mut self, geo: Vec<GeoBound>) -> Self {
        self.geo = geo_bounds::normalise(geo);
        self
    }

    /// Every geo box, in name order.
    #[must_use]
    pub fn geo(&self) -> &[GeoBound] {
        &self.geo
    }

    /// The box of geo field `name`, if held.
    #[must_use]
    pub fn geo_bound(&self, name: &str) -> Option<&GeoBound> {
        self.geo
            .binary_search_by(|g| g.name.as_str().cmp(name))
            .ok()
            .and_then(|at| self.geo.get(at))
    }

    /// Every keyword bound, in name order.
    #[must_use]
    pub fn keywords(&self) -> &[KeywordBound] {
        &self.keywords
    }

    /// The bound of keyword field `name`, if held.
    #[must_use]
    pub fn keyword(&self, name: &str) -> Option<&KeywordBound> {
        self.keywords
            .binary_search_by(|k| k.name.as_str().cmp(name))
            .ok()
            .and_then(|at| self.keywords.get(at))
    }

    /// Every absent field name, sorted.
    #[must_use]
    pub fn absent(&self) -> &[String] {
        &self.absent
    }

    /// Whether the commit holds nothing of field `name`.
    #[must_use]
    pub fn is_absent(&self, name: &str) -> bool {
        self.absent
            .binary_search_by(|a| a.as_str().cmp(name))
            .is_ok()
    }

    /// Whether there is nothing to write.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keywords.is_empty() && self.absent.is_empty() && self.geo.is_empty()
    }

    /// Bounds covering everything either covers: a keyword both bound, over
    /// the union of the two ranges, and a field absent from both.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let keywords = self
            .keywords
            .iter()
            .filter_map(|mine| {
                let theirs = other.keyword(&mine.name)?;
                Some(KeywordBound {
                    name: mine.name.clone(),
                    min: mine.min.clone().min(theirs.min.clone()),
                    max: mine.max.clone().max(theirs.max.clone()),
                })
            })
            // ALLOC: one entry a keyword both bound, at most MAX_FIELD_BOUNDS_BYTES.
            .collect();
        let absent = self
            .absent
            .iter()
            .filter(|a| other.is_absent(a))
            .cloned()
            // ALLOC: one name both lack, at most MAX_ABSENT_FIELDS.
            .collect();
        Self {
            keywords,
            absent,
            geo: geo_bounds::union(&self.geo, &other.geo),
        }
    }

    /// Appends the `field_bounds` object.
    pub fn write_json(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"{\"keywords\":{");
        for (i, k) in self.keywords.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            push_string(out, &k.name);
            out.extend_from_slice(b":{\"min\":");
            push_string(out, &k.min);
            out.extend_from_slice(b",\"max\":");
            push_string(out, &k.max);
            out.push(b'}');
        }
        out.extend_from_slice(b"},\"absent\":[");
        for (i, a) in self.absent.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            push_string(out, a);
        }
        out.push(b']');
        if !self.geo.is_empty() {
            geo_bounds::write(out, &self.geo);
        }
        out.push(b'}');
    }

    /// Reads the object, `json` positioned before its opening brace.
    pub(crate) fn read(json: &mut Reader<'_>) -> Result<Self, FormatError> {
        if json.expect_token()? != Token::StartObject {
            return Err(corrupt(WHAT, "expected an object"));
        }
        // ALLOC: one entry a keyword field, at most what `new` keeps.
        let mut keywords = Vec::new();
        // ALLOC: one name an absent field, at most what `new` keeps.
        let mut absent = Vec::new();
        // ALLOC: one entry a geo field, at most what `with_geo` keeps.
        let mut geo = Vec::new();
        while let Some(key) = json.next_field()? {
            match key.as_ref() {
                "keywords" if json.next_is_object() => read_keywords(json, &mut keywords)?,
                "absent" => read_absent(json, &mut absent)?,
                "geo" if json.next_is_object() => geo_bounds::read(json, &mut geo)?,
                _ => json.skip_value()?,
            }
        }
        Ok(Self::new(keywords, absent).with_geo(geo))
    }
}

fn read_keywords(json: &mut Reader<'_>, out: &mut Vec<KeywordBound>) -> Result<(), FormatError> {
    json.start_object("keywords must be an object")?;
    while let Some(name) = json.next_field()? {
        if !json.next_is_object() {
            json.skip_value()?;
            continue;
        }
        json.expect_token()?;
        let (mut min, mut max) = (None, None);
        while let Some(key) = json.next_field()? {
            let token = json.expect_token()?;
            match (key.as_ref(), token) {
                ("min", Token::Str(text)) => min = Some(text.into_owned()),
                ("max", Token::Str(text)) => max = Some(text.into_owned()),
                (_, first) => json.skip_after(&first)?,
            }
        }
        if let (Some(min), Some(max)) = (min, max)
            && out.len() < MAX_FIELD_BOUNDS_BYTES
        {
            // ALLOC: one name a bound, at most MAX_FIELD_BOUNDS_BYTES entries.
            out.push(KeywordBound {
                name: name.into_owned(),
                min,
                max,
            });
        }
    }
    Ok(())
}

fn read_absent(json: &mut Reader<'_>, out: &mut Vec<String>) -> Result<(), FormatError> {
    let first = json.expect_token()?;
    if first != Token::StartArray {
        return json.skip_after(&first);
    }
    loop {
        match json.expect_token()? {
            Token::EndArray => return Ok(()),
            Token::Str(name) if out.len() < MAX_FIELD_BOUNDS_BYTES => {
                // ALLOC: one name an absent field, at most MAX_FIELD_BOUNDS_BYTES.
                out.push(name.into_owned());
            }
            other => json.skip_after(&other)?,
        }
    }
}

/// The bytes `text` takes as a JSON string.
fn json_len(text: &str) -> usize {
    // ALLOC: one scratch string at publish.
    let mut scratch = Vec::with_capacity(text.len().saturating_add(2));
    push_string(&mut scratch, text);
    scratch.len()
}
