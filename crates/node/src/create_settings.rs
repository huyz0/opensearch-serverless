//! The index settings a create may carry: the ones the node reads from the
//! descriptor and the core ones it only stores ([`crate::core_settings`]),
//! checked, and a refusal naming any other key.

use oss_rest::{Exception, RestError};

use oss_format::KNN_EF_SEARCH;
pub(crate) use oss_format::{ROUTING_SHARDS, SHARED_ROUTING_SHARDS};

use crate::time_value::time_millis;

/// `index.refresh_interval`: how long a write may wait to be published.
pub(crate) const REFRESH_INTERVAL: &str = "index.refresh_interval";
/// `index.routing_partition_size`: the shards one routing value spreads over.
pub(crate) const PARTITION_SIZE: &str = "index.routing_partition_size";
/// `index.default_pipeline`: the pipeline a write that names none runs.
pub(crate) const DEFAULT_PIPELINE: &str = "index.default_pipeline";
/// `index.final_pipeline`: the pipeline every write runs last.
pub(crate) const FINAL_PIPELINE: &str = "index.final_pipeline";

/// `index.search.default_pipeline`: the pipeline a search that names none runs.
pub(crate) const SEARCH_DEFAULT_PIPELINE: &str = "index.search.default_pipeline";

/// `index.knn`: whether a `knn_vector` field may carry a method (the k-NN
/// plugin's setting, final once the index exists).
pub(crate) const KNN: &str = "index.knn";
/// `index.serverless.split.max_unit_bytes`: the published bytes past which a
/// unit of an adaptive index splits, read by the writer's split trigger.
pub(crate) const SPLIT_MAX_UNIT_BYTES: &str = "index.serverless.split.max_unit_bytes";

/// `index.percolator.map_unmapped_fields_as_text`: whether a stored
/// percolator query reads a field the mapping lacks as text, read when a
/// shard opens.
pub(crate) const PERCOLATOR_UNMAPPED_AS_TEXT: &str = "index.percolator.map_unmapped_fields_as_text";

/// `index.serverless.copies.min`: the copies an index's commits need in
/// EBS mode (docs/specs/ebs-settings).
pub(crate) const COPIES_MIN: &str = "index.serverless.copies.min";

/// `index.serverless.copies.spare`: the warm spares an index's commits ask
/// (docs/specs/ebs-recopy-time).
pub(crate) const COPIES_SPARE: &str = "index.serverless.copies.spare";

/// `index.serverless.storage.mode`: hybrid or ebs, final
/// (docs/specs/ebs-opt-in).
pub(crate) const STORAGE_MODE: &str = "index.serverless.storage.mode";

/// `index.serverless.write_log`: s3 or quorum, final
/// (docs/specs/hybrid-quorum-log).
pub(crate) const WRITE_LOG: &str = "index.serverless.write_log";

/// `index.serverless.copies.publish_gate`: the index's own gate mode.
pub(crate) const COPIES_PUBLISH_GATE: &str = "index.serverless.copies.publish_gate";

/// The least [`SPLIT_MAX_UNIT_BYTES`] takes.
const SPLIT_MIN_UNIT_BYTES: u64 = 1 << 10;

const READ: [&str; 15] = [
    KNN,
    KNN_EF_SEARCH,
    PERCOLATOR_UNMAPPED_AS_TEXT,
    REFRESH_INTERVAL,
    PARTITION_SIZE,
    ROUTING_SHARDS,
    DEFAULT_PIPELINE,
    FINAL_PIPELINE,
    SEARCH_DEFAULT_PIPELINE,
    SPLIT_MAX_UNIT_BYTES,
    COPIES_MIN,
    COPIES_SPARE,
    STORAGE_MODE,
    WRITE_LOG,
    COPIES_PUBLISH_GATE,
];

/// Records stock's implicit routing count on an ordinary multi-shard create.
pub(crate) fn record_routing_default(settings: &mut Vec<(String, String)>, shards: u32) {
    if shards > 1
        && let Err(at) = settings.binary_search_by(|(key, _)| key.as_str().cmp(ROUTING_SHARDS))
    {
        // ALLOC: two settings with the same count in the existing descriptor.
        let count = oss_format::stock_default_routing_shards(shards).to_string();
        settings.insert(at, (ROUTING_SHARDS.to_owned(), count.clone()));
        settings.push((SHARED_ROUTING_SHARDS.to_owned(), count));
        settings.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }
}

