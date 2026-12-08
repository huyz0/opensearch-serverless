//! `span(field, n)` in a PPL `by` clause: a numeric field cut into buckets `n` wide.

use crate::Error;
use crate::lexer::Kind;
use crate::parser::Parser;

/// The field and width of a group name written `span(field,n)`, when it is one.
pub(crate) fn parse(group: &str) -> Option<(&str, i64)> {
    let inner = group.strip_prefix("span(")?.strip_suffix(')')?;
    let (field, width) = inner.rsplit_once(',')?;
    Some((field, width.parse().ok()?))
}

impl Parser {
    /// `span(field, n)` when the next tokens are one, as its group name.
    pub(crate) fn ppl_span(&mut self) -> Result<Option<String>, Error> {
        if !matches!(self.peek(), Some(Kind::Word(w)) if w.eq_ignore_ascii_case("span")) {
            return Ok(None);
        }
        let at = self.at;
        self.bump();
        if !self.eat_sym("(") {
            self.at = at;
            return Ok(None);
        }
        let field = self.path()?;
        self.expect_sym(",")?;
        let Some(Kind::Int(n)) = self.peek().cloned() else {
            return Err(Error::unsupported(
                "span takes a whole number width; a time unit is not supported yet",
            ));
        };
        self.bump();
        self.expect_sym(")")?;
        if n <= 0 {
            return Err(Error::semantic("span needs a width above zero"));
        }
        // ALLOC: one name, bounded by the identifier limit.
        Ok(Some(format!("span({field},{n})")))
    }
}
