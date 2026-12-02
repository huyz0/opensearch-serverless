//! `GET /_cat/aliases/{name}`: a named alias drawn as a cat table, a row a
//! member, from the one register read the alias read makes.
//!
//! Ported from `RestAliasAction`
//! (server/src/main/java/org/opensearch/rest/action/cat/RestAliasAction.java)
//! at OpenSearch 3.10.0. Every alias would need a listing, so the bare route
//! is refused, as `GET /_alias` is.

use oss_coordinator::cat::table::Table;
use oss_rest::{Request, Response, RestError};

use super::AliasService;
use crate::route_util::{flag, send_table};

/// What the route takes: the table's options, and the hints stock reads.
pub(super) const PARAMS: &[&str] = &[
    "format",
    "v",
    "h",
    "s",
    "help",
    "local",
    "expand_wildcards",
    "master_timeout",
    "cluster_manager_timeout",
];

const COLUMNS: [&str; 6] = [
    "alias",
    "index",
    "filter",
    "routing.index",
    "routing.search",
    "is_write_index",
];

/// Stock's other names for the columns.
const ALIASES: &[(&str, &str)] = &[
    ("a", "alias"),
    ("i", "index"),
    ("idx", "index"),
    ("f", "filter"),
    ("fi", "filter"),
    ("ri", "routing.index"),
    ("routingIndex", "routing.index"),
    ("rs", "routing.search"),
    ("routingSearch", "routing.search"),
    ("w", "is_write_index"),
    ("isWriteIndex", "is_write_index"),
];

impl AliasService {
    /// `GET /_cat/aliases/{name}`: a row a member of the alias, sorted by
    /// index; nothing for a name that is no alias. `is_write_index` is `-`
    /// when the alias names no write index.
    pub(super) fn cat(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let alias = super::literal(req, "name")?;
        let mut table = Table::new(COLUMNS).with_aliases(ALIASES);
        if let Some(record) = self.members(req, &alias)?
            && !record.data_stream
        {
            let write = record.write_member.as_deref();
            // ALLOC: one reference a member, bounded by the alias record.
            let mut members: Vec<&str> = record.indices.iter().map(AsRef::as_ref).collect();
            members.sort_unstable();
            for index in members {
                let is_write = match write {
                    None => "-",
                    Some(w) if w == index => "true",
                    Some(_) => "false",
                };
                // ALLOC: the six cells of one row, bounded by the names.
                table.row([alias.as_str(), index, "-", "-", "-", is_write].map(str::to_owned));
            }
        }
        table
            .shape(req.param("h").as_deref(), req.param("s").as_deref())
            .map_err(RestError::illegal_argument)?;
        let format = req.param("format");
        let answer = table.answer(format.as_deref(), flag(req, "v", false), None);
        send_table(resp, &answer)
    }
}