/// Whether `key` is a setting a create reads or stores.
pub(crate) fn is_known(key: &str) -> bool {
    READ.contains(&key) || crate::core_settings::accepts(key) || crate::index_merge::accepts(key)
}

/// Whether `key` is a known setting that only a create may set: it is read
/// when a shard opens, or core declares it static.
pub(crate) fn is_static(key: &str) -> bool {
    matches!(
        key,
        KNN | PARTITION_SIZE
            | ROUTING_SHARDS
            | PERCOLATOR_UNMAPPED_AS_TEXT
            | STORAGE_MODE
            | WRITE_LOG
            | "index.codec"
            | "index.queries.cache.enabled"
            | "index.shard.check_on_startup"
    )
}

fn refuse(status: u16, kind: &'static str, reason: impl Into<String>) -> RestError {
    RestError::exception(status, Exception::new(kind, reason))
}

fn bad(reason: String) -> RestError {
    refuse(400, "illegal_argument_exception", reason)
}

/// Refuses, naming every one, the keys of `settings` that are neither read
/// from the descriptor nor `own` (the bucket and cost settings).
pub(crate) fn refuse_others(
    settings: &[(String, Option<String>)],
    own: impl Fn(&str) -> bool,
) -> Result<(), RestError> {
    // ALLOC: the refused keys, bounded by the body.
    let mut others: Vec<&str> = settings
        .iter()
        .map(|(key, _)| key.as_str())
        .filter(|key| !is_known(key) && !own(key))
        .collect();
    if others.is_empty() {
        return Ok(());
    }
    others.sort_unstable();
    Err(refuse(
        501,
        "unsupported_index_option",
        // ALLOC: error path; one message.
        format!(
            "index setting{} [{}] not supported by this node at create yet: create the index, then update its settings",
            if others.len() > 1 { "s" } else { "" },
            others.join(", ")
        ),
    ))
}

/// The checked values of the settings the node reads, for an index of
/// `shards`; a null is dropped. The pipeline settings are accepted when
/// `pipelines` says the node runs them, and the search default when `search`
/// says it runs search pipelines. Sorted by key.
pub(crate) fn checked(
    settings: &[(String, Option<String>)],
    shards: u32,
    pipelines: bool,
    search: bool,
) -> Result<Vec<(String, String)>, RestError> {
    checked_with(settings, shards, pipelines, search, Err(""))
}

