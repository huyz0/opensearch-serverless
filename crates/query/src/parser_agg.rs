//! The aggregate parts of a `SELECT`: calls in the select list, `GROUP BY`, `HAVING`.

use crate::Error;
use crate::ast::{Agg, CmpOp, Having, Item, Lit};
use crate::lexer::Kind;
use crate::parser::Parser;

const FUNCS: [&str; 11] = [
    "count",
    "sum",
    "avg",
    "min",
    "max",
    "var_samp",
    "var_pop",
    "variance",
    "stddev_samp",
    "stddev_pop",
    "stddev",
];

/// PPL's names for a count of distinct values.
const PPL_DISTINCT: [&str; 2] = ["dc", "distinct_count"];

/// PPL's percentile functions: a field and the percent.
pub(crate) const PPL_PERCENTILE: [&str; 2] = ["percentile", "percentile_approx"];

impl Parser {
    /// An aggregate call at the cursor, or `None` when the word is not one.
    pub(crate) fn agg_call(&mut self, alias: Option<&str>) -> Result<Option<Agg>, Error> {
        let Some(Kind::Word(w)) = self.peek().cloned() else {
            return Ok(None);
        };
        let func = w.to_ascii_lowercase();
        let call =
            self.tokens.get(self.at.saturating_add(1)).map(|t| &t.kind) == Some(&Kind::Sym("("));
        let ppl_distinct = self.ppl && PPL_DISTINCT.contains(&func.as_str());
        let percentile = self.ppl && PPL_PERCENTILE.contains(&func.as_str());
        if !call || !(FUNCS.contains(&func.as_str()) || ppl_distinct || percentile) {
            return Ok(None);
        }
        self.bump();
        self.bump();
        let mut distinct = ppl_distinct;
        let field = if self.eat_sym("*") {
            if func != "count" {
                return self.fail();
            }
            None
        } else if func == "count" && self.eat_word("distinct") {
            if self.is_sym("*") {
                return Err(Error::unsupported("COUNT(DISTINCT *) is not supported"));
            }
            distinct = true;
            Some(self.field(alias)?)
        } else {
            Some(self.field(alias)?)
        };
        let arg = if percentile {
            self.expect_sym(",")?;
            Some(self.percent()?)
        } else {
            None
        };
        self.expect_sym(")")?;
        Ok(Some(Agg {
            func,
            field,
            distinct,
            arg,
        }))
    }

    /// The percent of a percentile call, as written: a number from 0 to 100.
    fn percent(&mut self) -> Result<String, Error> {
        let (text, value) = match self.peek().cloned() {
            Some(Kind::Int(n)) => (n.to_string(), n as f64),
            Some(Kind::Float(f)) => (f.to_string(), f),
            _ => return self.fail(),
        };
        self.bump();
        if !(0.0..=100.0).contains(&value) {
            return Err(Error::semantic("a percent is a number from 0 to 100"));
        }
        Ok(text)
    }

    /// The select item for an aggregate, with its alias.
    pub(crate) fn agg_item(&mut self, agg: Agg) -> Result<Item, Error> {
        let alias = self.alias_for_item()?;
        Ok(Item::Agg(agg, alias))
    }

    /// `GROUP BY a, b`, when written.
    pub(crate) fn group_by(&mut self, alias: Option<&str>) -> Result<Vec<String>, Error> {
        let mut out = Vec::new();
        if self.eat_word("group") {
            self.expect_word("by")?;
            loop {
                out.push(self.field(alias)?);
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// `HAVING <aggregate or alias> <op> <literal>`, when written.
    pub(crate) fn having(&mut self, alias: Option<&str>) -> Result<Option<Having>, Error> {
        if !self.eat_word("having") {
            return Ok(None);
        }
        let target = match self.agg_call(alias)? {
            Some(a) => a.name(),
            None => self.path()?,
        };
        let op = self.cmp_op()?;
        let lit = self.literal()?;
        if matches!(lit, Lit::Null) {
            return self.fail();
        }
        Ok(Some(Having { target, op, lit }))
    }

    pub(crate) fn cmp_op(&mut self) -> Result<CmpOp, Error> {
        for (sym, op) in [
            ("=", CmpOp::Eq),
            ("<>", CmpOp::Ne),
            ("!=", CmpOp::Ne),
            ("<=", CmpOp::Le),
            (">=", CmpOp::Ge),
            ("<", CmpOp::Lt),
            (">", CmpOp::Gt),
        ] {
            if self.eat_sym(sym) {
                return Ok(op);
            }
        }
        self.fail()
    }
}
