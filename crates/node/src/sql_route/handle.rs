//! One SQL request: body, statement, names, permission, plan, search, answer.

use crate::route_util::served::{Served, served};
use oss_query::{Error, Format, Limits, Mapping, Select, Statement};
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Value, json};

use super::format::format_of;
use super::{SqlFailure, SqlService};

const TEXT: &str = "text/plain; charset=UTF-8";
/// The permission a statement needs on each index it names.
const ACTION: &str = "indices:data/read/search";

pub(super) fn send_error(resp: &mut Response<'_>, e: &Error) -> Result<(), RestError> {
    resp.send(e.status(), JSON, e.to_json().to_string().as_bytes())
}

pub(super) fn failure(resp: &mut Response<'_>, f: SqlFailure) -> Result<(), RestError> {
    match f {
        SqlFailure::Rest(e) => Err(e),
        SqlFailure::Body(status, body) => resp.send(status, JSON, &body),
    }
}

impl SqlService {
    fn disabled(resp: &mut Response<'_>, ppl: bool) -> Result<(), RestError> {
        let (what, setting) = if ppl {
            ("PPL", "plugins.ppl.enabled")
        } else {
            ("SQL", "plugins.sql.enabled")
        };
        let body = json!({"error": {"reason": format!("Invalid {what} query"),
            "details": format!("{setting} setting is false"), "type": "SQLFeatureDisabledException"},
            "status": 400});
        resp.send(400, JSON, body.to_string().as_bytes())
    }

    /// Reads the body (at most `max_request_bytes`, 413 past it).
    fn read(&self, req: &mut Request<'_>) -> Result<Vec<u8>, RestError> {
        let max = self.limits.max_request_bytes;
        let body = req.body();
        // ALLOC: the body so far, at most `max`, reserved below.
        let mut out: Vec<u8> = Vec::new();
        loop {
            let chunk = body.max_chunk();
            let more = out
                .len()
                .saturating_add(chunk)
                .saturating_sub(body.reserved());
            body.reserve(more)?;
            let Some(next) = body.next_chunk()? else {
                break;
            };
            if out.len().saturating_add(next.len()) > max {
                return Err(RestError::too_large());
            }
            out.extend_from_slice(next);
        }
        Ok(out)
    }

    /// Checks `names` against the caller's permissions before any search.
    pub(super) fn permit(&self, req: &Request<'_>, names: &[&str]) -> Result<(), String> {
        self.guard
            .allow(req.identity(), req.tenant(), ACTION, names)
    }

    /// `POST /_plugins/_sql`.
    pub(super) fn run(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.handle(req, resp, false, false)
    }

    /// `POST /_plugins/_sql/close`: a cursor is the statement and an offset, held by
    /// the client, so there is nothing to free.
    pub(super) fn close(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        if !self.enabled(false) {
            return Self::disabled(resp, false);
        }
        let bytes = self.read(req)?;
        let valid = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v.get("cursor").and_then(Value::as_str).map(str::to_owned))
            .is_some_and(|c| super::cursor::decode(&c).is_ok());
        if valid {
            resp.send(200, JSON, br#"{"succeeded":true}"#)
        } else {
            send_error(
                resp,
                &Error::syntax("request body has an invalid [cursor]", 0),
            )
        }
    }

    /// `POST /_plugins/_ppl`.
    pub(super) fn run_ppl(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.handle(req, resp, false, true)
    }

    /// `POST /_plugins/_ppl/_explain`.
    pub(super) fn explain_ppl(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.handle(req, resp, true, true)
    }

    /// `POST /_plugins/_sql/_explain`.
    pub(super) fn explain(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.handle(req, resp, true, false)
    }

    fn handle(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        explain: bool,
        ppl: bool,
    ) -> Result<(), RestError> {
        let out = self.handle_counted(req, resp, explain, ppl);
        let status = match &out {
            Err(e) => e.status(),
            Ok(()) => resp.status(),
        };
        self.stats.record(status);
        out
    }

