//! A refusal, in the shape of the plugin's error body.

use serde_json::{Value, json};

/// Why a statement or a result was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    status: u16,
    kind: &'static str,
    reason: std::borrow::Cow<'static, str>,
    details: String,
}

impl Error {
    /// A statement that does not parse: `offending` is the token and `pos` its byte position.
    #[must_use]
    pub fn syntax(offending: &str, pos: usize) -> Self {
        let (kind, details) = if offending == "<EOF>" {
            ("EOFParserException", "EOF".to_owned())
        } else {
            // ALLOC: one message, bounded by the identifier and token limits.
            let end = pos.saturating_add(offending.len());
            (
                "ParserException",
                format!("ERROR. token : {}, pos : {end}", offending.to_uppercase()),
            )
        };
        Self {
            status: 400,
            kind,
            reason: "Invalid SQL query".into(),
            details,
        }
    }

    /// A function the plugin's grammar has no rule for, which it names with the whole statement.
    #[must_use]
    pub fn illegal_expression(sql: &str) -> Self {
        Self {
            status: 400,
            kind: "ParserException",
            reason: "Invalid SQL query".into(),
            // ALLOC: the statement again, bounded by the statement byte limit.
            details: format!("Illegal SQL expression : {sql}"),
        }
    }

    /// A `format` the plugin has no executor for.
    #[must_use]
    pub fn unknown_format(format: &str) -> Self {
        Self {
            status: 400,
            kind: "IllegalArgumentException",
            reason: "Invalid SQL query".into(),
            // ALLOC: the format name, bounded by the request line.
            details: format!("Failed to create executor due to unknown response format: {format}"),
        }
    }

    /// A comparison of two types the plugin has no function for.
    #[must_use]
    pub fn type_mismatch(func: &str, left: &str, right: &str) -> Self {
        const SIGNATURES: &str = "[BYTE,BYTE],[SHORT,SHORT],[INTEGER,INTEGER],[LONG,LONG],[FLOAT,FLOAT],[DOUBLE,DOUBLE],[STRING,STRING],[BOOLEAN,BOOLEAN],[DATE,DATE],[TIME,TIME],[TIMESTAMP,TIMESTAMP],[INTERVAL,INTERVAL],[IP,IP],[GEO_POINT,GEO_POINT],[BINARY,BINARY],[STRUCT,STRUCT],[ARRAY,ARRAY]";
        Self {
            status: 400,
            kind: "ExpressionEvaluationException",
            reason: "Invalid SQL query".into(),
            // ALLOC: one message, bounded by the type names.
            details: format!("{func} function expected {{{SIGNATURES}}}, but got [{left},{right}]"),
        }
    }

    /// Whether this is a parse error (not a refusal of a construct that parsed).
    pub(crate) fn is_syntax(&self) -> bool {
        matches!(self.kind, "ParserException" | "EOFParserException")
    }

    /// A PPL parse error at `start..end` of `src`, in the plugin's text.
    #[must_use]
    pub(crate) fn ppl_syntax(src: &str, start: usize, end: usize, extra: &str) -> Self {
        let start = start.min(src.len());
        let end = end.clamp(start, src.len());
        let mut from = start.saturating_sub(20);
        while !src.is_char_boundary(from) {
            from = from.saturating_add(1);
        }
        let token = if start >= src.len() {
            "<EOF>"
        } else {
            &src[start..end]
        };
        let dots = if from > 0 { "..." } else { "" };
        Self {
            status: 400,
            kind: "SyntaxCheckException",
            reason: "Invalid Query".into(),
            // ALLOC: one message, bounded by the token and the 20 byte window.
            details: format!(
                "[{token}] is not a valid term at this part of the query: '{dots}{}' <-- HERE. {extra}",
                &src[from..end]
            ),
        }
    }

