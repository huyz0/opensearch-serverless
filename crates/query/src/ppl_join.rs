//! Parsing the PPL `join` and `lookup` commands, and the `fields` and `head` that follow.

use crate::Error;
use crate::ast::{Join, Select, Side};
use crate::lexer::Kind;
use crate::parser::Parser;

/// The most key pairs a join may have.
const MAX_KEYS: usize = 4;

impl Parser {
    /// Takes the commands of a join: `join`, `lookup`, and only `fields` and `head` once one
    /// is there. Gives back `Ok(true)` when it took the command.
    pub(crate) fn ppl_join_command(&mut self, sel: &mut Select, cmd: &str) -> Result<bool, Error> {
        match (cmd, sel.join.is_some()) {
            ("join" | "lookup", false) => {
                // `stats`, a window command and `flatten` each leave a non-star item behind.
                if !sel.dedup.is_empty()
                    || !sel.fills.is_empty()
                    || sel
                        .items
                        .iter()
                        .any(|i| !matches!(i, crate::ast::Item::Star))
                {
                    return Err(Error::unsupported(
                        "a join after another command that shapes the rows is not supported yet",
                    ));
                }
                self.bump();
                sel.join = Some(Box::new(if cmd == "join" {
                    self.ppl_join_body()?
                } else {
                    self.ppl_lookup_body()?
                }));
                Ok(true)
            }
            ("fields", true) => {
                self.bump();
                if self.eat_sym("-") {
                    return Err(Error::unsupported("fields - after a join"));
                }
                self.eat_sym("+");
                let names = self.ppl_names()?;
                let join = sel
                    .join
                    .as_mut()
                    .ok_or_else(|| Error::unsupported("a join"))?;
                let al = join.aliases.clone();
                join.out = Some(
                    names
                        .into_iter()
                        .map(|n| match n.split_once('.') {
                            Some((a, f)) if a == al.0 => (Some(Side::Left), f.to_owned()),
                            Some((a, f)) if a == al.1 => (Some(Side::Right), f.to_owned()),
                            _ => (None, n),
                        })
                        .collect(),
                );
                Ok(true)
            }
            ("head", true) => {
                self.bump();
                let n = if matches!(self.peek(), Some(Kind::Int(_))) {
                    self.uint()?
                } else {
                    10
                };
                let from = if self.eat_word("from") {
                    self.uint()?
                } else {
                    0
                };
                if let Some(j) = sel.join.as_mut() {
                    j.after = Some((from, n));
                }
                Ok(true)
            }
            (_, true) => Err(Error::unsupported("only fields and head may follow a join")),
            _ => Ok(false),
        }
    }

    fn ppl_ident(&mut self) -> Result<String, Error> {
        match self.peek().cloned() {
            Some(Kind::Word(w) | Kind::Quoted(w)) => {
                self.bump();
                Ok(w)
            }
            _ => Err(self.ppl_error("Expecting a name")),
        }
    }

    /// `[type=inner|left] [left=<a>] [right=<b>] on <a.f = b.g> [and ...] <index>`
    fn ppl_join_body(&mut self) -> Result<Join, Error> {
        let (mut outer, mut la, mut ra) = (false, None, None);
        while !self.is_word("on") {
            let key = self.ppl_ident()?.to_ascii_lowercase();
            self.expect_sym("=")?;
            let value = self.ppl_ident()?;
            match key.as_str() {
                "type" if value.eq_ignore_ascii_case("inner") => {}
                "type" if value.eq_ignore_ascii_case("left") => outer = true,
                "type" => {
                    return Err(Error::unsupported("a join type other than inner and left"));
                }
                "left" => la = Some(value),
                "right" => ra = Some(value),
                _ => return Err(self.ppl_error("Expecting a join option")),
            }
        }
        self.bump();
        let (Some(la), Some(ra)) = (la, ra) else {
            return Err(Error::unsupported(
                "a join needs left=<alias> and right=<alias>",
            ));
        };
        let mut on = Vec::new();
        loop {
            let (a, b) = (self.path()?, {
                self.expect_sym("=")?;
                self.path()?
            });
            let side =
                |p: &str, alias: &str| p.strip_prefix(alias)?.strip_prefix('.').map(str::to_owned);
            match (side(&a, &la), side(&b, &ra), side(&a, &ra), side(&b, &la)) {
                (Some(l), Some(r), _, _) | (_, _, Some(r), Some(l)) => on.push((l, r)),
                _ => {
                    return Err(Error::unsupported(
                        "a join condition compares a field of each side, written with its alias",
                    ));
                }
            }
            if on.len() > MAX_KEYS {
                return Err(Error::unsupported("a join on more than 4 keys"));
            }
            if !self.eat_word("and") {
                break;
            }
        }
        let index = self.ppl_ident()?;
        Ok(Join {
            labels: None,
            right_filter: None,
            sort: None,
            hidden: false,
            index,
            lookup: false,
            outer,
            aliases: (la, ra),
            on,
            out: None,
            after: None,
        })
    }

    /// `<index> <field> [as <source field>] [, ...]`: rows of the other index by key.
    fn ppl_lookup_body(&mut self) -> Result<Join, Error> {
        let index = self.ppl_ident()?;
        let mut on = Vec::new();
        loop {
            let right = self.path()?;
            let left = if self.eat_word("as") {
                self.path()?
            } else {
                right.clone()
            };
            on.push((left, right));
            if on.len() > MAX_KEYS {
                return Err(Error::unsupported("a lookup on more than 4 keys"));
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        if matches!(self.peek(), Some(Kind::Word(_))) {
            return Err(Error::unsupported(
                "lookup replace and append lists are not supported yet",
            ));
        }
        Ok(Join {
            labels: None,
            right_filter: None,
            sort: None,
            hidden: false,
            index,
            lookup: true,
            outer: true,
            aliases: (String::new(), String::new()),
            on,
            out: None,
            after: None,
        })
    }
}
