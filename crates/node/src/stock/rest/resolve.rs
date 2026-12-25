//! Index expressions resolved against the applied state, for the local
//! reads only, and only where the answer is certainly Java's: no names,
//! `_all` or `*` (every index), and plain index names. An alias, a data
//! stream, a wildcard pattern, an exclusion or date math is refused by
//! name rather than resolved differently.

use oss_rest::RestError;
use oss_stock_cluster_state::ClusterState;

/// The outcome of resolving names.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Resolved {
    /// Concrete index names, in the order Java lists them.
    pub(crate) indices: Vec<String>,
    /// Names that are no index, alias or data stream (Java's
    /// `IndexNotFoundException` under strict options).
    pub(crate) missing: Vec<String>,
}

const DATA_STREAMS: &str = "data_stream";

fn refused(what: &str, name: &str) -> RestError {
    RestError::illegal_argument(format!(
        "this node resolves only index names for a local read; [{name}] is {what}: send it without local=true or to a Java node"
    ))
}

/// Resolves `names` (empty means every index) in `state`; `star_is_all`
/// when the request's options expand `*` to every index, closed and hidden
/// ones too.
///
/// # Errors
///
/// A name that is not a plain index name or a missing one, named.
pub(crate) fn resolve(
    state: &ClusterState,
    names: &[String],
    star_is_all: bool,
) -> Result<Resolved, RestError> {
    let all = names.is_empty()
        || (names.len() == 1 && (names[0] == "_all" || (star_is_all && names[0] == "*")));
    if all {
        return Ok(Resolved {
            // ALLOC: one name an index of the state, once a read.
            indices: state.metadata.indices.keys().cloned().collect(),
            missing: Vec::new(),
        });
    }
    // ALLOC: one name an expression of the request.
    let mut indices: Vec<String> = Vec::new();
    let mut missing = Vec::new();
    for name in names {
        if name.contains(['*', '?']) || name == "_all" {
            return Err(refused("a pattern", name));
        }
        if name.starts_with('-') || name.starts_with('+') {
            return Err(refused("an exclusion", name));
        }
        if name.starts_with('<') {
            return Err(refused("date math", name));
        }
        if state.metadata.indices.contains_key(name.as_str()) {
            if !indices.contains(name) {
                indices.push(name.clone());
            }
            continue;
        }
        let alias = state
            .metadata
            .indices
            .iter()
            .any(|(_, index)| index.aliases.contains_key(name.as_str()));
        if alias {
            return Err(refused("an alias", name));
        }
        if state.metadata.customs.contains_key(DATA_STREAMS) {
            return Err(refused("not an index, and data streams exist", name));
        }
        missing.push(name.clone());
    }
    Ok(Resolved { indices, missing })
}
