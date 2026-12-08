//! A SQL `[INNER|LEFT [OUTER]] JOIN` of two indices on equal fields: the same hash join of one
//! page a side that a PPL `join` is (see `join.rs`), with the columns named as written.

use crate::ast::{Dialect, Item, Join, Select, Side};
use crate::error::Error;
use crate::lexer::Kind;
use crate::parser::{Parser, STOP};

impl Parser {
    /// The rest of a statement whose `FROM` table `left` (with its alias) is followed by a join.
    pub(crate) fn sql_join(
        &mut self,
        items: Vec<Item>,
        (left, left_alias): (String, Option<String>),
    ) -> Result<Select, Error> {
        let outer = if self.eat_word("left") {
            self.eat_word("outer");
            true
        } else {
            self.eat_word("inner");
            false
        };
        if !self.eat_word("join") {
            return self.fail();
        }
        let right = self.join_table()?;
        let right_alias = self.join_alias()?;
        let names = (
            left_alias.unwrap_or_else(|| left.clone()),
            right_alias.unwrap_or_else(|| right.clone()),
        );
        if names.0 == names.1 {
            return Err(Error::unsupported(
                "the two sides of a join need different names",
            ));
        }
        if !self.eat_word("on") {
            return self.fail();
        }
        // ALLOC: the token limit bounds the key pairs, the columns and their labels.
        let mut on = Vec::new();
        loop {
            let a = self.path()?;
            self.expect_sym("=")?;
            let b = self.path()?;
            let side = |p: &str| Self::qualified(p, &names);
            match (side(&a), side(&b)) {
                (Some((Side::Left, l)), Some((Side::Right, r)))
                | (Some((Side::Right, r)), Some((Side::Left, l))) => on.push((l, r)),
                _ => {
                    return Err(Error::unsupported(
                        "a join condition equates a field of each side, written with the table names",
                    ));
                }
            }
            if !self.eat_word("and") {
                break;
            }
        }
        let mut out = Vec::new();
        let mut labels = Vec::new();
        for item in items {
            let Item::Field(path, None) = item else {
                return Err(Error::unsupported(
                    "a joined select list names fields, without AS or functions",
                ));
            };
            out.push(match Self::qualified(&path, &names) {
                Some((side, rest)) => (Some(side), rest),
                None => (None, path.clone()),
            });
            labels.push(path);
        }
        let mut after = None;
        if self.eat_word("limit") {
            let first = self.uint()?;
            after = Some(if self.eat_sym(",") {
                (first, self.uint()?)
            } else if self.eat_word("offset") {
                (self.uint()?, first)
            } else {
                (0, first)
            });
        }
        for stop in [
            "where", "group", "order", "having", "union", "join", "inner", "left", "right",
            "cross", "full",
        ] {
            if self.is_word(stop) {
                return Err(Error::unsupported(format!(
                    "[{}] with a JOIN is not supported",
                    stop.to_ascii_uppercase()
                )));
            }
        }
        Ok(Select {
            dialect: Dialect::Sql,
            items: Vec::new(),
            from: vec![left],
            filter: None,
            distinct: false,
            group: Vec::new(),
            having: None,
            order: Vec::new(),
            limit: None,
            offset: 0,
            dedup: Vec::new(),
            fills: Vec::new(),
            flatten: Vec::new(),
            windows: Vec::new(),
            after: None,
            join: Some(Box::new(Join {
                index: right,
                lookup: false,
                outer,
                aliases: names,
                on,
                out: Some(out),
                after,
                labels: Some(labels),
            })),
        })
    }

    /// The side and field of a path written with one of the two names (any case).
    fn qualified(path: &str, names: &(String, String)) -> Option<(Side, String)> {
        let (head, rest) = path.split_once('.')?;
        if head.eq_ignore_ascii_case(&names.0) {
            Some((Side::Left, rest.to_owned()))
        } else if head.eq_ignore_ascii_case(&names.1) {
            Some((Side::Right, rest.to_owned()))
        } else {
            None
        }
    }

    fn join_table(&mut self) -> Result<String, Error> {
        match self.peek().cloned() {
            Some(Kind::Word(w) | Kind::Quoted(w)) if !self.is_sym("(") => {
                self.bump();
                if self.is_sym("(") {
                    return Err(Error::unsupported("a subquery in a JOIN is not supported"));
                }
                Ok(w)
            }
            _ => self.fail(),
        }
    }

    fn join_alias(&mut self) -> Result<Option<String>, Error> {
        if self.eat_word("as") {
            return match self.peek().cloned() {
                Some(Kind::Word(w) | Kind::Quoted(w)) => {
                    self.bump();
                    Ok(Some(w))
                }
                _ => self.fail(),
            };
        }
        Ok(match self.peek().cloned() {
            Some(Kind::Word(w)) if !STOP.iter().any(|s| w.eq_ignore_ascii_case(s)) => {
                self.bump();
                Some(w)
            }
            Some(Kind::Quoted(w)) => {
                self.bump();
                Some(w)
            }
            _ => None,
        })
    }
}
