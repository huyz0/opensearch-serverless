//! Parsing the PPL window commands: `trendline`, `streamstats` and `eventstats`.

use crate::Error;
use crate::ast::{Frame, Item, Select, Window};
use crate::lexer::Kind;
use crate::parser::Parser;

const FUNCS: [&str; 5] = ["count", "sum", "avg", "min", "max"];

impl Parser {
    /// Whether the next token is the word `w`, in any case.
    fn at_word(&self, w: &str) -> bool {
        matches!(self.peek(), Some(Kind::Word(x)) if x.eq_ignore_ascii_case(w))
    }

    /// Refuses a window command after a command that makes groups or rows of its own.
    fn window_allowed(sel: &Select) -> Result<(), Error> {
        if !sel.dedup.is_empty()
            || !sel.group.is_empty()
            || sel.items.iter().any(|i| matches!(i, Item::Agg(..)))
            || !sel.fills.is_empty()
        {
            return Err(Error::unsupported(
                "a window command after stats, dedup or fillnull is not supported yet",
            ));
        }
        Ok(())
    }

    fn push_window(sel: &mut Select, w: Window) {
        sel.items.push(Item::Window(sel.windows.len()));
        sel.windows.push(w);
    }

    /// `trendline sma(<n>, <field>) as <name> [sma(...) as ...]...`
    pub(crate) fn ppl_trendline(&mut self, sel: &mut Select) -> Result<(), Error> {
        Self::window_allowed(sel)?;
        self.bump();
        loop {
            if !self.at_word("sma") {
                return Err(Error::unsupported(
                    "trendline serves sma(n, field) as name only",
                ));
            }
            self.bump();
            self.expect_sym("(")?;
            let n = usize::try_from(self.uint()?).unwrap_or(usize::MAX);
            if !(2..=1000).contains(&n) {
                return Err(Error::unsupported("a trendline length from 2 to 1000"));
            }
            self.expect_sym(",")?;
            let field = self.path()?;
            self.expect_sym(")")?;
            let Some(alias) = self.alias_for_item()? else {
                return Err(Error::unsupported(
                    "a trendline needs a name: sma(n, f) as name",
                ));
            };
            Self::push_window(
                sel,
                Window {
                    frame: Frame::Trend(n),
                    func: "sma".into(),
                    field: Some(field),
                    by: None,
                    alias,
                    order: None,
                    sql: false,
                },
            );
            if !self.at_word("sma") && !self.at_word("wma") {
                return Ok(());
            }
        }
    }

    /// `streamstats [window=<n>] <aggs>` and `eventstats <aggs> [by <field>]`.
    pub(crate) fn ppl_stats_window(&mut self, sel: &mut Select, event: bool) -> Result<(), Error> {
        Self::window_allowed(sel)?;
        self.bump();
        let mut rows = None;
        if !event && self.at_word("window") {
            self.bump();
            self.expect_sym("=")?;
            let n = usize::try_from(self.uint()?).unwrap_or(usize::MAX);
            if !(1..=1000).contains(&n) {
                return Err(Error::unsupported("a streamstats window from 1 to 1000"));
            }
            rows = Some(n);
        }
        let mut calls = Vec::new();
        loop {
            let Some(agg) = self.agg_call_ppl()? else {
                return Err(self.ppl_error("Expecting an aggregate"));
            };
            if !FUNCS.contains(&agg.func.as_str()) {
                return Err(Error::unsupported(
                    "count, sum, avg, min and max over a window",
                ));
            }
            let alias = self.alias_for_item()?.unwrap_or_else(|| agg.name());
            calls.push((agg, alias));
            if !self.eat_sym(",") {
                break;
            }
        }
        let by = if event && self.eat_word("by") {
            let b = self.path()?;
            if self.eat_sym(",") {
                return Err(Error::unsupported("eventstats groups by one field"));
            }
            Some(b)
        } else {
            None
        };
        for (agg, alias) in calls {
            Self::push_window(
                sel,
                Window {
                    frame: if event {
                        Frame::Event
                    } else {
                        Frame::Stream(rows)
                    },
                    func: agg.func,
                    field: agg.field,
                    by: by.clone(),
                    alias,
                    order: None,
                    sql: false,
                },
            );
        }
        Ok(())
    }
}