    fn handle_counted(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        explain: bool,
        ppl: bool,
    ) -> Result<(), RestError> {
        if !self.enabled(ppl) {
            return Self::disabled(resp, ppl);
        }
        let bytes = self.read(req)?;
        let format = match format_of(req, ppl) {
            Ok(f) => f,
            Err(name) if ppl => {
                return Err(RestError::illegal_argument(format!(
                    "Failed to create executor due to unknown response format: {name}"
                )));
            }
            Err(name) => return send_error(resp, &Error::unknown_format(&name)),
        };
        let (text, request) = match super::cursor::request_of(&bytes) {
            Ok(r) => (Ok(r.text.clone()), Some(r)),
            Err(e) => (Err(e), None),
        };
        if let Some(table) = ppl
            .then(|| text.as_ref().ok())
            .flatten()
            .and_then(|t| oss_query::ppl_describe_target(t, &Limits::default()))
        {
            if let Served::Elsewhere(holder) = served(req, [table.as_str()])? {
                return req.send_on(resp, &holder, bytes);
            }
            drop(bytes);
            return self.ppl_describe(req, resp, &table);
        }
        let bound = request.as_ref().and_then(super::cursor::Request0::bound);
        let parsed = text.and_then(|text| {
            if ppl && request.as_ref().is_some_and(|r| r.filter.is_some()) {
                Err(Error::unsupported(
                    "the request body [filter] is not supported in PPL",
                ))
            } else if ppl && bound.is_some() {
                Err(Error::unsupported(
                    "the request body [parameters] is not supported in PPL",
                ))
            } else if ppl {
                oss_query::parse_ppl(&text, &Limits::default())
                    .map(|s| Statement::Select(Box::new(s)))
            } else {
                oss_query::parse_with(&text, &Limits::default(), bound.as_deref())
            }
        });
        // The tables are placed before any is read: a statement whose
        // tables one other serverless cluster holds runs there, its body
        // (a cursor too) sent as read; tables of two clusters are refused.
        if let Served::Elsewhere(holder) = served(req, super::names::tables_of(&parsed))? {
            return req.send_on(resp, &holder, bytes);
        }
        drop(bytes);
        let paged = matches!(parsed, Ok(Statement::Select(_)))
            && !ppl
            && !explain
            && matches!(format, Format::Jdbc);
        if request.as_ref().is_some_and(|r| r.cursor) && !paged {
            return send_error(
                resp,
                &Error::syntax("a [cursor] pages only a SQL SELECT answered as jdbc", 0),
            );
        }
        match parsed {
            Err(e) => send_error(resp, &e),
            Ok(Statement::Select(sel)) => {
                // Only a SQL result in `jdbc` form pages; `fetch_size` is ignored elsewhere.
                let filter = request.as_ref().and_then(|r| r.filter.clone());
                let page = request.filter(|r| r.fetch > 0 && paged);
                self.select(req, resp, &sel, format, explain, (page, filter.as_ref()))
            }
            Ok(Statement::DescribeTables { pattern, columns }) => {
                self.describe(req, resp, &pattern, columns.as_deref())
            }
            Ok(Statement::ShowTables { pattern }) => self.show_tables(req, resp, &pattern),
        }
    }

    pub(super) fn mapping_of(&self, name: &str) -> Result<Mapping, SqlFailure> {
        let json = self.backend.mapping(name)?;
        Mapping::from_json(&json)
            .map_err(|e| SqlFailure::Body(e.status(), e.to_json().to_string().into_bytes()))
    }

