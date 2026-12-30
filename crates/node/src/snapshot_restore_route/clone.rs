//! A bounded independent copy of one immutable shard commit. Use the
//! restore publication protocol so a partial copy cannot serve traffic.
use super::*;
use crate::snapshot_take_route::captured;
use oss_format::RestoreShard;

const MAX_BYTES: u64 = 16 << 20;
const MAX_FILES: usize = 16;
const REGISTER: usize = 256 << 10;

pub(super) fn routes(
    mut router: Router,
    service: &Arc<SnapshotRestoreService>,
) -> Result<Router, RouteError> {
    for method in [Method::Put, Method::Post] {
        let service = Arc::clone(service);
        router = router.route(
            method,
            "/{index}/_clone/{target}",
            &["max_copy_bytes", "timeout", "cluster_manager_timeout"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.clone_index(req, resp),
        )?;
    }
    Ok(router)
}

impl SnapshotRestoreService {
    fn clone_index(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        crate::route_util::catalog_page::unscoped(req)?;
        if !self.enabled {
            return Err(refused(restore_disabled()));
        }
        read_body(req, 0, "index clone accepts no overrides")?;
        let limit = req
            .param("max_copy_bytes")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|n| *n <= MAX_BYTES)
            .ok_or_else(|| {
                RestError::illegal_argument("max_copy_bytes is required and cannot exceed 16777216")
            })?;
        let target = Target {
            source: req.path_param("index").unwrap_or_default().into_owned(),
            target: req.path_param("target").unwrap_or_default().into_owned(),
        };
        if target.source.starts_with('.')
            || target.target.starts_with('.')
            || validate_index_or_alias(&target.source).is_err()
        {
            return Err(RestError::illegal_argument(
                "expected ordinary concrete index names",
            ));
        }
        // The router places the path's source; the target is placed here.
        super::placed_here(req, [target.target.as_str()])?;
        let chunk = self.chunk_bytes.clamp(1 << 20, 4 << 20);
        req.body().reserve(
            (16usize << 20)
                .saturating_add(chunk.saturating_mul(2))
                .saturating_add(self.deletes.remove_bytes()),
        )?;
        // ALLOC: bounded descriptor, commit and decode scratch, plus copy buffers.
        let mut buf = vec![0; REGISTER];
        self.check_target(&target, &mut buf)?;
        let taker = self
            .registers
            .snapshot_taker(Arc::clone(&self.store), &self.base);
        let name = &target.source;
        let first = self
            .descriptors
            .resolve(name, &mut buf)
            .map_err(|e| unavailable(&e))?;
        let revision = first.generation;
        let oss_meta::Target::Index(record) = first.target else {
            return Err(crate::get_route::index_not_found(name));
        };
        if record.number_of_shards != 1
            || record.unit_layout.is_some()
            || record.bucket.is_some()
            || !oss_format::EngineCaps::of(&record).segments_in_bucket
        {
            return Err(RestError::illegal_argument(
                "clone requires one unbucketed object-store shard without unit routing",
            ));
        }
        crate::metadata_block::check_settings(name, record.settings)?;
        if !crate::metadata_block::holds_block(record.settings, "index.blocks.write") {
            return Err(refuse(
                409,
                "cluster_block_exception",
                "set index.blocks.write before cloning",
            ));
        }
        let info = taker
            .describe(&self.descriptors, name, &mut buf)
            .map_err(|e| captured(e, name))?;
        let commit = taker
            .capture_shard(&info, 0, &mut buf)
            .map_err(|e| captured(e, name))?;
        if commit.files.len() > MAX_FILES {
            return Err(RestError::illegal_argument("clone supports up to 16 files"));
        }
        let mut bytes = 0u64;
        for (file, _) in &commit.files {
            let length = commit
                .lengths
                .iter()
                .find(|(n, _)| n == file)
                .map(|(_, len)| *len)
                .ok_or_else(|| {
                    RestError::illegal_argument("clone requires recorded file lengths")
                })?;
            bytes = bytes
                .checked_add(length)
                .filter(|n| *n <= limit)
                .ok_or_else(|| RestError::illegal_argument("commit exceeds max_copy_bytes"))?;
        }
        let latest = self
            .descriptors
            .resolve(name, &mut buf)
            .map_err(|e| unavailable(&e))?;
        if latest.generation != revision
            || !matches!(latest.target,oss_meta::Target::Index(r) if r.uuid==info.uuid)
        {
            return Err(refuse(
                409,
                "version_conflict_engine_exception",
                "clone source changed",
            ));
        }
        // ALLOC: one captured shard, at most MAX_FILES entries.
        let source = RestoreIndex {
            name: info.name,
            uuid: info.uuid,
            number_of_shards: 1,
            mapping: info.mapping,
            // A clone of a follower is no follower: its mark goes.
            settings: crate::settings_route::drop_follower_mark(info.settings),
            shards: vec![RestoreShard {
                shard: 0,
                term: commit.term,
                files: commit.files,
                lengths: commit.lengths,
            }],
            aliases: Vec::new(),
            aliases_truncated: false,
            failed_shards: Vec::new(),
        };
        let uuid = new_id().map_err(|e| unavailable(&e))?;
        let now = i64::try_from((self.clock)()).unwrap_or(i64::MAX);
        // ALLOC: two reserved streaming buffers, independent of copy length.
        let mut buffers = CopyBuffers {
            read: &mut vec![0; chunk],
            write: &mut vec![0; chunk],
        };
        if let Err(failure) = self.restorer.restore_index(
            &self.descriptors,
            &source,
            &target.target,
            &uuid,
            now,
            &mut buf,
            &mut buffers,
        ) {
            let _ = self.deletes.remove(&target.target, &uuid);
            return Err(restore_failed(failure, &target.target));
        }
        // ALLOC: a bounded target name and fixed counters.
        let result = serde_json::json!({"index":target.target,"acknowledged":true,"shards_acknowledged":false,"copied_bytes":bytes});
        resp.send(200, JSON, result.to_string().as_bytes())
    }
}
