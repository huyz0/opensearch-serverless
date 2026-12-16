//! Where a search goes: its `routing` values and the shards a `preference`
//! of `_shards:` names, as `OperationRouting.preferenceActiveShardIterator`
//! (server/src/main/java/org/opensearch/cluster/routing/) reads it at
//! OpenSearch 3.10.0. Every shard here has one copy that any node serves, so
//! the rest of a preference (`|_local`, `_prefer_nodes:`) chooses nothing.

use oss_rest::{Exception, RestError};

/// The routing and preferred shards of one search.
#[cfg_attr(not(feature = "coordinator"), allow(dead_code))]
#[derive(Clone, Copy, Default)]
pub(crate) struct Route<'a> {
    /// The `routing` parameter, comma-separated values.
    pub(crate) routing: Option<&'a str>,
    /// The shard ids a `preference` of `_shards:` names, sorted.
    pub(crate) shards: Option<&'a [u32]>,
}

/// The route a request's parameters ask for, owned.
#[cfg(feature = "coordinator")]
pub(crate) struct Asked {
    routing: Option<String>,
    shards: Option<Vec<u32>>,
}

#[cfg(feature = "coordinator")]
impl Asked {
    /// The request's `routing` and `preference`.
    ///
    /// # Errors
    ///
    /// A `_shards:` id that is not a number, as stock refuses it.
    pub(crate) fn of(req: &oss_rest::Request<'_>) -> Result<Self, RestError> {
        Ok(Self {
            routing: req.param("routing").map(|r| r.into_owned()),
            shards: preferred(req.param("preference").as_deref())?,
        })
    }

    /// The route, borrowed.
    pub(crate) fn route(&self) -> Route<'_> {
        Route {
            routing: self.routing.as_deref(),
            shards: self.shards.as_deref(),
        }
    }
}

/// The shard ids `preference` names when it is `_shards:<ids>[|...]`, sorted
/// and once each; none for any other preference. A negative id matches no
/// shard, as in stock.
///
/// # Errors
///
/// An id that is not an `int`: `number_format_exception`, as stock's
/// `Integer.parseInt` answers it. Stock parses the ids shard by shard and
/// stops at the first that matches; here every id is parsed, so a bad id
/// after a good one is refused too.
pub(crate) fn preferred(preference: Option<&str>) -> Result<Option<Vec<u32>>, RestError> {
    let Some(ids) = preference.and_then(|p| p.strip_prefix("_shards:")) else {
        return Ok(None);
    };
    let ids = ids.split_once('|').map_or(ids, |(ids, _)| ids);
    // ALLOC: one id a name in the preference, bounded by its length.
    let mut out: Vec<u32> = Vec::new();
    if ids.is_empty() {
        return Ok(Some(out));
    }
    // Java's `String.split` drops trailing empty pieces, and keeps the rest.
    let pieces = ids.trim_end_matches(',');
    for id in pieces.split(',') {
        let n: i32 = id.parse().map_err(|_| {
            RestError::exception(
                400,
                Exception::new(
                    "number_format_exception",
                    // ALLOC: error path; one message.
                    format!("For input string: \"{id}\""),
                ),
            )
        })?;
        if let Ok(n) = u32::try_from(n) {
            out.push(n);
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(Some(out))
}

/// `count` shards, or the `only` ones routing kept, narrowed to `shards`
/// when a preference names some: unchanged when it keeps them all.
#[cfg(feature = "coordinator")]
pub(crate) fn narrow(
    (count, only): (usize, Option<Vec<u32>>),
    shards: Option<&[u32]>,
) -> (usize, Option<Vec<u32>>) {
    let Some(shards) = shards else {
        return (count, only);
    };
    let kept: Vec<u32> = match &only {
        Some(only) => only
            .iter()
            .copied()
            .filter(|n| shards.binary_search(n).is_ok())
            // ALLOC: one number a shard kept, at most the plan's.
            .collect(),
        None => (0..count)
            .filter_map(|n| u32::try_from(n).ok())
            .filter(|n| shards.binary_search(n).is_ok())
            // ALLOC: as above.
            .collect(),
    };
    let all = only.as_ref().map_or(count, Vec::len);
    if kept.len() == all {
        return (count, only);
    }
    (kept.len(), Some(kept))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shards_preference_names_its_ids_and_any_other_names_none() {
        assert_eq!(preferred(None).expect("none"), None);
        assert_eq!(preferred(Some("_local")).expect("local"), None);
        assert_eq!(preferred(Some("custom")).expect("custom"), None);
        assert_eq!(
            preferred(Some("_shards:2,0,2|_local")).expect("ids"),
            Some(vec![0, 2])
        );
        assert_eq!(
            preferred(Some("_shards:1,")).expect("trailing"),
            Some(vec![1])
        );
        assert_eq!(preferred(Some("_shards:")).expect("empty"), Some(vec![]));
        assert_eq!(
            preferred(Some("_shards:-1,3")).expect("negative"),
            Some(vec![3])
        );
        for bad in [
            "_shards:x",
            "_shards:1,,2",
            "_shards: 1",
            "_shards:2147483648",
        ] {
            let e = preferred(Some(bad)).expect_err(bad);
            assert_eq!(e.status(), 400, "{bad}");
        }
    }

    #[cfg(feature = "coordinator")]
    #[test]
    fn a_preference_narrows_the_planned_shards() {
        assert_eq!(narrow((3, None), None), (3, None));
        assert_eq!(narrow((3, None), Some(&[0, 1, 2, 7])), (3, None));
        assert_eq!(narrow((3, None), Some(&[2])), (1, Some(vec![2])));
        assert_eq!(narrow((1, None), Some(&[1])), (0, Some(vec![])));
        assert_eq!(
            narrow((4, Some(vec![1, 3])), Some(&[0, 3])),
            (1, Some(vec![3]))
        );
        assert_eq!(
            narrow((4, Some(vec![1, 3])), Some(&[1, 3])),
            (4, Some(vec![1, 3]))
        );
    }
}
