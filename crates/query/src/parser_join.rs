//! A SQL `[INNER|LEFT [OUTER]] JOIN` of two indices on equal fields: the same hash join of one
//! page a side that a PPL `join` is (see `join.rs`), with the columns named as written.

use crate::ast::{Dialect, Item, Join, Pred, Select, Side};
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
        let (filter, right_filter) = if self.eat_word("where") {
            let whole = self.or(None)?;
            Self::split_where(whole, &names)?
        } else {
            (None, None)
        };
        let mut sort = None;
        let mut hidden = false;
        if self.eat_word("order") {
            self.expect_word("by")?;
            let path = self.path()?;
            let key = Self::qualified(&path, &names).map(|(side, rest)| (Some(side), rest));
            let key = key.ok_or_else(|| {
                Error::unsupported("a joined ORDER BY names a column written with its table name")
            })?;
            let at = match out.iter().position(|o| *o == key) {
                Some(at) => at,
                None => {
                    // A column the select list leaves out is read for the sort and dropped.
                    out.push(key);
                    labels.push(path);
                    hidden = true;
                    out.len().saturating_sub(1)
                }
            };
            let desc = if self.eat_word("desc") {
                true
            } else {
                self.eat_word("asc");
                false
            };
            if self.is_sym(",") || self.is_word("nulls") {
                return Err(Error::unsupported(
                    "a joined ORDER BY takes one key, without NULLS FIRST or LAST",
                ));
            }
            sort = Some((at, desc));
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
            "group", "having", "union", "join", "inner", "left", "right", "cross", "full",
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
            filter,
            distinct: false,
            group: Vec::new(),
            having: Vec::new(),
            having_or: Vec::new(),
            order: Vec::new(),
            limit: None,
            offset: 0,
            dedup: Vec::new(),
            fills: Vec::new(),
            flatten: Vec::new(),
            windows: Vec::new(),
            after: None,
            reverse_page: false,
            join: Some(Box::new(Join {
                index: right,
                lookup: false,
                outer,
                aliases: names,
                on,
                out: Some(out),
                after,
                labels: Some(labels),
                right_filter,
                sort,
                hidden,
            })),
        })
    }

    /// The conditions of a `WHERE` that name the left side, and those that name the right one:
    /// each top-level `AND` part names one side only, and its fields lose their table name.
    fn split_where(
        whole: Pred,
        names: &(String, String),
    ) -> Result<(Option<Pred>, Option<Pred>), Error> {
        let mut parts = Vec::new();
        Self::flatten(whole, &mut parts);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for mut part in parts {
            let mut fields = Vec::new();
            Self::fields_of(&mut part, &mut fields)?;
            let mut side = None;
            for f in fields {
                let Some((s, rest)) = Self::qualified(f, names) else {
                    return Err(Error::unsupported(
                        "a WHERE of a JOIN writes each field with its table name",
                    ));
                };
                if side.is_some_and(|x| x != s) {
                    return Err(Error::unsupported(
                        "a WHERE condition of a JOIN names the fields of one table; join them with AND",
                    ));
                }
                side = Some(s);
                *f = rest;
            }
            match side {
                Some(Side::Left) => left.push(part),
                Some(Side::Right) => right.push(part),
                None => {
                    return Err(Error::unsupported(
                        "a WHERE condition of a JOIN names a field",
                    ));
                }
            }
        }
        let join = |v: Vec<Pred>| (!v.is_empty()).then_some(Pred::And(v));
        Ok((join(left), join(right)))
    }

    fn flatten(pred: Pred, out: &mut Vec<Pred>) {
        match pred {
            Pred::And(parts) => parts.into_iter().for_each(|p| Self::flatten(p, out)),
            other => out.push(other),
        }
    }

    fn fields_of<'a>(pred: &'a mut Pred, out: &mut Vec<&'a mut String>) -> Result<(), Error> {
        match pred {
            Pred::And(parts) | Pred::Or(parts) => {
                for p in parts {
                    Self::fields_of(p, out)?;
                }
            }
            Pred::Not(inner) => Self::fields_of(inner, out)?,
            Pred::Cmp(f, ..)
            | Pred::Between(f, ..)
            | Pred::In(f, ..)
            | Pred::IsNull(f, _)
            | Pred::Like(f, ..) => out.push(f),
            Pred::Rel(_) | Pred::Script(..) => {
                return Err(Error::unsupported(
                    "a function in the WHERE of a JOIN is not supported",
                ));
            }
        }
        Ok(())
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
            Some(Kind::Word(w) | Kind::Quoted(w)) => {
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