    /// A PPL `join` or `lookup`: one search of each index, joined in memory.
    fn join(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        sel: &Select,
        format: Format,
        explain: bool,
    ) -> Result<(), RestError> {
        let left = sel.index_names().to_vec();
        let right = sel.join_index().unwrap_or_default().to_owned();
        let mut refs: Vec<&str> = left.iter().map(String::as_str).collect();
        refs.push(&right);
        if let Err(body) = self.permit(req, &refs) {
            return resp.send(403, JSON, body.as_bytes());
        }
        let maps = (
            self.mapping_of(left.first().map_or("", String::as_str)),
            self.mapping_of(&right),
        );
        let (lm, rm) = match maps {
            (Ok(l), Ok(r)) => (l, r),
            (Err(f), _) | (_, Err(f)) => return failure(resp, f),
        };
        let plan = match oss_query::plan_join(sel, &lm, &rm, self.limits.size_limit) {
            Ok(p) => p,
            Err(e) => return send_error(resp, &e),
        };
        if explain {
            let out = json!({"root": {"name": "HashJoin", "description": {
                "left": {"index": left, "sourceBuilder": plan.left_body()},
                "right": {"index": right, "sourceBuilder": plan.right_body()}}}});
            return resp.send(200, JSON, out.to_string().as_bytes());
        }
        if plan.uses_script() && !oss_reader::painless_switch::native_compile() {
            return send_error(
                resp,
                &Error::unsupported(
                    "a function in WHERE runs as a Painless script; enable serverless.scripting.painless.native_compile",
                ),
            );
        }
        let mut answers = Vec::new();
        for (names, body) in [
            (left.clone(), plan.left_body()),
            (vec![right.clone()], plan.right_body()),
        ] {
            let answer = match self.backend.search(&names, body) {
                Ok(a) => a,
                Err(f) => return failure(resp, f),
            };
            req.body().reserve(answer.len().saturating_mul(2))?;
            let Ok(parsed) = serde_json::from_slice::<Value>(&answer) else {
                return Err(RestError::illegal_argument(
                    "a search answer of this node could not be read back",
                ));
            };
            answers.push(parsed);
        }
        let rows = match plan.rows(&answers[0], &answers[1]) {
            Ok(r) => r,
            Err(e) => return send_error(resp, &e),
        };
        let max = req.body().reserved().max(1 << 20);
        match oss_query::write(format, plan.plan(), &rows, max) {
            Ok(t) => resp.send(
                200,
                if matches!(format, Format::Jdbc | Format::Viz) {
                    JSON
                } else {
                    TEXT
                },
                t.as_bytes(),
            ),
            Err(e) => send_error(resp, &e),
        }
    }

    fn describe(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        pattern: &str,
        columns: Option<&str>,
    ) -> Result<(), RestError> {
        if pattern.contains(['%', '_']) {
            return self.describe_pattern(req, resp, pattern, columns);
        }
        if let Err(body) = self.permit(req, &[pattern]) {
            return resp.send(403, JSON, body.as_bytes());
        }
        let mapping = match self.mapping_of(pattern) {
            Ok(m) => m,
            Err(f) => return failure(resp, f),
        };
        match oss_query::describe(
            "serverless",
            pattern,
            &mapping,
            columns,
            self.limits.size_limit,
        ) {
            Ok(text) => resp.send(200, JSON, text.as_bytes()),
            Err(e) => send_error(resp, &e),
        }
    }

    /// A `SELECT` with no `FROM`: one row of constants, no permission to check and no search.
    fn constant(
        resp: &mut Response<'_>,
        sel: &Select,
        format: Format,
        explain: bool,
        size_limit: usize,
    ) -> Result<(), RestError> {
        let plan = match oss_query::plan(sel, &Mapping::default(), size_limit) {
            Ok(p) => p,
            Err(e) => return send_error(resp, &e),
        };
        if explain {
            let out = json!({"root": {"name": "ProjectOperator", "description": {}}});
            return resp.send(200, JSON, out.to_string().as_bytes());
        }
        let rows = match oss_query::rows(&plan, &Value::Null) {
            Ok(r) => r,
            Err(e) => return send_error(resp, &e),
        };
        match oss_query::write(format, &plan, &rows, 1 << 20) {
            Ok(t) => resp.send(
                200,
                if matches!(format, Format::Jdbc | Format::Viz) {
                    JSON
                } else {
                    TEXT
                },
                t.as_bytes(),
            ),
            Err(e) => send_error(resp, &e),
        }
    }

