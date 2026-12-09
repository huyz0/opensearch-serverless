//! The PPL commands that order and cut the rows: `sort`, `reverse` and `head`.

use crate::Error;
use crate::ast::{Having, Lit, Order, Pred, Select};
use crate::expr::Expr;
use crate::lexer::Kind;
use crate::parser::Parser;

impl Parser {
    /// The keys of a `sort`, after the command word: `- age, name`.
    pub(crate) fn ppl_sort(
        &mut self,
        sel: &mut Select,
        renames: &[(String, String)],
    ) -> Result<(), Error> {
        loop {
            let desc = self.eat_sym("-");
            if !desc {
                self.eat_sym("+");
            }
            let field = self.path()?;
            let field = renames
                .iter()
                .find(|(_, to)| *to == field)
                .map_or(field, |(f, _)| f.clone());
            sel.order.push(Order {
                field,
                desc,
                nulls_first: None,
            });
            if !self.eat_sym(",") {
                return Ok(());
            }
        }
    }

    /// `reverse`: the sort turned around. With no sort the plugin leaves the rows as they are.
    pub(crate) fn ppl_reverse(sel: &mut Select) -> Result<(), Error> {
        if sel.order.is_empty() {
            return Ok(());
        }
        if sel.limit.is_some() {
            return Err(Error::unsupported(
                "reverse after a sort and a head is not supported",
            ));
        }
        for o in &mut sel.order {
            o.desc = !o.desc;
        }
        Ok(())
    }

    /// `head n [from m]`, after the command word.
    pub(crate) fn ppl_head(&mut self, sel: &mut Select) -> Result<(), Error> {
        let n = if matches!(self.peek(), Some(Kind::Int(_))) {
            self.uint()?
        } else {
            10
        };
        let from = if self.eat_word("from") {
            Some(self.uint()?)
        } else {
            None
        };
        if sel.windows.is_empty() {
            sel.limit = Some(n);
            if let Some(f) = from {
                sel.offset = f;
            }
        } else {
            sel.after = Some((from.unwrap_or(0), n));
        }
        Ok(())
    }

    /// `where <aggregate or its alias> <op> <number>` after `stats`: the HAVING of the aggregation.
    pub(crate) fn ppl_having(&mut self) -> Result<Having, Error> {
        let target = match self.agg_call_ppl()? {
            Some(a) => a.name(),
            // The plugin names a bare count `count()`; the plan's own name is `count(*)`.
            None => match self.path()? {
                n if n == "count()" => "count(*)".to_owned(),
                n => n,
            },
        };
        let op = self.cmp_op()?;
        let lit = self.literal()?;
        if matches!(lit, Lit::Null) || self.peek().is_some() && !self.is_sym("|") {
            return Err(Error::unsupported(
                "a where after stats takes one comparison of an aggregate with a value",
            ));
        }
        Ok(Having { target, op, lit })
    }
}

/// A `where` over a column an earlier `eval` made: a comparison of it is the comparison of the
/// expression, pushed as a script; any other test of it is refused.
pub(crate) fn over_evals(p: Pred, evals: &[(String, Expr, String)]) -> Result<Pred, Error> {
    if evals.is_empty() {
        return Ok(p);
    }
    let made = |f: &str| evals.iter().rev().find(|(n, ..)| n == f);
    Ok(match p {
        Pred::And(v) => Pred::And(
            v.into_iter()
                .map(|q| over_evals(q, evals))
                .collect::<Result<_, _>>()?,
        ),
        Pred::Or(v) => Pred::Or(
            v.into_iter()
                .map(|q| over_evals(q, evals))
                .collect::<Result<_, _>>()?,
        ),
        Pred::Not(q) => Pred::Not(Box::new(over_evals(*q, evals)?)),
        Pred::Cmp(f, op, lit) => match made(&f) {
            Some((_, e, _)) => Pred::Script(e.clone(), op, Expr::Lit(lit)),
            None => Pred::Cmp(f, op, lit),
        },
        Pred::Between(f, ..) | Pred::In(f, ..) | Pred::IsNull(f, _) | Pred::Like(f, ..)
            if made(&f).is_some() =>
        {
            return Err(Error::unsupported(
                "only a comparison can test a column made by eval",
            ));
        }
        other => other,
    })
}
