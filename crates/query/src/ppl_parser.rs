//! The pipe language: `source=<names> | command | command ...`, parsed to the same
//! [`Select`] the SQL parser gives, so one planner serves both languages.

use crate::ast::{Agg, Dialect, Item, Lit, Order, Pred, Select};
use crate::expr::Expr;
use crate::lexer::{Kind, lex};
use crate::parser::Parser;
use crate::{Error, Limits};

/// Commands the plugin has and this slice does not serve.
const LATER: [&str; 8] = [
    "fillnull", "expand", "flatten", "patterns", "ml", "kmeans", "describe", "grok",
];

/// Parses one PPL statement.
///
/// # Errors
///
/// A bound passed, a syntax error, or a command this slice does not serve.
pub fn parse_ppl(src: &str, limits: &Limits) -> Result<Select, Error> {
    if src.trim().is_empty() {
        return Err(Error::empty());
    }
    let tokens = lex(src, limits, None)?;
    let mut p = Parser {
        tokens,
        at: 0,
        depth: 0,
        max_depth: limits.max_depth,
        end: src.len(),
        src: src.to_owned(),
        ppl: true,
    };
    p.ppl().map_err(|e| {
        if e.is_syntax() {
            p.ppl_error("Expecting a valid command, field or value")
        } else {
            e.into_ppl()
        }
    })
}

impl Parser {
    /// The parse error at the token the cursor is on, or at the end.
    pub(crate) fn ppl_error(&self, extra: &str) -> Error {
        let (start, end) = match self.tokens.get(self.at) {
            Some(t) => {
                let next = self
                    .tokens
                    .get(self.at.saturating_add(1))
                    .map_or(self.end, |n| n.pos);
                // The token ends before the whitespace that follows it.
                let text = self.src.get(t.pos..next).unwrap_or("");
                (t.pos, t.pos.saturating_add(text.trim_end().len()))
            }
            None => (self.end, self.end),
        };
        Error::ppl_syntax(&self.src, start, end, extra)
    }

    fn ppl_word(&mut self, w: &str) -> Result<(), Error> {
        if self.eat_word(w) {
            Ok(())
        } else {
            Err(self.ppl_error("Expecting a valid command, field or value"))
        }
    }

    fn ppl(&mut self) -> Result<Select, Error> {
        self.eat_word("search");
        self.ppl_word("source")?;
        self.expect_sym("=")?;
        let mut from = Vec::new();
        loop {
            match self.peek().cloned() {
                Some(Kind::Word(w) | Kind::Quoted(w)) => {
                    self.bump();
                    from.push(w);
                }
                _ => return self.fail(),
            }
            if !self.eat_sym(",") {
                break;
            }
        }
        let mut sel = Select {
            dialect: Dialect::Ppl,
            items: vec![Item::Star],
            from,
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
            join: None,
        };
        let mut renames: Vec<(String, String)> = Vec::new();
        let mut evals: Vec<(String, Expr, String)> = Vec::new();
        while self.eat_sym("|") {
            self.ppl_command(&mut sel, &mut renames, &mut evals)?;
        }
        if self.at < self.tokens.len() {
            return Err(self.ppl_error("Expecting a valid command, field or value"));
        }
        Ok(sel)
    }

