//! Why a mapping update failed: the Java exception a cluster manager would
//! answer with, or this crate's refusal of what it does not port.

use std::fmt;

/// The Java exception class of a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `MapperParsingException`.
    MapperParsing,
    /// `IllegalArgumentException`.
    IllegalArgument,
    /// `MapperException`.
    Mapper,
    /// `OpenSearchParseException`.
    OpenSearchParse,
    /// `InvalidTypeNameException`.
    InvalidTypeName,
    /// `NumberFormatException`.
    NumberFormat,
    /// Not Java's: a mapping, type or parameter this port does not serve.
    /// The leader refuses it rather than publish a mapping Java might not
    /// have made.
    Unsupported,
}

impl Kind {
    /// The Java class's simple name; [`Kind::Unsupported`] as the
    /// `OpenSearchException` it is answered as.
    pub fn java_name(self) -> &'static str {
        match self {
            Self::MapperParsing => "MapperParsingException",
            Self::IllegalArgument => "IllegalArgumentException",
            Self::Mapper => "MapperException",
            Self::OpenSearchParse => "OpenSearchParseException",
            Self::InvalidTypeName => "InvalidTypeNameException",
            Self::NumberFormat => "NumberFormatException",
            Self::Unsupported => "OpenSearchException",
        }
    }

    /// The Java class's full name, as an answer over the wire names it.
    pub fn java_class(self) -> &'static str {
        match self {
            Self::MapperParsing => "org.opensearch.index.mapper.MapperParsingException",
            Self::IllegalArgument => "java.lang.IllegalArgumentException",
            Self::Mapper => "org.opensearch.index.mapper.MapperException",
            Self::OpenSearchParse => "org.opensearch.OpenSearchParseException",
            Self::InvalidTypeName => "org.opensearch.indices.InvalidTypeNameException",
            Self::NumberFormat => "java.lang.NumberFormatException",
            Self::Unsupported => "org.opensearch.OpenSearchException",
        }
    }
}

/// A failed parse, merge or validation, with Java's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The exception's class.
    pub kind: Kind,
    /// Its message.
    pub message: String,
    /// The exception it wraps, as Java's cause.
    pub cause: Option<Box<Failure>>,
}

/// What this module's functions return.
pub type Result<T> = std::result::Result<T, Failure>;

impl Failure {
    /// A failure of `kind` with `message`.
    pub fn new(kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            cause: None,
        }
    }

    /// `MapperParsingException(message)`.
    pub fn parsing(message: impl Into<String>) -> Self {
        Self::new(Kind::MapperParsing, message)
    }

    /// `IllegalArgumentException(message)`.
    pub fn illegal(message: impl Into<String>) -> Self {
        Self::new(Kind::IllegalArgument, message)
    }

    /// `MapperException(message)`.
    pub fn mapper(message: impl Into<String>) -> Self {
        Self::new(Kind::Mapper, message)
    }

    /// A refusal of `what`, which this port does not serve.
    pub fn unsupported(what: impl fmt::Display) -> Self {
        // ALLOC: error path; one message.
        Self::new(
            Kind::Unsupported,
            format!("the Rust cluster manager does not merge mappings with {what} yet"),
        )
    }

    /// This failure as the cause of a new one.
    pub fn wrapped(self, kind: Kind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            // ALLOC: error path; one cause.
            cause: Some(Box::new(self)),
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.java_name(), self.message)
    }
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_what_is_not_served() {
        let refused = Failure::unsupported("type [geo_point]");
        assert_eq!(refused.kind, Kind::Unsupported);
        assert_eq!(
            refused.to_string(),
            "OpenSearchException: the Rust cluster manager does not merge mappings with type [geo_point] yet"
        );
        let wrapped = Failure::illegal("inner").wrapped(Kind::MapperParsing, "outer");
        assert_eq!(
            wrapped.cause.as_deref().map(|c| c.kind),
            Some(Kind::IllegalArgument)
        );
    }

    #[test]
    fn every_kind_names_its_java_class() {
        let names: Vec<_> = [
            Kind::MapperParsing,
            Kind::IllegalArgument,
            Kind::Mapper,
            Kind::OpenSearchParse,
            Kind::InvalidTypeName,
            Kind::NumberFormat,
            Kind::Unsupported,
        ]
        .iter()
        .map(|k| (k.java_name(), k.java_class()))
        .collect();
        assert_eq!(names.len(), 7);
        for (simple, full) in names {
            assert!(simple.ends_with("Exception"), "{simple}");
            assert!(full.ends_with(&format!(".{simple}")), "{full}");
        }
    }
}
