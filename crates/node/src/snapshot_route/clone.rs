//! Clone a shallow capture under a fresh marker. Protect the target first,
//! then confirm every referenced file is still a live commit, as for a take.
//! This does not rely on a janitor seeing two markers in one listing.
use super::*;
use crate::snapshot_take_route::{captured, taken, unavailable};
use oss_format::{IndexCapture, RestoreIndex, SnapshotDraft};
use oss_meta::new_id;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    indices: String,
}

fn moved() -> RestError {
    refuse(
        409,
        "snapshot_exception",
        "the selected capture no longer matches the live commits",
    )
}

impl SnapshotTakeService {
    pub(super) fn clone_snapshot(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        crate::route_util::catalog_page::unscoped(req)?;
        let repo = req.path_param("repo").unwrap_or_default().into_owned();
        let source = req.path_param("name").unwrap_or_default().into_owned();
        let name = req.path_param("target").unwrap_or_default().into_owned();
        for (value, kind) in [
            (&repo, "repository"),
            (&source, "snapshot"),
            (&name, "snapshot"),
        ] {
            check_name(value, kind).map_err(refused)?;
        }
        if source == name {
            return Err(RestError::illegal_argument(
                "clone target must differ from source",
            ));
        }
        let body = read_body(req, 4096, "snapshot clone request exceeds 4 KiB")?;
        let selected: Selection = serde_json::from_slice(&body)
            .map_err(|_| RestError::illegal_argument("specify one index in indices"))?;
        let index = &selected.indices;
        if oss_meta::validate_index_or_alias(index).is_err() || self.system.contains(index) {
            return Err(RestError::illegal_argument(
                "expected one concrete non-system index",
            ));
        }
        req.body().reserve(32 << 20)?;
        // ALLOC: cap the input record before decoding its file table. The
        // reservation covers decoded entries and a reusable output buffer.
        let mut raw = vec![0; 256 << 10];
        let repository = self
            .reader
            .repository(&repo, &mut raw)
            .map_err(|e| failed(&e))?
            .ok_or_else(|| refused(repository_missing(&repo)))?;
        if repository.is_stock() || !repository.shallow_by_default() {
            return Err(RestError::illegal_argument(
                "clone requires a shallow serverless repository",
            ));
        }
        let snapshot = self
            .reader
            .snapshot_status(&repo, &source, &mut raw)
            .map_err(|e| failed(&e))?
            .ok_or_else(|| refused(snapshot_missing(&repo, &source)))?;
        if !snapshot.finished
            || !snapshot.summary.shallow
            || snapshot.summary.storage_generation.is_none()
        {
            return Err(moved());
        }
        let saved = RestoreIndex::find(snapshot.record, index)
            .map_err(|e| unavailable(&e))?
            .ok_or_else(|| {
                RestError::illegal_argument("the snapshot does not contain the requested index")
            })?;
        if !(1..=4).contains(&saved.number_of_shards)
            || saved.shards.len() != saved.number_of_shards as usize
            || !saved.failed_shards.is_empty()
            || saved.refusal().map_err(|e| unavailable(&e))?.is_some()
        {
            return Err(RestError::illegal_argument(
                "clone requires one complete restorable index with 1 to 4 shards",
            ));
        }
        let live = self
            .taker
            .describe(&self.descriptors, index, &mut raw)
            .map_err(|e| captured(e, index))?;
        if live.uuid != saved.uuid || live.number_of_shards != saved.number_of_shards {
            return Err(moved());
        }
        let now = || i64::try_from((self.clock)()).unwrap_or(i64::MAX);
        // ALLOC: one index and fresh identities, bounded by the input and name limits.
        let start = now();
        let mut draft = SnapshotDraft {
            repo: repo.clone(),
            name: name.clone(),
            uuid: new_id().map_err(|e| unavailable(&e))?,
            storage_generation: Some(new_id().map_err(|e| unavailable(&e))?),
            shallow: true,
            start_millis: start,
            end_millis: start,
            global_state: None,
            indices: vec![live.capture(Vec::new(), false)],
        };
        let error = |e| taken(e, &repo, &name);
        let reservation = self.taker.reserve(&draft, &mut raw).map_err(error)?;
        let run = || -> Result<(), RestError> {
            self.taker
                .publish_marker(&reservation, &draft, &mut raw)
                .map_err(error)?;
            self.taker
                .verify(&self.descriptors, &live, &mut raw)
                .map_err(|e| captured(e, index))?;
            // ALLOC: up to four matched commits, bounded in total by the saved record.
            let mut shards = Vec::new();
            for prior in saved.shards {
                let current = self
                    .taker
                    .capture_shard(&live, prior.shard, &mut raw)
                    .map_err(|e| captured(e, index))?;
                if current.term != prior.term
                    || current.files != prior.files
                    || current.lengths != prior.lengths
                {
                    return Err(moved());
                }
                shards.push(current);
            }
            draft.indices = vec![IndexCapture {
                name: saved.name,
                uuid: saved.uuid,
                number_of_shards: saved.number_of_shards,
                mapping: saved.mapping,
                settings: saved.settings,
                aliases: saved.aliases,
                aliases_truncated: saved.aliases_truncated,
                shards,
                failed_shards: Vec::new(),
            }];
            draft.end_millis = now();
            self.taker
                .finish(&reservation, &draft, &mut raw)
                .map_err(error)
        };
        if let Err(e) = run() {
            let _ = self.taker.abort(&reservation, &mut raw);
            return Err(e);
        }
        resp.send(200, JSON, ACKNOWLEDGED.as_bytes())
    }
}