/// [`checked`] for a create that may make an `ebs` index: `ebs` is Ok when
/// one is accepted now, else why not (docs/specs/ebs-accept).
pub(crate) fn checked_with(
    settings: &[(String, Option<String>)],
    shards: u32,
    pipelines: bool,
    search: bool,
    ebs: Result<(), &str>,
) -> Result<Vec<(String, String)>, RestError> {
    // ALLOC: one entry a setting given, bounded by the body.
    let mut out: Vec<(String, String)> = Vec::new();
    for (key, value) in settings {
        let Some(raw_value) = value.as_deref() else {
            continue;
        };
        let value = raw_value.trim();
        let key = key.as_str();
        match key {
            REFRESH_INTERVAL => {
                if value != "-1" {
                    time_millis(key, value)?;
                }
            }
            PARTITION_SIZE => {
                let size = whole(key, value)?;
                let fits = if shards == 1 {
                    size == 1
                } else {
                    (1..shards).contains(&size)
                };
                if !fits {
                    return Err(bad(format!(
                        "{key} [{size}] must be at least 1 and less than the number of shards [{shards}] (1 for a one-shard index)"
                    )));
                }
            }
            ROUTING_SHARDS => {
                let routing = whole(key, value)?;
                if routing < shards || routing.checked_rem(shards) != Some(0) {
                    return Err(bad(format!(
                        "{key} [{routing}] must be a multiple of the number of shards [{shards}]"
                    )));
                }
            }
            KNN => {
                knn_flag(value)?;
            }
            KNN_EF_SEARCH => {
                let effort = raw_value.parse::<i32>().map_err(|_| {
                    // ALLOC: error path; one message.
                    bad(format!(
                        "Failed to parse value [{raw_value}] for setting [{key}]"
                    ))
                })?;
                if effort < 2 {
                    // ALLOC: error path; one message.
                    return Err(bad(format!(
                        "Failed to parse value [{raw_value}] for setting [{key}] must be >= 2"
                    )));
                }
            }
            PERCOLATOR_UNMAPPED_AS_TEXT => {
                if !matches!(value, "true" | "false") {
                    return Err(bad(format!(
                        "Failed to parse value [{value}] as only [true] or [false] are allowed."
                    )));
                }
            }
            SPLIT_MAX_UNIT_BYTES => {
                if !value
                    .parse::<i64>()
                    .is_ok_and(|b| u64::try_from(b).is_ok_and(|b| b >= SPLIT_MIN_UNIT_BYTES))
                {
                    return Err(bad(format!(
                        "failed to parse value [{value}] for setting [{key}], must be >= {SPLIT_MIN_UNIT_BYTES}"
                    )));
                }
            }
            COPIES_MIN => {
                if let Err(e) = crate::copies_setting::INDEX_MIN_COPIES.parse(value) {
                    return Err(bad(e.message));
                }
            }
            COPIES_SPARE => {
                if let Err(e) = crate::copies_setting::INDEX_SPARE.parse(value) {
                    return Err(bad(e.message));
                }
            }
            STORAGE_MODE => match crate::copies_setting::STORAGE_MODE.parse(value) {
                Ok("hybrid") => {}
                Ok("ebs") if ebs.is_ok() => {}
                Ok(_) => {
                    return Err(refuse(
                        501,
                        "unsupported_index_option",
                        // ALLOC: error path; one message.
                        match ebs {
                            Err(why) if !why.is_empty() => {
                                format!("{key} [{value}] is refused: {why}")
                            }
                            _ => format!(
                                "{key} [{value}] is not supported yet: an index kept on node disks needs the quorum write log and EBS-only repair"
                            ),
                        },
                    ));
                }
                Err(e) => return Err(bad(e.message)),
            },
            WRITE_LOG => {
                if let Err(e) = crate::copies_setting::WRITE_LOG.parse(value) {
                    return Err(bad(e.message));
                }
            }
            COPIES_PUBLISH_GATE => {
                if let Err(e) = crate::copies_setting::INDEX_PUBLISH_GATE.parse(value) {
                    return Err(bad(e.message));
                }
            }
            DEFAULT_PIPELINE | FINAL_PIPELINE => {
                if !pipelines {
                    return Err(refuse(
                        501,
                        "unsupported_index_option",
                        // ALLOC: error path; one message.
                        format!("{key} is not supported: this node does not run ingest pipelines"),
                    ));
                }
                if value.is_empty() {
                    return Err(bad(format!("{key} must not be empty")));
                }
            }
            SEARCH_DEFAULT_PIPELINE => {
                if !search {
                    return Err(refuse(
                        501,
                        "unsupported_index_option",
                        // ALLOC: error path; one message.
                        format!("{key} is not supported: this node does not run search pipelines"),
                    ));
                }
                if value.is_empty() {
                    return Err(bad(format!("{key} must not be empty")));
                }
            }
            _ => {
                if !crate::core_settings::check(key, value)?
                    && !crate::index_merge::check(key, value)?
                {
                    continue;
                }
            }
        }
        out.push((key.to_owned(), value.to_owned()));
    }
    out.sort();
    Ok(out)
}

/// The value of `index.knn`: `true` or `false`.
pub(crate) fn knn_flag(value: &str) -> Result<bool, RestError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(bad(format!(
            "failed to parse value [{other}] for setting [{KNN}] as a boolean: only [true] or [false] are allowed"
        ))),
    }
}

/// The `index.knn` a create's settings give, if any.
pub(crate) fn knn_of(settings: &[(String, Option<String>)]) -> Result<Option<bool>, RestError> {
    settings
        .iter()
        .find(|(k, _)| k == KNN)
        .and_then(|(_, v)| v.as_deref())
        .map(|v| knn_flag(v.trim()))
        .transpose()
}

fn whole(key: &str, value: &str) -> Result<u32, RestError> {
    value.parse::<u32>().map_err(|_| {
        bad(format!(
            "failed to parse value [{value}] for setting [{key}] as a whole number"
        ))
    })
}

#[cfg(test)]
#[path = "create_settings_tests.rs"]
mod tests;
