//! The values a request binds to the `?` placeholders of a SQL statement.

use serde_json::Value;

use crate::error::Error;

/// One bound value, typed as the request's `parameters` entry types it.
#[derive(Debug, Clone, PartialEq)]
pub enum Bound {
    /// `byte`, `short`, `integer` or `long`.
    Int(i64),
    /// `float` or `double`.
    Float(f64),
    /// `string`.
    Str(String),
    /// `boolean`.
    Bool(bool),
}

impl Bound {
    /// One entry of a request's `parameters` array: `{"type": ..., "value": ...}`.
    ///
    /// # Errors
    ///
    /// An entry without a type or a value, a type the plugin has no binding for, or a value that is not of its type.
    pub fn from_json(entry: &Value) -> Result<Self, Error> {
        let (Some(kind), Some(value)) = (
            entry.get("type").and_then(Value::as_str),
            entry.get("value"),
        ) else {
            return Err(Error::bad_payload());
        };
        let bad = || Error::bad_payload();
        match kind.to_ascii_lowercase().as_str() {
            "byte" | "short" | "integer" | "long" => match value {
                Value::Number(n) => n.as_i64().map(Self::Int),
                Value::String(s) => s.trim().parse().ok().map(Self::Int),
                _ => None,
            }
            .ok_or_else(bad),
            "float" | "double" => match value {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse().ok(),
                _ => None,
            }
            .filter(|f| f.is_finite())
            .map(Self::Float)
            .ok_or_else(bad),
            "string" => value
                .as_str()
                .map(|s| Self::Str(s.to_owned()))
                .ok_or_else(bad),
            "boolean" => match value {
                Value::Bool(b) => Some(*b),
                Value::String(s) => s.parse().ok(),
                _ => None,
            }
            .map(Self::Bool)
            .ok_or_else(bad),
            other => Err(Error::parameter_type(other)),
        }
    }
}