    /// The same refusal in PPL's words: an unknown field is an illegal argument.
    #[must_use]
    pub(crate) fn into_ppl(mut self) -> Self {
        const PREFIX: &str = "can't resolve Symbol(namespace=FIELD_NAME, name=";
        if let Some(rest) = self.details.strip_prefix(PREFIX) {
            let name = rest.split(')').next().unwrap_or("");
            // ALLOC: one message, bounded by the identifier limit.
            self.details = format!("Field [{name}] not found.");
            self.reason = self.details.clone().into();
            self.kind = "IllegalArgumentException";
        } else if self.reason == "Invalid SQL query" {
            self.reason = "Invalid Query".into();
        }
        self
    }

    /// An empty statement.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            status: 400,
            kind: "IllegalArgumentException",
            reason: "Invalid SQL query".into(),
            details: "Query is empty".to_owned(),
        }
    }

    /// A `parameters` entry the plugin cannot read.
    #[must_use]
    pub fn bad_payload() -> Self {
        Self {
            status: 400,
            kind: "IllegalArgumentException",
            reason: "Invalid SQL query".into(),
            details: "Failed to parse request payload".to_owned(),
        }
    }

    /// A `parameters` entry of a type the plugin has no binding for.
    #[must_use]
    pub fn parameter_type(name: &str) -> Self {
        Self {
            status: 400,
            kind: "IllegalArgumentException",
            reason: "Invalid SQL query".into(),
            // ALLOC: one message, bounded by the request body.
            details: format!("Unsupported parameter type {name}"),
        }
    }

    /// More `?` placeholders than `parameters` entries (the plugin answers this as a 500).
    #[must_use]
    pub fn placeholders(given: usize) -> Self {
        Self {
            status: 500,
            kind: "IllegalStateException",
            reason: "There was internal problem at backend".into(),
            // ALLOC: one message of fixed size.
            details: format!(
                "Placeholder count is greater than parameter number {given} . Cannot convert PreparedStatement to sql query"
            ),
        }
    }

    /// A statement that is not a `SELECT`, `SHOW` or `DESCRIBE`.
    #[must_use]
    pub fn not_a_query(sql: &str) -> Self {
        Self {
            status: 400,
            kind: "SQLFeatureNotSupportedException",
            reason: "Invalid SQL query".into(),
            // ALLOC: the statement again, bounded by the statement byte limit.
            details: format!("Query must start with SELECT, DELETE, SHOW or DESCRIBE: {sql}"),
        }
    }

    /// A statement bound that was passed (bytes, tokens, depth, identifier length).
    #[must_use]
    pub fn bound(what: &str, limit: usize) -> Self {
        Self {
            status: 400,
            kind: "SyntaxCheckException",
            reason: "Invalid SQL query".into(),
            // ALLOC: one message of fixed size.
            details: format!("The statement is past its bound: {what} (at most {limit})"),
        }
    }

    /// A construct the planner cannot push into a search body.
    #[must_use]
    pub fn unsupported(details: impl Into<String>) -> Self {
        Self {
            status: 400,
            kind: "UnsupportedOperationException",
            reason: "Invalid SQL query".into(),
            details: details.into(),
        }
    }

    /// A name or type the statement uses that the mapping does not have.
    #[must_use]
    pub fn semantic(details: impl Into<String>) -> Self {
        Self {
            status: 400,
            kind: "SemanticCheckException",
            reason: "Invalid SQL query".into(),
            details: details.into(),
        }
    }

    /// A result that does not fit its byte bound.
    #[must_use]
    pub fn too_large(limit: usize) -> Self {
        Self {
            status: 429,
            kind: "CircuitBreakingException",
            reason: "Result too large".into(),
            // ALLOC: one message of fixed size.
            details: format!(
                "The result is past its bound of {limit} bytes; add a LIMIT or a filter"
            ),
        }
    }

    /// The HTTP status.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The text that says what was refused.
    #[must_use]
    pub fn details(&self) -> &str {
        &self.details
    }

    /// The plugin's JSON error body.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({"error": {"reason": self.reason, "details": self.details, "type": self.kind}, "status": self.status})
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind, self.details)
    }
}

impl std::error::Error for Error {}