    fn select(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        sel: &Select,
        format: Format,
        explain: bool,
        (page, filter): (Option<super::cursor::Request0>, Option<&Value>),
    ) -> Result<(), RestError> {
        if sel.join_index().is_some() {
            if filter.is_some() {
                return send_error(
                    resp,
                    &Error::unsupported("the request body [filter] is not supported on a join"),
                );
            }
            return self.join(req, resp, sel, format, explain);
        }
        let names: Vec<String> = sel.index_names().to_vec();
        if names.is_empty() {
            return Self::constant(resp, sel, format, explain, self.limits.size_limit);
        }
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        if let Err(body) = self.permit(req, &refs) {
            return resp.send(403, JSON, body.as_bytes());
        }
        let first = names.first().map_or("", String::as_str);
        let mapping = if names.len() > 1 && sel.is_sql() {
            self.merged_mapping(&names)
        } else {
            self.mapping_of(first)
        };
        let mapping = match mapping {
            Ok(m) => m,
            Err(f) => return failure(resp, f),
        };
        let planned = oss_query::plan(sel, &mapping, self.limits.size_limit)
            .and_then(|mut p| filter.map_or(Ok(()), |f| p.with_filter(f)).map(|()| p));
        let plan = match planned {
            Ok(p) => p,
            Err(e) => return send_error(resp, &e),
        };
        if explain {
            let out = json!({"root": {"name": "OpenSearchIndexScan",
                "description": {"request": {"index": names, "sourceBuilder": plan.body()}}}});
            return resp.send(200, JSON, out.to_string().as_bytes());
        }
        if plan.uses_script() && !oss_reader::painless_switch::native_compile() {
            return send_error(
                resp,
                &Error::unsupported(
                    "a function in WHERE runs as a Painless script; enable serverless.scripting.painless.native_compile",
                ),
            );
        }
        // A grouped statement is one search a page of the composite, up to the bucket bound.
        let mut body = plan.body().clone();
        let mut all = Vec::new();
        let mut buckets = 0_usize;
        let mut failed = None;
        loop {
            let answer = match self.backend.search(&names, &body) {
                Ok(a) => a,
                Err(f) => return failure(resp, f),
            };
            // The parsed answer and the written result each hold about the answer's size.
            req.body().reserve(answer.len().saturating_mul(2))?;
            let Ok(parsed) = serde_json::from_slice::<Value>(&answer) else {
                return Err(RestError::illegal_argument(
                    "a search answer of this node could not be read back",
                ));
            };
            drop(answer);
            buckets = buckets.saturating_add(plan.buckets(&parsed));
            if buckets > self.limits.max_buckets {
                failed = Some(Error::unsupported(format!(
                    "the statement has more than {} groups; narrow it with WHERE",
                    self.limits.max_buckets
                )));
                break;
            }
            match oss_query::rows(&plan, &parsed) {
                Ok(page) => all.extend(page),
                Err(e) => {
                    failed = Some(e);
                    break;
                }
            }
            match plan.next_page(&parsed) {
                Some(next) => body = next,
                None => break,
            }
        }
        if let Some(e) = failed {
            return send_error(resp, &e);
        }
        let all = plan.finish(all);
        let max = req.body().reserved().max(1 << 20);
        let (all, next) = match &page {
            Some(p) => super::cursor::window(all, p),
            None => (all, None),
        };
        let text = oss_query::write(format, &plan, &all, max).map(|t| match next {
            Some(c) => super::cursor::attach(&t, &c),
            None => t,
        });
        match text {
            Ok(t) => resp.send(
                200,
                if matches!(format, Format::Jdbc | Format::Viz) {
                    JSON
                } else {
                    TEXT
                },
                t.as_bytes(),
            ),
            Err(e) => send_error(resp, &e),
        }
    }
}
