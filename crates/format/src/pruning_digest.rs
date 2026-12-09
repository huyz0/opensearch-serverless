//! What a published commit's point fields range over: per field, the
//! smallest and largest value any document holds, written into the commit
//! manifest so a search can tell, from the register it reads anyway, that a
//! query cannot match anything in the shard.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/store/PruningDigest.java`
//! (`toXContent`, `parse`, `FieldRange`, `union`). The JSON is the Java's:
//! an object of field name to `{"type", "min", "max", "format", "locale"}`,
//! the last two for a date only. Integral types hold integers; `double` and
//! `float` hold numbers. As in the Java, unknown keys are skipped and a field
//! without a type, a minimum or a maximum is dropped; unlike it, a field of a
//! type no shell node digests, or whose bound does not fit its type, is
//! dropped too, so it is judged as "maybe".
//!
//! A digest is only ever as wide as its commit or wider: a field missing
//! from it is a field no query is judged on.

use crate::error::{FormatError, corrupt};
use crate::field_blooms::FieldBlooms;
use crate::field_bounds::FieldBounds;
use crate::json::{Reader, Token};
use crate::json_write::push_string;

const WHAT: &str = "pruning digest";

/// The most fields one digest holds; past it the rest are dropped, which
/// only makes the digest judge fewer fields.
pub const MAX_DIGEST_FIELDS: usize = 4_096;

/// A digested field's mapping type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestType {
    /// `long`: 8-byte `LongPoint`s.
    Long,
    /// `integer`: 4-byte `IntPoint`s.
    Integer,
    /// `short`: 4-byte `IntPoint`s.
    Short,
    /// `byte`: 4-byte `IntPoint`s.
    Byte,
    /// `double`: 8-byte `DoublePoint`s.
    Double,
    /// `float`: 4-byte `FloatPoint`s.
    Float,
    /// `date`: epoch milliseconds in 8-byte `LongPoint`s.
    Date,
    /// `date_nanos`: epoch nanoseconds in 8-byte `LongPoint`s.
    DateNanos,
}

impl DigestType {
    /// The type for a mapping type's name; none for a type not digested.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "long" => Self::Long,
            "integer" => Self::Integer,
            "short" => Self::Short,
            "byte" => Self::Byte,
            "double" => Self::Double,
            "float" => Self::Float,
            "date" => Self::Date,
            "date_nanos" => Self::DateNanos,
            _ => return None,
        })
    }

    /// The mapping type's name, as the Java writes it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Long => "long",
            Self::Integer => "integer",
            Self::Short => "short",
            Self::Byte => "byte",
            Self::Double => "double",
            Self::Float => "float",
            Self::Date => "date",
            Self::DateNanos => "date_nanos",
        }
    }

    /// Whether its bounds are floating-point numbers.
    #[must_use]
    pub fn is_floating(self) -> bool {
        matches!(self, Self::Double | Self::Float)
    }

    /// Whether it is a date type.
    #[must_use]
    pub fn is_date(self) -> bool {
        matches!(self, Self::Date | Self::DateNanos)
    }
}

/// A digested bound: an integer for an integral or date type, the bits of a
/// finite `f64` for a floating one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestBound {
    /// An integral or date value.
    Int(i64),
    /// A floating value, as `f64::to_bits`; always finite.
    Float(u64),
}

impl DigestBound {
    /// A floating bound; none for a value that is not finite.
    #[must_use]
    pub fn float(value: f64) -> Option<Self> {
        value.is_finite().then(|| Self::Float(value.to_bits()))
    }

    /// The value as an `f64`, for a floating bound.
    #[must_use]
    pub fn as_f64(self) -> Option<f64> {
        match self {
            Self::Float(bits) => Some(f64::from_bits(bits)),
            Self::Int(_) => None,
        }
    }

    /// The value as an `i64`, for an integral bound.
    #[must_use]
    pub fn as_i64(self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(value),
            Self::Float(_) => None,
        }
    }
}

/// One field's bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestField {
    /// The field's full name.
    pub name: String,
    /// Its mapping type.
    pub ty: DigestType,
    /// The smallest value any document holds.
    pub min: DigestBound,
    /// The largest.
    pub max: DigestBound,
    /// For a date, the mapping's format; none otherwise.
    pub format: Option<String>,
    /// For a date, the mapping's locale tag; none otherwise.
    pub locale: Option<String>,
}

/// A commit's pruning digest, its fields in name order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruningDigest {
    fields: Vec<DigestField>,
    bounds: FieldBounds,
    blooms: FieldBlooms,
}

