//! SQL window functions: `rank()`, `dense_rank()`, `row_number()` and `count`, `sum`, `avg`,
//! `min`, `max` over `(PARTITION BY f [ORDER BY g [DESC]])`, computed in memory over one page.

use crate::ast::{Frame, Item, Ranking, Select, Window};
use crate::error::Error;
use crate::lexer::Kind;
use crate::parser::Parser;

/// The most indices a `FROM a, b, ...` may name.
pub(crate) const MAX_TABLES: usize = 16;

const AGGS: [&str; 5] = ["count", "sum", "avg", "min", "max"];

impl Parser {
    /// The select list: items, and the windows the `Item::Window` entries index.
    pub(crate) fn select_items(&mut self) -> Result<(Vec<Item>, Vec<Window>), Error> {
        // ALLOC: bounded by the token limit.
        let mut items = Vec::new();
        let mut windows = Vec::new();
        loop {
            if self.is_window_call() {
                items.push(Item::Window(windows.len()));
                windows.push(self.sql_window()?);
            } else {
                items.push(self.item()?);
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok((items, windows))
    }

    /// The names of `FROM a, b, c`: one search over them all, so no table alias, and at most
    /// `MAX_TABLES` names (an alias covers more).
    pub(crate) fn more_tables(
        &mut self,
        first: String,
        aliased: bool,
    ) -> Result<Vec<String>, Error> {
        if aliased {
            return Err(Error::unsupported(
                "a table alias with several tables in FROM is not supported",
            ));
        }
        let mut from = vec![first];
        while self.eat_sym(",") {
            from.push(self.table()?);
            if self.alias()?.is_some() {
                return Err(Error::unsupported(
                    "a table alias with several tables in FROM is not supported",
                ));
            }
            if from.len() > MAX_TABLES {
                return Err(Error::unsupported(format!(
                    "FROM names at most {MAX_TABLES} indices; use an alias for more"
                )));
            }
        }
        Ok(from)
    }

    /// What a select with window functions may also hold; its fields lose the table alias.
    pub(crate) fn windows_ok(sel: &mut Select, alias: Option<&str>) -> Result<(), Error> {
        if sel.windows.is_empty() {
            return Ok(());
        }
        let plain = sel
            .items
            .iter()
            .all(|i| matches!(i, Item::Field(..) | Item::Window(_)));
        if !plain {
            return Err(Error::unsupported(
                "a window function beside anything but plain fields is not supported",
            ));
        }
        for (what, present) in [
            ("ORDER BY", !sel.order.is_empty()),
            ("LIMIT", sel.limit.is_some()),
            ("GROUP BY", !sel.group.is_empty() || !sel.having.is_empty()),
            ("DISTINCT", sel.distinct),
        ] {
            if present {
                return Err(Error::unsupported(format!(
                    "{what} with a window function is not supported"
                )));
            }
        }
        for w in &mut sel.windows {
            for f in w.field.iter_mut().chain(w.by.iter_mut()) {
                *f = crate::parser::strip_alias(f, alias);
            }
            if let Some((f, _)) = &mut w.order {
                *f = crate::parser::strip_alias(f, alias);
            }
        }
        Ok(())
    }

    /// Whether the next tokens are `name(...) OVER`.
    fn is_window_call(&self) -> bool {
        let at = |n: usize| self.tokens.get(self.at.saturating_add(n)).map(|t| &t.kind);
        if !matches!(at(0), Some(Kind::Word(_))) || at(1) != Some(&Kind::Sym("(")) {
            return false;
        }
        // The arguments are `*`, a path or nothing, so the first `)` closes them.
        let mut n = 2;
        while let Some(kind) = at(n) {
            if *kind == Kind::Sym(")") {
                return matches!(at(n.saturating_add(1)), Some(Kind::Word(w)) if w.eq_ignore_ascii_case("over"));
            }
            n = n.saturating_add(1);
        }
        false
    }

    fn sql_window(&mut self) -> Result<Window, Error> {
        let start = self.pos();
        let Some(Kind::Word(name)) = self.peek().cloned() else {
            return self.fail();
        };
        let func = name.to_ascii_lowercase();
        self.bump();
        self.expect_sym("(")?;
        let rank = match func.as_str() {
            "rank" => Some(Ranking::Rank),
            "dense_rank" => Some(Ranking::Dense),
            "row_number" => Some(Ranking::RowNumber),
            f if AGGS.contains(&f) => None,
            // Recorded: the plugin has no rule for any other window function.
            _ => return Err(Error::illegal_expression(&self.src)),
        };
        let field = if rank.is_some() {
            None
        } else if self.eat_sym("*") {
            if func != "count" {
                return self.fail();
            }
            None
        } else {
            Some(self.path()?)
        };
        self.expect_sym(")")?;
        self.expect_word("over")?;
        self.expect_sym("(")?;
        let mut by = None;
        if self.eat_word("partition") {
            self.expect_word("by")?;
            by = Some(self.path()?);
            if self.is_sym(",") {
                return Err(Error::unsupported("a window partitions by one field"));
            }
        }
        let mut order = None;
        if self.eat_word("order") {
            self.expect_word("by")?;
            let key = self.path()?;
            let desc = if self.eat_word("desc") {
                true
            } else {
                self.eat_word("asc");
                false
            };
            if self.is_sym(",") || self.is_word("nulls") {
                return Err(Error::unsupported(
                    "a window orders by one field, without NULLS FIRST or LAST",
                ));
            }
            order = Some((key, desc));
        }
        if self.is_word("rows") || self.is_word("range") || self.is_word("groups") {
            return Err(Error::unsupported(
                "a window frame clause (ROWS or RANGE) is not supported",
            ));
        }
        self.expect_sym(")")?;
        let stop = self.pos();
        let text = self.src.get(start..stop).unwrap_or("").trim().to_owned();
        let alias = self.alias_for_item()?.unwrap_or(text);
        if rank.is_some() && order.is_none() {
            return Err(Error::unsupported(
                "a ranking window function needs an ORDER BY in its OVER",
            ));
        }
        let frame = match (rank, &order) {
            (Some(r), _) => Frame::Rank(r),
            (None, Some(_)) => Frame::Running,
            (None, None) => Frame::Event,
        };
        Ok(Window {
            frame,
            func,
            field,
            by,
            alias,
            order,
            sql: true,
        })
    }
}
