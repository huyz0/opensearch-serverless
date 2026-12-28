//! A field sort's options beyond `order` and `nested`, as `FieldSortBuilder.PARSER`
//! (server/src/main/java/org/opensearch/search/sort/FieldSortBuilder.java) reads
//! them at OpenSearch 3.10.0: `missing`, `mode`, `unmapped_type` and
//! `numeric_type`.

use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};

/// `SortOrder.fromString`.
pub(crate) fn order(text: &str) -> Result<bool, DslError> {
    match text.to_ascii_uppercase().as_str() {
        "ASC" => Ok(true),
        "DESC" => Ok(false),
        other => Err(DslError::illegal(
            // ALLOC: error path; one message.
            format!("No enum constant org.opensearch.search.sort.SortOrder.{other}"),
        )),
    }
}

/// `missing`: where a document without a value sorts, or the value it sorts as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Missing {
    /// `_first`.
    First,
    /// `_last`, the default.
    Last,
    /// A number, as written.
    Number(String),
    /// A string or a boolean, as its text.
    Text(String),
}

/// `SortMode`: which of a document's values it sorts by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortMode {
    /// `min`.
    Min,
    /// `max`.
    Max,
    /// `sum`.
    Sum,
    /// `avg`.
    Avg,
    /// `median`.
    Median,
}

impl SortMode {
    /// `SortMode.fromString`: any case.
    fn named(text: &str) -> Result<Self, DslError> {
        Ok(match text.to_ascii_lowercase().as_str() {
            "min" => SortMode::Min,
            "max" => SortMode::Max,
            "sum" => SortMode::Sum,
            "avg" => SortMode::Avg,
            "median" => SortMode::Median,
            // ALLOC: error path; one message.
            _ => return Err(DslError::illegal(format!("Unknown SortMode [{text}]"))),
        })
    }

    /// Whether only a numeric field takes it.
    pub fn numeric_only(self) -> bool {
        matches!(self, SortMode::Sum | SortMode::Avg | SortMode::Median)
    }
}

/// `numeric_type`: the type a numeric field's values are sorted as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumericType {
    /// `long`.
    Long,
    /// `double`.
    Double,
    /// `date`.
    Date,
    /// `date_nanos`.
    DateNanos,
}

impl NumericType {
    /// `setNumericType`: any case.
    fn named(text: &str) -> Result<Self, DslError> {
        // ALLOC: one type name a sort key.
        let lower = text.to_lowercase();
        Ok(match lower.as_str() {
            "long" => NumericType::Long,
            "double" => NumericType::Double,
            "date" => NumericType::Date,
            "date_nanos" => NumericType::DateNanos,
            _ => {
                // ALLOC: error path; one message.
                return Err(DslError::illegal(format!(
                    "invalid value for [numeric_type], must be [long, double, date, date_nanos], got {lower}"
                )));
            }
        })
    }

    /// The name it was given by.
    pub fn name(self) -> &'static str {
        match self {
            NumericType::Long => "long",
            NumericType::Double => "double",
            NumericType::Date => "date",
            NumericType::DateNanos => "date_nanos",
        }
    }
}

/// The options of one field sort; each `None` when the body names none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FieldSortOptions {
    /// `missing`.
    pub missing: Option<Missing>,
    /// `mode`.
    pub mode: Option<SortMode>,
    /// `unmapped_type`.
    pub unmapped_type: Option<String>,
    /// `numeric_type`.
    pub numeric_type: Option<NumericType>,
}

impl FieldSortOptions {
    /// Whether every option is at its default: a missing value last and
    /// nothing else named.
    pub fn is_default(&self) -> bool {
        matches!(self.missing, None | Some(Missing::Last))
            && self.mode.is_none()
            && self.unmapped_type.is_none()
            && self.numeric_type.is_none()
    }

    /// Reads the option `name`, if it is one of these, with the parser on
    /// its value; `false` for another name.
    pub(crate) fn read(&mut self, p: &Parser<'_>, name: &str) -> Result<bool, DslError> {
        // `ObjectParser.parseValue`: a setter's exception is wrapped.
        let wrapped = |e: DslError| {
            DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!("[field_sort] failed to parse field [{name}]"),
                Some(e),
            )
        };
        match name {
            "missing" => self.missing = Some(missing(p)?),
            "mode" => self.mode = Some(SortMode::named(string(p, name)?).map_err(wrapped)?),
            // ALLOC: one type name a sort key.
            "unmapped_type" => self.unmapped_type = Some(string(p, name)?.to_owned()),
            "numeric_type" => {
                self.numeric_type = Some(NumericType::named(string(p, name)?).map_err(wrapped)?);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// The value of a `declareString` field: a string alone (`ValueType.STRING`).
fn string<'r>(p: &Parser<'r>, name: &str) -> Result<&'r str, DslError> {
    match p.current_token() {
        Some(Kind::String) => Ok(p.text()),
        other => Err(unsupported_value(p, name, other)),
    }
}

/// `declareField(..., objectText, ValueType.VALUE)`.
fn missing(p: &Parser<'_>) -> Result<Missing, DslError> {
    Ok(match p.current_token() {
        Some(Kind::String) => match p.text() {
            "_first" => Missing::First,
            "_last" => Missing::Last,
            // ALLOC: one value a sort key.
            other => Missing::Text(other.to_owned()),
        },
        // ALLOC: one value a sort key.
        Some(Kind::Number) => Missing::Number(p.text().to_owned()),
        // ALLOC: one value a sort key.
        Some(Kind::Bool) => Missing::Text(p.text().to_owned()),
        // `null` is a value `ValueType.VALUE` takes; `objectText` gives none,
        // and the builder keeps none: the default.
        Some(Kind::Null) => Missing::Last,
        other => return Err(unsupported_value(p, "missing", other)),
    })
}

/// `ObjectParser`'s refusal of a value of the wrong kind.
fn unsupported_value(p: &Parser<'_>, name: &str, kind: Option<Kind>) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!(
            "[field_sort] {name} doesn't support values of type: {}",
            kind.map_or("null", Kind::name)
        ),
        None,
    )
}
