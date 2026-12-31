//! The leaf field types this port merges, by content type. Any other type
//! is refused by name: the update came from a node that knows it, so a
//! Java "No handler" message would be wrong for that cluster.

mod basic;
pub(crate) mod date;
mod keyword;
mod number;
mod text;

use crate::error::{Failure, Result};
use crate::field::TypeDef;

/// The type `name`'s builder.
///
/// # Errors
///
/// A refusal naming a type this port does not merge.
pub(crate) fn leaf(name: &str) -> Result<&'static TypeDef> {
    Ok(match name {
        "text" => &text::TEXT,
        "keyword" => &keyword::KEYWORD,
        "boolean" => &basic::BOOLEAN,
        "binary" => &basic::BINARY,
        "ip" => &basic::IP,
        "date" => &date::DATE,
        "date_nanos" => &date::DATE_NANOS,
        "long" => &number::LONG,
        "integer" => &number::INTEGER,
        "short" => &number::SHORT,
        "byte" => &number::BYTE,
        "double" => &number::DOUBLE,
        "float" => &number::FLOAT,
        "half_float" => &number::HALF_FLOAT,
        "unsigned_long" => &number::UNSIGNED_LONG,
        _ => {
            return Err(Failure::unsupported(format_args!(
                "a field of type [{name}]"
            )));
        }
    })
}

/// No fields beside the field itself.
pub(crate) fn none(_: &[crate::param::Val]) -> &'static [&'static str] {
    &[]
}