impl PruningDigest {
    /// A digest of `fields`: sorted by name, the first of a name kept, at
    /// most [`MAX_DIGEST_FIELDS`], a field whose bounds do not fit its type or
    /// are out of order dropped.
    #[must_use]
    pub fn new(mut fields: Vec<DigestField>) -> Self {
        fields.retain(fits);
        fields.sort_by(|a, b| a.name.cmp(&b.name));
        fields.dedup_by(|b, a| a.name == b.name);
        fields.truncate(MAX_DIGEST_FIELDS);
        Self {
            fields,
            bounds: FieldBounds::default(),
            blooms: FieldBlooms::default(),
        }
    }

    /// This digest with `bounds`: its keyword bounds and absent fields.
    #[must_use]
    pub fn with_bounds(mut self, bounds: FieldBounds) -> Self {
        self.bounds = bounds;
        self
    }

    /// This digest with `blooms`: its low-cardinality fields' term filters.
    #[must_use]
    pub fn with_blooms(mut self, blooms: FieldBlooms) -> Self {
        self.blooms = blooms;
        self
    }

    /// The commit's term filters.
    #[must_use]
    pub fn blooms(&self) -> &FieldBlooms {
        &self.blooms
    }

    /// The commit's keyword bounds and absent fields.
    #[must_use]
    pub fn bounds(&self) -> &FieldBounds {
        &self.bounds
    }

    /// Every field, in name order.
    #[must_use]
    pub fn fields(&self) -> &[DigestField] {
        &self.fields
    }

    /// The field named `name`, if digested.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&DigestField> {
        self.fields
            .binary_search_by(|f| f.name.as_str().cmp(name))
            .ok()
            .and_then(|at| self.fields.get(at))
    }

    /// Whether it digests no field and holds no bounds.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.bounds.is_empty() && self.blooms.is_empty()
    }

    /// Whether it digests no numeric or date field (the Java's `digest`).
    #[must_use]
    pub fn has_no_fields(&self) -> bool {
        self.fields.is_empty()
    }

    /// A digest covering everything either covers: only the fields both
    /// digest with the same type, format and locale, each over the union of
    /// the two ranges, as the Java's `union`.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let fields = self
            .fields
            .iter()
            .filter_map(|mine| {
                let theirs = other.field(&mine.name)?;
                if theirs.ty != mine.ty
                    || theirs.format != mine.format
                    || theirs.locale != mine.locale
                {
                    return None;
                }
                let (min, max) = match (mine.min, mine.max, theirs.min, theirs.max) {
                    (
                        DigestBound::Int(a),
                        DigestBound::Int(b),
                        DigestBound::Int(c),
                        DigestBound::Int(d),
                    ) => (DigestBound::Int(a.min(c)), DigestBound::Int(b.max(d))),
                    (
                        DigestBound::Float(a),
                        DigestBound::Float(b),
                        DigestBound::Float(c),
                        DigestBound::Float(d),
                    ) => (
                        DigestBound::Float(lower_float(a, c)),
                        DigestBound::Float(upper_float(b, d)),
                    ),
                    _ => return None,
                };
                Some(DigestField {
                    min,
                    max,
                    ..mine.clone()
                })
            })
            // ALLOC: one entry a field both digest, at most MAX_DIGEST_FIELDS.
            .collect();
        Self {
            fields,
            bounds: self.bounds.union(&other.bounds),
            // A union of two commits' filters is not kept: no entry is "maybe".
            blooms: FieldBlooms::default(),
        }
    }

    /// Appends the digest's JSON object, in the Java's shape.
    pub fn write_json(&self, out: &mut Vec<u8>) {
        out.push(b'{');
        for (i, field) in self.fields.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            push_string(out, &field.name);
            out.extend_from_slice(b":{\"type\":");
            push_string(out, field.ty.name());
            out.extend_from_slice(b",\"min\":");
            push_bound(out, field.min);
            out.extend_from_slice(b",\"max\":");
            push_bound(out, field.max);
            if let Some(format) = &field.format {
                out.extend_from_slice(b",\"format\":");
                push_string(out, format);
            }
            if let Some(locale) = &field.locale {
                out.extend_from_slice(b",\"locale\":");
                push_string(out, locale);
            }
            out.push(b'}');
        }
        out.push(b'}');
    }

    /// Reads a digest, `json` positioned before its opening brace.
    pub(crate) fn read(json: &mut Reader<'_>) -> Result<Self, FormatError> {
        if json.expect_token()? != Token::StartObject {
            return Err(corrupt(WHAT, "expected an object"));
        }
        // ALLOC: one entry a digested field, at most MAX_DIGEST_FIELDS kept.
        let mut fields = Vec::new();
        while let Some(name) = json.next_field()? {
            if !json.next_is_object() {
                json.skip_value()?;
                continue;
            }
            let field = read_field(json, &name)?;
            if let Some(field) = field
                && fields.len() < MAX_DIGEST_FIELDS
            {
                fields.push(field);
            }
        }
        Ok(Self::new(fields))
    }
}

