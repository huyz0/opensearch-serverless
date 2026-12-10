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
        if sel.reverse_page {
            return Err(Error::unsupported(
                "a head or sort after a reverse of a head is not supported",
            ));
        }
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
        if sel.limit.is_some() && sel.join.is_none() && sel.windows.is_empty() {
            // The plugin turns around the rows the head kept.
            sel.reverse_page = !sel.reverse_page;
            return Ok(());
        }
        if sel.limit.is_some() {
            return Err(Error::unsupported(
                "reverse after a sort and a head is not supported beside a join or a window",
            ));
        }
        for o in &mut sel.order {
            o.desc = !o.desc;
        }
        Ok(())
    }

    /// `head n [from m]`, after the command word.
    pub(crate) fn ppl_head(&mut self, sel: &mut Select) -> Result<(), Error> {
        if sel.reverse_page {
            return Err(Error::unsupported(
                "a head or sort after a reverse of a head is not supported",
            ));
        }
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

    /// `where` after `stats`: conditions joined by `and`. A comparison of an aggregate (by call
    /// or alias) with a number is a HAVING; a test of a field the rows are grouped by filters
    /// the rows before they are grouped, which keeps the same groups whole.
    pub(crate) fn ppl_where_after_stats(&mut self, sel: &mut Select) -> Result<(), Error> {
        if self.or_ahead() {
            return self.ppl_where_or(sel);
        }
        loop {
            let start = self.at;
            let on_group =
                self.agg_call_ppl()?.is_none() && self.path().is_ok_and(|n| sel.group.contains(&n));
            self.at = start;
            if on_group {
                let p = self.atom(None)?;
                sel.filter = Some(match sel.filter.take() {
                    None => p,
                    Some(Pred::And(mut v)) => {
                        v.push(p);
                        Pred::And(v)
                    }
                    Some(old) => Pred::And(vec![old, p]),
                });
            } else {
                let h = self.ppl_having()?;
                sel.having.push(h);
            }
            if !self.eat_word("and") {
                return Ok(());
            }
        }
    }

    /// Whether an `or` comes before the next pipe.
    fn or_ahead(&self) -> bool {
        self.tokens[self.at..]
            .iter()
            .take_while(|t| !matches!(t.kind, Kind::Sym("|")))
            .any(|t| matches!(&t.kind, Kind::Word(w) if w.eq_ignore_ascii_case("or")))
    }

    /// Comparisons joined by `or` and `and`, `and` binding tighter: each is of an aggregate or a
    /// group field, and a group row stays when the whole holds. The clauses between `or`s are
    /// spread into groups of which every one must hold (any comparison of it may).
    fn ppl_where_or(&mut self, sel: &mut Select) -> Result<(), Error> {
        let mut clauses: Vec<Vec<Having>> = vec![Vec::new()];
        loop {
            let h = self.ppl_having()?;
            if let Some(last) = clauses.last_mut() {
                last.push(h);
            }
            if self.eat_word("and") {
                continue;
            }
            if !self.eat_word("or") {
                break;
            }
            clauses.push(Vec::new());
        }
        // The product of the clause sizes is the number of groups.
        let mut groups: Vec<Vec<Having>> = vec![Vec::new()];
        for clause in &clauses {
            let mut next = Vec::new();
            for g in &groups {
                for h in clause {
                    let mut one = g.clone();
                    one.push(h.clone());
                    next.push(one);
                }
            }
            groups = next;
            if groups.len() > MAX_OR_GROUPS {
                return Err(Error::unsupported(
                    "a where after stats with or is too long: at most 16 groups after spreading and over or",
                ));
            }
        }
        sel.having_or.extend(groups);
        if sel.having_or.len() > MAX_OR_GROUPS {
            return Err(Error::unsupported(
                "a where after stats with or is too long: at most 16 groups after spreading and over or",
            ));
        }
        Ok(())
    }

    /// `<aggregate or its alias> <op> <number>`: one HAVING comparison.
    fn ppl_having(&mut self) -> Result<Having, Error> {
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
        if matches!(lit, Lit::Null)
            || self.peek().is_some()
                && !self.is_sym("|")
                && !self.is_word("and")
                && !self.is_word("or")
        {
            return Err(Error::unsupported(
                "a where after stats takes comparisons of an aggregate or a group field joined by and or by or",
            ));
        }
        Ok(Having { target, op, lit })
    }
}

/// The most groups a `where` after `stats` with `or` spreads into.
const MAX_OR_GROUPS: usize = 16;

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
