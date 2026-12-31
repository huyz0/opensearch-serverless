//! `SHOW TABLES` and `DESCRIBE TABLES` over a pattern: one capped listing, then `like`.

use oss_query::{Error, Mapping};
use oss_rest::{JSON, Request, Response, RestError};

use super::handle::{failure, send_error};
use super::{SqlFailure, SqlService};

/// The most names one listing answers; past it the statement is refused, never cut.
const MAX_NAMES: usize = 1_000;

/// The cluster name the answer's `TABLE_CAT` column carries.
const CLUSTER: &str = "serverless";

/// The tables a statement reads, by the names it gives: a pattern among
/// them is not placed, and `SHOW TABLES` lists this cluster's names.
pub(super) fn tables_of(parsed: &Result<oss_query::Statement, Error>) -> Vec<&str> {
    match parsed {
        // ALLOC: one name a table the statement reads, bounded by the body.
        Ok(oss_query::Statement::Select(sel)) => sel
            .index_names()
            .iter()
            .map(String::as_str)
            .chain(sel.join_index())
            .collect(),
        // A LIKE pattern with `%` lists this cluster's names; one with only
        // `_` is placed by its tenant key, as a name.
        Ok(oss_query::Statement::DescribeTables { pattern, .. }) if !pattern.contains('%') => {
            vec![pattern.as_str()]
        }
        _ => Vec::new(),
    }
}

impl SqlService {
    /// PPL `describe <index>`: the index's columns, read from its mapping.
    pub(super) fn ppl_describe(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        table: &str,
    ) -> Result<(), RestError> {
        if let Err(body) = self.permit(req, &[table]) {
            return resp.send(403, JSON, body.as_bytes());
        }
        let mapping = match self.mapping_of(table) {
            Ok(m) => m,
            Err(f) => return failure(resp, f),
        };
        match oss_query::ppl_describe("serverless", table, &mapping, self.limits.size_limit) {
            Ok(text) => resp.send(200, JSON, text.as_bytes()),
            Err(e) => send_error(resp, &e),
        }
    }

    /// The names `pattern` matches that the caller may read.
    fn matching(&self, req: &Request<'_>, pattern: &str) -> Result<Vec<String>, SqlFailure> {
        let Some(lister) = &self.lister else {
            return Err(SqlFailure::Body(
                400,
                Error::unsupported("this node cannot list index names")
                    .to_json()
                    .to_string()
                    .into_bytes(),
            ));
        };
        let names = lister.names_with_prefix(oss_query::prefix_of(pattern), MAX_NAMES)?;
        Ok(names
            .into_iter()
            .filter(|n| oss_query::like(pattern, n) && self.permit(req, &[n.as_str()]).is_ok())
            .collect())
    }

    /// `SHOW TABLES LIKE pattern`.
    pub(super) fn show_tables(
        &self,
        req: &Request<'_>,
        resp: &mut Response<'_>,
        pattern: &str,
    ) -> Result<(), RestError> {
        let names = match self.matching(req, pattern) {
            Ok(n) => n,
            Err(f) => return failure(resp, f),
        };
        match oss_query::show_tables(CLUSTER, &names, self.limits.size_limit) {
            Ok(text) => resp.send(200, JSON, text.as_bytes()),
            Err(e) => send_error(resp, &e),
        }
    }

    /// `DESCRIBE TABLES LIKE pattern [COLUMNS LIKE columns]` over a pattern with a wildcard.
    pub(super) fn describe_pattern(
        &self,
        req: &Request<'_>,
        resp: &mut Response<'_>,
        pattern: &str,
        columns: Option<&str>,
    ) -> Result<(), RestError> {
        let names = match self.matching(req, pattern) {
            Ok(n) => n,
            Err(f) => return failure(resp, f),
        };
        let mut held: Vec<(String, Mapping)> = Vec::new();
        for name in names {
            match self.mapping_of(&name) {
                Ok(m) => held.push((name, m)),
                Err(f) => return failure(resp, f),
            }
        }
        let tables: Vec<(&str, &Mapping)> = held.iter().map(|(n, m)| (n.as_str(), m)).collect();
        match oss_query::describe_many(CLUSTER, &tables, columns, self.limits.size_limit) {
            Ok(text) => resp.send(200, JSON, text.as_bytes()),
            Err(e) => send_error(resp, &e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(text: &str) -> Vec<String> {
        let parsed = oss_query::parse_with(text, &oss_query::Limits::default(), None);
        tables_of(&parsed).into_iter().map(str::to_owned).collect()
    }

    #[test]
    fn a_statement_names_the_tables_it_reads_and_no_pattern_with_a_percent() {
        assert_eq!(tables("SELECT a FROM `x_1`, y_2"), ["x_1", "y_2"]);
        assert_eq!(
            tables("SELECT l.a FROM x_1 l JOIN y_2 r ON l.a = r.a"),
            ["x_1", "y_2"]
        );
        assert_eq!(tables("DESCRIBE TABLES LIKE x_1"), ["x_1"]);
        assert!(tables("DESCRIBE TABLES LIKE x%").is_empty());
        assert!(tables("SHOW TABLES LIKE x%").is_empty());
        assert!(tables("SELECT FROM WHERE").is_empty());
    }
}
