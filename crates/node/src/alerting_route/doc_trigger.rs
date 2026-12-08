//! The condition of a document-level trigger: `query[tag=t]`,
//! `query[name=n]` or `query[id=i]` is the documents matched by a query
//! with that tag, name or id; `&&` keeps the documents on both sides, `||`
//! joins them, `!` takes the matched documents the operand lacks, and
//! parentheses group, `&&` binding tighter than `||`. Whitespace around a
//! token is not significant, a value is the text as written (quotes
//! included), and text after a complete expression is ignored, as the
//! plugin's reader does.

use serde_json::Value;

use super::execute_docs::Found;

/// The documents of `docs` (by position, in the order the plugin lists
/// them) that `source` selects, or the text the plugin answers with.
pub(super) fn evaluate(
    source: &str,
    queries: &[Value],
    docs: &[Found],
) -> Result<Vec<usize>, String> {
    let mut parser = Parser {
        text: source.as_bytes(),
        at: 0,
        queries,
        docs,
        depth: 0,
    };
    parser.skip();
    match parser.or() {
        Ok(selected) => Ok(selected),
        Err(Failure::Unmatched) => Err("No matching right parenthesis.".to_owned()),
        Err(Failure::Other) => Err(format!(
            "Error while processing the trigger expression '{source}'"
        )),
    }
}

enum Failure {
    Unmatched,
    Other,
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    queries: &'a [Value],
    docs: &'a [Found],
    depth: usize,
}

/// How deeply `!` and parentheses may nest before the condition is refused.
const MAX_DEPTH: usize = 64;

type Selected = Result<Vec<usize>, Failure>;

impl Parser<'_> {
    fn skip(&mut self) {
        while self.text.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at = self.at.saturating_add(1);
        }
    }

    fn eat(&mut self, token: &str) -> bool {
        let rest = self.text.get(self.at..).unwrap_or_default();
        let hit = rest.starts_with(token.as_bytes());
        if hit {
            self.at = self.at.saturating_add(token.len());
            self.skip();
        }
        hit
    }

    fn mask(&self, picked: &[usize]) -> Vec<bool> {
        // ALLOC: one flag per candidate document, at most the document cap
        let mut flags = vec![false; self.docs.len()];
        for d in picked {
            if let Some(f) = flags.get_mut(*d) {
                *f = true;
            }
        }
        flags
    }

    fn or(&mut self) -> Selected {
        let mut out = self.and()?;
        let mut seen = self.mask(&out);
        while self.eat("||") {
            for d in self.and()? {
                if !seen.get(d).copied().unwrap_or(true) {
                    seen[d] = true;
                    out.push(d);
                }
            }
        }
        Ok(out)
    }

    fn and(&mut self) -> Selected {
        let mut out = self.unary()?;
        while self.eat("&&") {
            let right = self.unary()?;
            let keep = self.mask(&right);
            out.retain(|d| keep.get(*d).copied().unwrap_or(false));
        }
        Ok(out)
    }

    fn unary(&mut self) -> Selected {
        self.depth = self.depth.saturating_add(1);
        if self.depth > MAX_DEPTH {
            return Err(Failure::Other);
        }
        let out = self.unary_inner();
        self.depth = self.depth.saturating_sub(1);
        out
    }

    fn unary_inner(&mut self) -> Selected {
        if self.eat("!") {
            let operand = self.unary()?;
            let lacking = self.mask(&operand);
            return Ok((0..self.docs.len())
                .filter(|d| !lacking.get(*d).copied().unwrap_or(false))
                .collect());
        }
        if self.eat("(") {
            let inner = self.or()?;
            return if self.eat(")") {
                Ok(inner)
            } else {
                Err(Failure::Unmatched)
            };
        }
        self.atom()
    }

    /// `query[field=value]`, the documents of the queries it names.
    fn atom(&mut self) -> Selected {
        if !self.eat("query[") {
            return Err(Failure::Other);
        }
        let rest = self.text.get(self.at..).unwrap_or_default();
        let close = rest.iter().position(|b| *b == b']').ok_or(Failure::Other)?;
        let inner = std::str::from_utf8(rest.get(..close).unwrap_or_default())
            .map_err(|_| Failure::Other)?;
        let (field, value) = inner.split_once('=').ok_or(Failure::Other)?;
        let (field, value) = (field.trim(), value.trim());
        self.at = self.at.saturating_add(close).saturating_add(1);
        self.skip();
        let named = |q: &Value| match field {
            "tag" => q["tags"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|t| t == value)),
            "name" => q["name"] == value,
            "id" => q["id"] == value,
            _ => false,
        };
        if !matches!(field, "tag" | "name" | "id") {
            return Err(Failure::Other);
        }
        let mut out = Vec::new();
        let mut seen = vec![false; self.docs.len()]; // ALLOC: one flag per document, at most the cap
        for (at, _) in self.queries.iter().enumerate().filter(|(_, q)| named(q)) {
            for (d, doc) in self.docs.iter().enumerate() {
                if doc.queries.contains(&at) && !seen[d] {
                    seen[d] = true;
                    out.push(d);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deep_nesting_is_refused_not_overflowed() {
        for open in ["(", "!"] {
            let source = open.repeat(10_000);
            let err = evaluate(&source, &[], &[]).unwrap_err();
            assert!(err.starts_with("Error while processing the trigger expression"));
        }
        let ok = format!("{}query[id=x]{}", "(".repeat(60), ")".repeat(60));
        assert_eq!(evaluate(&ok, &[], &[]), Ok(vec![]));
    }

    #[test]
    fn unknown_field_and_missing_parts_are_errors() {
        for bad in ["query[nope=x]", "query[tag=x", "query[tag]", "true"] {
            assert!(evaluate(bad, &[], &[]).is_err(), "{bad}");
        }
        assert_eq!(
            evaluate("(query[id=x]", &[], &[]),
            Err("No matching right parenthesis.".to_owned())
        );
    }
}
