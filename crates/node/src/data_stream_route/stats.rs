//! Each page covers one contiguous run of shard commits in one stream.
//! Discovery charges non-stream descriptors to the raw page limit too.
use super::*;
use crate::route_util::catalog_page::Cursor;
use oss_cluster::routing::IndexRouting;
use serde_json::json;

#[derive(Default)]
struct Position {
    member: usize,
    shard: usize,
    revision: u64,
    backing_revision: u64,
}

fn invalid() -> RestError {
    RestError::illegal_argument("invalid stream stats cursor")
}

fn resume(s: &str) -> Result<(&str, Position), RestError> {
    let mut parts = s.splitn(5, ':');
    let pos = Position {
        revision: parts
            .next()
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())?,
        member: parts
            .next()
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())?,
        shard: parts
            .next()
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())?,
        backing_revision: parts
            .next()
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())?,
    };
    let name = parts.next().ok_or_else(invalid)?;
    validate_index_or_alias(name).map_err(|_| invalid())?;
    Ok((name, pos))
}

#[derive(Default)]
struct Totals {
    shards: usize,
    indices: usize,
    bytes: Option<u64>,
    docs: Option<u64>,
}

impl Totals {
    fn send(
        &self,
        resp: &mut Response<'_>,
        row: Option<serde_json::Value>,
        next: Option<String>,
    ) -> Result<(), RestError> {
        // ALLOC: fixed fields plus one stream name and one bounded cursor.
        let result = json!({
            "_shards":{"total":self.shards,"successful":self.shards,"failed":0},
            "data_stream_count":usize::from(row.is_some()),
            "backing_indices":self.indices,
            "total_store_size_bytes":self.bytes,
            "data_streams":row.as_slice(),
            "next_token":next,
            "scope":"page"
        });
        resp.send(200, JSON, result.to_string().as_bytes())
    }
}

impl DataStreamService {
    pub(super) fn stats(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let page = Cursor::read(req)?;
        let named = req
            .path_param("name")
            .filter(|n| n != "_all")
            .map(|_| stream_name(req))
            .transpose()?;
        let mut after = None;
        let mut start = None;
        if let Some(token) = page.after.as_deref() {
            if let Some(raw) = token.strip_prefix("a:").filter(|_| named.is_none()) {
                after = Some(raw);
            } else {
                let (name, pos) = resume(token)?;
                if named.as_deref().is_some_and(|n| n != name) {
                    return Err(invalid());
                }
                start = Some((name, pos));
            }
        }
        req.body()
            .reserve(self.buffer_bytes.saturating_mul(5).saturating_add(1 << 20))?;
        // ALLOC: three reusable register buffers, bounded keys and one row.
        let mut buf = vec![0; self.buffer_bytes];
        let mut totals = Totals {
            bytes: Some(0),
            docs: Some(0),
            ..Totals::default()
        };
        let direct = start.as_ref().map(|(name, _)| *name).or(named.as_deref());
        let (keys, more) = if let Some(name) = direct {
            (vec![name.to_owned()], named.is_none())
        } else {
            let (keys, next, _) = self
                .descriptors
                .raw_names_after("", after, page.size)
                .map_err(read_failed)?;
            (keys, next.is_some())
        };
        for (i, name) in keys.iter().enumerate() {
            if validate_index_or_alias(name).is_err() {
                continue;
            }
            let at = self
                .descriptors
                .resolve(name, &mut buf)
                .map_err(read_failed)?;
            let stream = match at.target {
                Target::Alias(a) if a.data_stream => a,
                _ if start.is_some() => return Err(changed(name)),
                _ if named.is_some() => return Err(missing(name)),
                _ => continue,
            };
            let mut pos = match start {
                Some((_, p)) if p.revision == at.generation => p,
                Some(_) => return Err(changed(name)),
                None => Position {
                    revision: at.generation,
                    ..Position::default()
                },
            };
            if pos.member >= stream.indices.len() {
                return Err(invalid());
            }
            let begin = (pos.member, pos.shard);
            self.count(&stream, &mut pos, &mut totals, page.size)?;
            let done = pos.member == stream.indices.len();
            // ALLOC: the position contains only numeric fields and one name.
            let next = if !done {
                Some(page.token(&format!(
                    "{}:{}:{}:{}:{name}",
                    pos.revision, pos.member, pos.shard, pos.backing_revision
                )))
            } else if more || i.saturating_add(1) < keys.len() {
                Some(page.token(&format!("a:{name}")))
            } else {
                None
            };
            let row = json!({"data_stream":name,"backing_indices":totals.indices,
                "store_size_bytes":totals.bytes,"docs_count":totals.docs,
                "maximum_timestamp":null,"timestamp_available":false,
                "stream_complete":done,"stream_revision":at.generation,
                "start_backing":begin.0,"start_shard":begin.1});
            return totals.send(resp, Some(row), next);
        }
        // ALLOC: one last raw key, including when the page matched no stream.
        let next = keys
            .last()
            .filter(|_| more)
            .map(|key| page.token(&format!("a:{key}")));
        totals.send(resp, None, next)
    }

    fn count(
        &self,
        stream: &AliasRecord<'_>,
        pos: &mut Position,
        totals: &mut Totals,
        limit: usize,
    ) -> Result<(), RestError> {
        // ALLOC: one descriptor and one manifest buffer reused across the page.
        let mut buf = vec![0; self.buffer_bytes];
        let mut manifest = vec![0; self.buffer_bytes];
        while totals.shards < limit {
            let Some(name) = stream.indices.get(pos.member) else {
                break;
            };
            let held = self
                .descriptors
                .resolve(name, &mut buf)
                .map_err(read_failed)?;
            if pos.shard != 0 && held.generation != pos.backing_revision {
                return Err(changed(&stream.name));
            }
            let Target::Index(record) = held.target else {
                return Err(changed(&stream.name));
            };
            if oss_format::is_restoring(record.settings) {
                return Err(changed(&stream.name));
            }
            let live = IndexRouting::live_of(record.number_of_shards, record.unit_layout);
            if live.is_empty() {
                return Err(changed(&stream.name));
            }
            if pos.shard >= live.len() {
                return Err(invalid());
            }
            if pos.shard == 0 {
                totals.indices = totals.indices.saturating_add(1);
            }
            for &shard in live.iter().skip(pos.shard) {
                let counts = self
                    .descriptors
                    .commit_counts(
                        name,
                        &record.uuid,
                        record.bucket.as_deref(),
                        shard,
                        &mut manifest,
                    )
                    .map_err(read_failed)?
                    .ok_or_else(|| changed(&stream.name))?;
                totals.bytes = totals
                    .bytes
                    .zip(counts.bytes)
                    .and_then(|(a, b)| a.checked_add(b));
                totals.docs = totals
                    .docs
                    .zip(counts.docs)
                    .and_then(|(a, b)| a.checked_add(b));
                totals.shards = totals.shards.saturating_add(1);
                pos.shard = pos.shard.saturating_add(1);
                if totals.shards == limit {
                    break;
                }
            }
            if pos.shard == live.len() {
                pos.member = pos.member.saturating_add(1);
                pos.shard = 0;
                pos.backing_revision = 0;
            } else {
                pos.backing_revision = held.generation;
            }
        }
        Ok(())
    }
}