    fn ppl_command(
        &mut self,
        sel: &mut Select,
        renames: &mut Vec<(String, String)>,
        evals: &mut Vec<(String, Expr, String)>,
    ) -> Result<(), Error> {
        let Some(Kind::Word(w)) = self.peek().cloned() else {
            return Err(self.ppl_error("Expecting a command"));
        };
        let cmd = w.to_ascii_lowercase();
        if self.ppl_join_command(sel, &cmd)? {
            return Ok(());
        }
        if !sel.windows.is_empty() && !matches!(cmd.as_str(), "fields" | "head") {
            return Err(Error::unsupported(
                "only fields and head may follow a window command",
            ));
        }
        match cmd.as_str() {
            "trendline" => self.ppl_trendline(sel)?,
            "streamstats" => self.ppl_stats_window(sel, false)?,
            "eventstats" => self.ppl_stats_window(sel, true)?,
            "where" if !sel.dedup.is_empty() => {
                return Err(Error::unsupported(
                    "a where after dedup is not supported yet",
                ));
            }
            "where" if sel.items.iter().any(|i| matches!(i, Item::Agg(..))) => {
                self.bump();
                if sel.having.is_some() {
                    return Err(Error::unsupported("one where after stats is supported"));
                }
                sel.having = Some(self.ppl_having()?);
            }
            "where" => {
                self.bump();
                let p = self.or(None)?;
                let p = crate::ppl_order::over_evals(p, evals)?;
                sel.filter = Some(match sel.filter.take() {
                    None => p,
                    Some(Pred::And(mut v)) => {
                        v.push(p);
                        Pred::And(v)
                    }
                    Some(old) => Pred::And(vec![old, p]),
                });
            }
            "fields" | "table" => {
                self.bump();
                let minus = if self.eat_sym("-") {
                    true
                } else {
                    !self.eat_sym("+") && false
                };
                let names = self.ppl_names()?;
                sel.items = if minus {
                    let mut kept = vec![Item::StarExcept(names)];
                    kept.extend(
                        sel.items
                            .iter()
                            .filter(|i| matches!(i, Item::Flatten(_)))
                            .cloned(),
                    );
                    kept
                } else {
                    names
                        .into_iter()
                        .map(|n| match evals.iter().find(|(e, ..)| *e == n) {
                            _ if sel.windows.iter().any(|w| w.alias == n) => Item::Window(
                                sel.windows.iter().position(|w| w.alias == n).unwrap_or(0),
                            ),
                            Some((_, expr, text)) => {
                                Item::Expr(expr.clone(), Some(n), text.clone())
                            }
                            None => renamed(&n, renames),
                        })
                        .collect()
                };
            }
            "eval" => {
                self.bump();
                loop {
                    let Some(Kind::Word(name) | Kind::Quoted(name)) = self.peek().cloned() else {
                        return Err(self.ppl_error("Expecting a name"));
                    };
                    self.bump();
                    self.expect_sym("=")?;
                    let start = self.tokens.get(self.at).map_or(self.end, |t| t.pos);
                    let expr = self.expr()?;
                    let stop = self.tokens.get(self.at).map_or(self.end, |t| t.pos);
                    let text = self.src.get(start..stop).unwrap_or("").trim().to_owned();
                    sel.items
                        .push(Item::Expr(expr.clone(), Some(name.clone()), text.clone()));
                    evals.retain(|(e, ..)| *e != name);
                    evals.push((name, expr, text));
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            }
            "bin" => {
                self.bump();
                let (name, expr) = self.ppl_bin()?;
                let text = format!("bin {name}");
                sel.items
                    .push(Item::Expr(expr.clone(), Some(name.clone()), text.clone()));
                evals.retain(|(e, ..)| *e != name);
                evals.push((name, expr, text));
            }
            "parse" | "grok" => {
                let grok =
                    matches!(&self.peek(), Some(Kind::Word(w)) if w.eq_ignore_ascii_case("grok"));
                self.bump();
                let Some(Kind::Word(field) | Kind::Quoted(field)) = self.peek().cloned() else {
                    return Err(self.ppl_error("Expecting a field"));
                };
                self.bump();
                let Some(Kind::Str(pattern)) = self.peek().cloned() else {
                    return Err(self.ppl_error("Expecting a pattern in single quotes"));
                };
                self.bump();
                let pattern = if grok {
                    crate::ppl_grok::translate(&pattern)?
                } else {
                    pattern
                };
                for name in crate::ppl_parse::groups(&pattern)? {
                    let expr = Expr::Call(
                        crate::ppl_parse::CALL.to_owned(),
                        vec![
                            Expr::Field(field.clone()),
                            Expr::Lit(Lit::Str(pattern.clone())),
                            Expr::Lit(Lit::Str(name.clone())),
                        ],
                    );
                    let text = format!("parse {field}");
                    sel.items
                        .push(Item::Expr(expr.clone(), Some(name.clone()), text.clone()));
                    evals.retain(|(e, ..)| *e != name);
                    evals.push((name, expr, text));
                }
            }
            "flatten" => {
                self.bump();
                let field = self.path()?;
                let mut names = Vec::new();
                if matches!(self.peek(), Some(Kind::Word(w)) if w.eq_ignore_ascii_case("as")) {
                    self.bump();
                    self.expect_sym("(")?;
                    names = self.ppl_names()?;
                    self.expect_sym(")")?;
                }
                // After an explicit `fields` the plugin adds no columns, so neither does this.
                let open = sel
                    .items
                    .iter()
                    .all(|i| matches!(i, Item::Star | Item::StarExcept(_) | Item::Flatten(_)));
                if open {
                    sel.items.push(Item::Flatten(sel.flatten.len()));
                    sel.flatten.push((field, names));
                }
            }
            "fillnull" => {
                self.bump();
                let fills = self.ppl_fills()?;
                sel.fills
                    .retain(|(f, _)| !fills.iter().any(|(n, _)| n == f));
                sel.fills.extend(fills);
            }
            "dedup" => {
                self.bump();
                if matches!(self.peek(), Some(Kind::Int(_))) {
                    return Err(Error::unsupported(
                        "dedup of more than one row is not supported yet",
                    ));
                }
                let names = self.ppl_names()?;
                if names.len() != 1 || self.at < self.tokens.len() && !self.is_sym("|") {
                    return Err(Error::unsupported(
                        "dedup takes one field and no options yet",
                    ));
                }
                sel.dedup = names;
            }
            "sort" => {
                self.bump();
                self.ppl_sort(sel, renames)?;
            }
            "reverse" => {
                self.bump();
                Self::ppl_reverse(sel)?;
            }
            "head" => {
                self.bump();
                self.ppl_head(sel)?;
            }
            "rename" => {
                self.bump();
                loop {
                    let from = self.path()?;
                    self.ppl_word("as")?;
                    let Some(Kind::Word(to) | Kind::Quoted(to)) = self.peek().cloned() else {
                        return Err(self.ppl_error("Expecting a name"));
                    };
                    self.bump();
                    renames.push((from, to));
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            }
            "stats" => {
                self.bump();
                let mut items = Vec::new();
                loop {
                    let Some(agg) = self.agg_call_ppl()? else {
                        return Err(self.ppl_error("Expecting an aggregate"));
                    };
                    if agg
                        .field
                        .as_ref()
                        .is_some_and(|f| evals.iter().any(|(e, ..)| e == f))
                    {
                        return Err(Error::unsupported(
                            "stats over a column made by eval or bin",
                        ));
                    }
                    let alias = self.alias_for_item()?;
                    items.push(Item::Agg(agg, alias));
                    if !self.eat_sym(",") {
                        break;
                    }
                }
                if self.eat_word("by") {
                    sel.group = self.ppl_names()?;
                    if sel.group.iter().any(|g| evals.iter().any(|(e, ..)| e == g)) {
                        return Err(Error::unsupported("stats by a column made by eval or bin"));
                    }
                    items.extend(sel.group.iter().map(|g| Item::Field(g.clone(), None)));
                }
                sel.items = items;
            }
            "top" | "rare" => {
                self.bump();
                let n = if matches!(self.peek(), Some(Kind::Int(_))) {
                    self.uint()?
                } else {
                    10
                };
                let field = self.path()?;
                sel.items = vec![
                    Item::Field(field.clone(), None),
                    Item::Agg(
                        Agg {
                            func: "count".into(),
                            field: None,
                            distinct: false,
                            arg: None,
                        },
                        Some("count".into()),
                    ),
                ];
                sel.group = vec![field];
                sel.order = vec![Order {
                    field: "count".into(),
                    desc: cmd == "top",
                    nulls_first: None,
                }];
                sel.limit = Some(n);
            }
            other if LATER.contains(&other) => {
                return Err(Error::unsupported(format!(
                    "the PPL command [{other}] is not supported yet"
                )));
            }
            _ => {
                let word = w.clone();
                return Err(self.ppl_error(&format!("extraneous input '{word}' expecting <EOF>")));
            }
        }
        Ok(())
    }

    /// `a, b` or `a b`: field names.
    /// The three spellings of `fillnull`: `with V in f, g`, `using f = V, g = W` and
    /// `value=V f g`. A form with no field list is refused.
    fn ppl_fills(&mut self) -> Result<Vec<(String, Lit)>, Error> {
        let word = |p: &Self, w: &str| matches!(p.peek(), Some(Kind::Word(x)) if x.eq_ignore_ascii_case(w));
        let mut out = Vec::new();
        if word(self, "using") {
            self.bump();
            loop {
                let name = self.path()?;
                self.expect_sym("=")?;
                out.push((name, self.literal()?));
                if !self.eat_sym(",") {
                    break;
                }
            }
            return Ok(out);
        }
        let value = if word(self, "with") {
            self.bump();
            let v = self.literal()?;
            if !word(self, "in") {
                return Err(Error::unsupported(
                    "fillnull needs the fields to fill: with <value> in <fields>",
                ));
            }
            self.bump();
            v
        } else if word(self, "value") {
            self.bump();
            self.expect_sym("=")?;
            self.literal()?
        } else {
            return Err(self.ppl_error("Expecting with, using or value"));
        };
        Ok(self
            .ppl_names()?
            .into_iter()
            .map(|n| (n, value.clone()))
            .collect())
    }

    pub(crate) fn ppl_names(&mut self) -> Result<Vec<String>, Error> {
        let first = match self.ppl_span()? {
            Some(s) => s,
            None => self.path()?,
        };
        let mut out = vec![first];
        loop {
            let comma = self.eat_sym(",");
            if matches!(self.peek(), Some(Kind::Word(w)) if !comma && w.eq_ignore_ascii_case("by"))
            {
                break;
            }
            if matches!(self.peek(), Some(Kind::Word(_) | Kind::Quoted(_))) {
                match self.ppl_span()? {
                    Some(s) => out.push(s),
                    None => out.push(self.path()?),
                }
            } else if comma {
                return self.fail();
            } else {
                break;
            }
        }
        Ok(out)
    }

    /// An aggregate call where `count()` is `count(*)`.
    pub(crate) fn agg_call_ppl(&mut self) -> Result<Option<Agg>, Error> {
        let kinds: Vec<Option<Kind>> = (0..3)
            .map(|i| {
                self.tokens
                    .get(self.at.saturating_add(i))
                    .map(|t| t.kind.clone())
            })
            .collect();
        if let [
            Some(Kind::Word(w)),
            Some(Kind::Sym("(")),
            Some(Kind::Sym(")")),
        ] = kinds.as_slice()
            && w.eq_ignore_ascii_case("count")
        {
            self.bump();
            self.bump();
            self.bump();
            return Ok(Some(Agg {
                func: "count".into(),
                field: None,
                distinct: false,
                arg: None,
            }));
        }
        self.agg_call(None)
    }
}

/// A field as `fields` names it: through a `rename`, the original with its new name.
fn renamed(name: &str, renames: &[(String, String)]) -> Item {
    match renames.iter().find(|(_, to)| to == name) {
        Some((from, to)) => Item::Field(from.clone(), Some(to.clone())),
        None => Item::Field(name.to_owned(), None),
    }
}
