//! `POST /_plugins/_refresh_search_analyzers/{index}`: reloads an index's
//! updateable search analyzers. This node builds no analyzer from a file or
//! from an updateable filter, so there is nothing to reload: the answer
//! names each index (an alias stands for its members) with no analyzer
//! refreshed. Its shard totals count the primary shards: the plugin counts
//! every copy, and this node keeps no replica.

use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Value, json};

use super::managed::{index_missing, literals};
use super::{IsmService, bad, failed};

impl IsmService {
    /// The indices `names` stand for with their shard counts, in the order
    /// named; an alias expands to its members, an unknown name is the
    /// plugin's 404.
    fn shard_counts(
        &self,
        names: &[String],
        marker: &mut [u8],
    ) -> Result<Vec<(String, u32)>, RestError> {
        // ALLOC: one entry a name or an alias member, at most MAX_NAMES names of at most MAX_NAMES members each.
        let mut out: Vec<(String, u32)> = Vec::with_capacity(names.len());
        for name in names {
            let direct = self
                .descriptors()?
                .get(name, marker)
                .map_err(|e| failed(&e))?;
            if let Some(record) = direct {
                if !out.iter().any(|(n, _)| n == name) {
                    out.push((name.clone(), record.number_of_shards));
                }
                continue;
            }
            let members = self
                .alias_members(name, marker)?
                .ok_or_else(|| index_missing(name))?;
            for member in members {
                if out.iter().any(|(n, _)| *n == member) {
                    continue;
                }
                let shards = self
                    .descriptors()?
                    .get(&member, marker)
                    .map_err(|e| failed(&e))?
                    .map(|r| r.number_of_shards)
                    .ok_or_else(|| index_missing(&member))?;
                out.push((member, shards));
            }
        }
        Ok(out)
    }

    /// `POST /_refresh_search_analyzers/{index}`.
    pub(crate) fn refresh_analyzers(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let mut marker = self.marker(req)?;
        let names = literals(req)?;
        let found = self.shard_counts(&names, &mut marker)?;
        let shards: u64 = found.iter().map(|(_, n)| u64::from(*n)).sum();
        let details: Vec<Value> = found
            .iter()
            .map(|(index, _)| json!({"index": index, "refreshed_analyzers": []}))
            .collect();
        let answer = json!({
            "_shards": {"total": shards, "successful": shards, "failed": 0},
            "successful_refresh_details": details,
        });
        resp.send(200, JSON, answer.to_string().as_bytes())
    }

    /// `POST /_refresh_search_analyzers` with no index.
    pub(crate) fn refresh_analyzers_missing(
        &self,
        _req: &mut Request<'_>,
        _resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        Err(bad("Missing indices"))
    }
}