fn read_field(json: &mut Reader<'_>, name: &str) -> Result<Option<DigestField>, FormatError> {
    json.expect_token()?;
    let mut ty = None;
    let mut min = None;
    let mut max = None;
    let mut format = None;
    let mut locale = None;
    while let Some(key) = json.next_field()? {
        let token = json.expect_token()?;
        match (key.as_ref(), token) {
            ("type", Token::Str(text)) => ty = Some(text.into_owned()),
            ("min" | "max", Token::Int(n)) => {
                let slot = if key == "min" { &mut min } else { &mut max };
                *slot = Some(RawOwned::Int(n));
            }
            ("min" | "max", Token::OtherNumber) => {
                let slot = if key == "min" { &mut min } else { &mut max };
                // ALLOC: one number's text a floating bound.
                *slot = Some(RawOwned::Other(json.number_text().to_owned()));
            }
            ("format", Token::Str(text)) => format = Some(text.into_owned()),
            ("locale", Token::Str(text)) => locale = Some(text.into_owned()),
            (_, first) => json.skip_after(&first)?,
        }
    }
    let (Some(ty), Some(min), Some(max)) = (ty, min, max) else {
        return Ok(None);
    };
    let Some(ty) = DigestType::from_name(&ty) else {
        return Ok(None);
    };
    let (Some(min), Some(max)) = (bound(ty, &min), bound(ty, &max)) else {
        return Ok(None);
    };
    Ok(Some(DigestField {
        // ALLOC: one name a digested field.
        name: name.to_owned(),
        ty,
        min,
        max,
        format,
        locale,
    }))
}

/// A bound as read, before its type is known.
enum RawOwned {
    Int(i64),
    Other(String),
}

/// A bound read for `ty`: an integer for an integral type, any finite
/// number for a floating one.
fn bound(ty: DigestType, raw: &RawOwned) -> Option<DigestBound> {
    match (ty.is_floating(), raw) {
        (false, RawOwned::Int(n)) => Some(DigestBound::Int(*n)),
        (false, RawOwned::Other(_)) => None,
        // The Java holds a floating bound as a double; an integer is one.
        // Exactly, or not at all: a rounded bound could be narrower than the
        // value it stands for.
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        (true, RawOwned::Int(n)) if (*n as f64) as i64 == *n && n.unsigned_abs() <= 1 << 53 => {
            DigestBound::float(*n as f64)
        }
        (true, RawOwned::Int(_)) => None,
        (true, RawOwned::Other(text)) => text.parse::<f64>().ok().and_then(DigestBound::float),
    }
}

/// Whether a field's bounds are of its type's kind, within its type's
/// range, and in order.
fn fits(field: &DigestField) -> bool {
    match (field.min, field.max) {
        (DigestBound::Int(min), DigestBound::Int(max)) if !field.ty.is_floating() => {
            let (lo, hi) = match field.ty {
                DigestType::Integer => (i64::from(i32::MIN), i64::from(i32::MAX)),
                DigestType::Short => (i64::from(i16::MIN), i64::from(i16::MAX)),
                DigestType::Byte => (i64::from(i8::MIN), i64::from(i8::MAX)),
                _ => (i64::MIN, i64::MAX),
            };
            lo <= min && min <= max && max <= hi
        }
        (DigestBound::Float(min), DigestBound::Float(max)) if field.ty.is_floating() => {
            f64::from_bits(min) <= f64::from_bits(max)
        }
        _ => false,
    }
}

/// The lower of two floating bounds (as `f64::to_bits`), `-0.0` below
/// `+0.0`, so a union is never narrower than either side.
#[must_use]
pub fn lower_float(a: u64, b: u64) -> u64 {
    if f64::from_bits(a).total_cmp(&f64::from_bits(b)).is_le() {
        a
    } else {
        b
    }
}

/// The higher of two floating bounds, `+0.0` above `-0.0`.
#[must_use]
pub fn upper_float(a: u64, b: u64) -> u64 {
    if f64::from_bits(a).total_cmp(&f64::from_bits(b)).is_ge() {
        a
    } else {
        b
    }
}

fn push_bound(out: &mut Vec<u8>, bound: DigestBound) {
    use std::io::Write;
    // Writing to a vector cannot fail.
    let _ = match bound {
        DigestBound::Int(n) => write!(out, "{n}"),
        // `{:?}` keeps a fraction or an exponent, so the Java reads a double.
        DigestBound::Float(bits) => write!(out, "{:?}", f64::from_bits(bits)),
    };
}
