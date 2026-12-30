//! Where a request whose body names several indices and aliases is served,
//! while serverless clusters share one endpoint: here when this cluster
//! holds every name, at the one other cluster that holds them all, and
//! nowhere when the names span clusters.

use oss_rest::{Exception, Request, RestError};

use crate::plugin_proxy::relay::HOP_HEADER;
use crate::settings::clusters_live::{MOVED, concrete, elsewhere};

/// The most names another cluster holds that a refusal names.
const NAMED: usize = 8;

/// Where a request naming `names` is served.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Served {
    /// Here: this cluster holds every name, or no map places them.
    Here,
    /// At the one other cluster, by its id, that holds every name.
    Elsewhere(String),
}

/// Where a request naming `names` is served. A name that is not one index
/// or alias (a pattern, `_all`, date math) is not placed, as in a path.
///
/// # Errors
///
/// The names span clusters: `400` with the fixed prefix, naming up to
/// [`NAMED`] of those another cluster holds, never a cluster. A request
/// another cluster sent here naming a name this cluster does not hold:
/// `409` moved, which the sender answers as a retry, as a path's is.
pub(crate) fn served<'a>(
    req: &Request<'_>,
    names: impl IntoIterator<Item = &'a str>,
) -> Result<Served, RestError> {
    let Some(place) = req.item_place() else {
        return Ok(Served::Here);
    };
    let marked = req.header(HOP_HEADER).is_some();
    let held = names
        .into_iter()
        .filter(|name| concrete(name))
        .map(|name| (name, place.holder(name)));
    match judge(held) {
        Ok(None) => Ok(Served::Here),
        Err(_) | Ok(Some(_)) if marked => Err(RestError::exception(
            409,
            Exception::new(
                MOVED,
                "the request names an index whose slot this serverless cluster does not own",
            ),
        )),
        Ok(Some(holder)) => Ok(Served::Elsewhere(holder)),
        Err(away) => Err(RestError::exception(
            400,
            // ALLOC: error path; at most NAMED names of at most 255 bytes.
            Exception::new("illegal_argument_exception", elsewhere(&away.join(","))),
        )),
    }
}

/// Judges each name with its holder (`None` for this cluster): no holder,
/// the one holder of every name, or the names held elsewhere (at most
/// [`NAMED`], each once) when they span clusters.
fn judge<'a>(
    held: impl IntoIterator<Item = (&'a str, Option<String>)>,
) -> Result<Option<String>, Vec<&'a str>> {
    let (mut here, mut other, mut spans) = (false, None::<String>, false);
    // ALLOC: at most NAMED names, for the refusal.
    let mut away: Vec<&str> = Vec::new();
    for (name, holder) in held {
        let Some(holder) = holder else {
            here = true;
            continue;
        };
        if away.len() < NAMED && !away.contains(&name) {
            away.push(name);
        }
        match &other {
            Some(seen) if *seen != holder => spans = true,
            Some(_) => {}
            None => other = Some(holder),
        }
    }
    match other {
        None => Ok(None),
        Some(holder) if !here && !spans => Ok(Some(holder)),
        Some(_) => Err(away),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(name: &str) -> (&str, Option<String>) {
        let holder = name
            .split_once('_')
            .map(|(h, _)| h)
            .filter(|h| *h != "here");
        (name, holder.map(str::to_owned))
    }

    #[test]
    fn names_are_served_where_one_cluster_holds_them_all() {
        assert_eq!(judge(["here_a", "here_b"].map(at)), Ok(None));
        assert_eq!(judge(Vec::new()), Ok(None));
        assert_eq!(judge(["b_x", "b_y"].map(at)), Ok(Some("b".to_owned())));
    }

    #[test]
    fn names_spanning_clusters_are_named_once_each_up_to_the_cap() {
        assert_eq!(judge(["here_a", "b_x", "b_x"].map(at)), Err(vec!["b_x"]));
        assert_eq!(judge(["b_x", "c_y"].map(at)), Err(vec!["b_x", "c_y"]));
        let many: Vec<String> = (0..20).map(|n| format!("b_{n}")).collect();
        let named = judge(std::iter::once(at("here_a")).chain(many.iter().map(|n| at(n))))
            .expect_err("spans");
        assert_eq!(named.len(), NAMED);
    }
}
