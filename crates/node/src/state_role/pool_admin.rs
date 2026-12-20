//! What an operator does to the pool of nodes that hold data groups
//! ([ADR 0909] P1): read it, and write it with the checks the register's
//! own parser cannot make, since they need group 1: a pool id names the
//! same node as group 1 and its wanted members do, a retired id is not
//! given out again, and the groups a node would hold on average stay under
//! three quarters of `serverless.state.max_groups`.
//!
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use oss_state::command::Query;
use oss_state::ranges::{Groups, ROOT};
use oss_state::wire::Request;
use oss_state::{Op, Reply};

use super::admin::{AdminError, StateAdmin, escape};
use super::pool::{POOL_KEY, Pool, clashes, encode, parse};

/// Keys a page of the range map asks for.
const PAGE: usize = 1000;

/// Whether `ranges` groups of `pool.replicas` replicas each would average
/// more than three quarters of `max_groups` on a node of the pool.
#[must_use]
pub fn too_dense(pool: &Pool, ranges: usize, max_groups: usize) -> bool {
    let held = ranges.saturating_mul(pool.replicas).saturating_mul(4);
    let room = pool
        .entries
        .len()
        .saturating_mul(max_groups)
        .saturating_mul(3);
    held > room
}

impl StateAdmin {
    // The pool with the generation it was read at; none when unset.
    pub(super) fn pool(&self) -> Result<Option<(u64, Pool)>, AdminError> {
        let ask = Request::Query(Query::Get {
            key: POOL_KEY.to_owned(),
        });
        match self.client.exchange(ROOT, &ask) {
            Some(Reply::Value(None)) => Ok(None),
            // A register that does not parse is not "unset".
            Some(Reply::Value(Some((generation, bytes)))) => parse(&bytes)
                .map(|p| Some((generation, p)))
                .ok_or(AdminError::Unavailable),
            _ => Err(AdminError::Unavailable),
        }
    }

    // The ranges the root's map names, counted a page at a time.
    fn ranges(&self) -> Result<usize, AdminError> {
        let mut count = 0usize;
        let mut after = None;
        loop {
            // LIST: the root map, admin rate, a page of 1,000 keys a call.
            let ask = Request::Query(Query::List {
                prefix: "ranges/".to_owned(),
                start_after: after.take(),
                max: PAGE,
            });
            let Some(Reply::Page { keys, truncated }) = self.client.exchange(ROOT, &ask) else {
                return Err(AdminError::Unavailable);
            };
            count = count.saturating_add(keys.len());
            match keys.into_iter().last() {
                Some((last, _)) if truncated => after = Some(last),
                _ => return Ok(count),
            }
        }
    }

    /// The pool as one JSON object (`null` when unset).
    ///
    /// # Errors
    /// [`AdminError::Unavailable`] when group 1 does not answer.
    pub fn describe_pool(&self) -> Result<String, AdminError> {
        let Some((_, pool)) = self.pool()? else {
            return Ok("{\"pool\":null}".to_owned());
        };
        let nodes = pool
            .entries
            .iter()
            .map(|e| {
                let zone = e
                    .zone
                    .as_ref()
                    .map_or_else(|| "null".to_owned(), |z| format!("\"{}\"", escape(z)));
                format!(
                    "{{\"id\":{},\"node\":\"{}\",\"zone\":{zone}}}",
                    e.id,
                    escape(&e.node)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        // ALLOC: one answer an admin call, at most MAX_POOL entries.
        Ok(format!(
            "{{\"pool\":{{\"replicas\":{},\"nodes\":[{nodes}]}}}}",
            pool.replicas
        ))
    }

    /// Sets the pool to `text` (`replicas=r,id=node[@zone],...`).
    ///
    /// # Errors
    /// [`AdminError::Invalid`] for a pool that does not parse,
    /// [`AdminError::Refused`] for one group 1 contradicts or that is too
    /// small for the ranges, else as [`StateAdmin::set`].
    pub fn set_pool(&self, text: &[u8]) -> Result<(), AdminError> {
        let pool = parse(text).ok_or(AdminError::Invalid)?;
        let (members, _) = self.members()?;
        let named = members.names.iter().map(|(id, n)| (*id, n.as_str()));
        let wanted = self.wanted()?.map(|(_, list)| list).unwrap_or_default();
        let wished = wanted.iter().map(|(id, n)| (*id, n.as_str()));
        // Bootstrap voters carry no name in group 1: the configured list has.
        let known = self.client.names();
        let configured = known.iter().map(|(id, n)| (*id, n.as_str()));
        if clashes(&pool, named.chain(wished).chain(configured)) {
            return Err(AdminError::Refused(
                "the pool names an id or node of group 1 otherwise",
            ));
        }
        if pool.entries.iter().any(|e| members.removed.contains(&e.id)) {
            return Err(AdminError::Refused("the pool reuses an id group 1 removed"));
        }
        if too_dense(&pool, self.ranges()?, self.max_groups) {
            return Err(AdminError::Refused(
                "the pool is too small: its nodes would average over 75% of serverless.state.max_groups",
            ));
        }
        let value = encode(&pool);
        let rand = self.client.draw().ok_or(AdminError::Unavailable)?;
        let key = POOL_KEY.to_owned();
        let op = match self.pool()? {
            None => Op::Create { key, value, rand },
            Some((expected, _)) => Op::Swap {
                key,
                expected,
                value,
                rand,
            },
        };
        self.write(op)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_is_too_dense_past_three_quarters_of_max_groups() {
        let pool = parse(b"replicas=3,1=a,2=b,3=c").expect("pool");
        // 48 ranges x 3 / 3 nodes = 48 = 75% of 64: allowed.
        assert!(!too_dense(&pool, 48, 64));
        assert!(too_dense(&pool, 49, 64));
    }
}
