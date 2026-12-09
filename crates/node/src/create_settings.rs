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

const READ: [&str; 14] = [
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
    READ.contains(&key) || crate::core_settings::accepts(key)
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
        .filter(|key| !READ.contains(key) && !crate::core_settings::accepts(key) && !own(key))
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
                Ok(_) => {
                    return Err(refuse(
                        501,
                        "unsupported_index_option",
                        // ALLOC: error path; one message.
                        format!(
                            "{key} [{value}] is not supported yet: an index kept on node disks needs the quorum write log and EBS-only repair"
                        ),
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
                if !crate::core_settings::check(key, value)? {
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
mod tests {
    use super::*;

    fn given(pairs: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Some((*v).to_owned())))
            .collect()
    }

    #[test]
    fn the_three_are_kept_sorted_and_a_null_is_dropped() {
        let mut set = given(&[(ROUTING_SHARDS, "8"), (REFRESH_INTERVAL, "5s")]);
        set.push((PARTITION_SIZE.to_owned(), None));
        let kept = checked(&set, 4, false, false).expect("valid");
        assert_eq!(
            kept,
            vec![
                (ROUTING_SHARDS.to_owned(), "8".to_owned()),
                (REFRESH_INTERVAL.to_owned(), "5s".to_owned()),
            ]
        );
    }

    #[test]
    fn a_split_size_is_a_whole_number_of_bytes_from_a_kibibyte() {
        for good in ["1024", "32212254720"] {
            assert!(
                checked(&given(&[(SPLIT_MAX_UNIT_BYTES, good)]), 1, false, false).is_ok(),
                "{good}"
            );
        }
        for bad in ["1023", "-1", "30gb", ""] {
            assert!(
                checked(&given(&[(SPLIT_MAX_UNIT_BYTES, bad)]), 1, false, false).is_err(),
                "{bad}"
            );
        }
        #[cfg(feature = "writer")]
        {
            let setting = crate::writer::INDEX_SPLIT_MAX_UNIT_BYTES;
            assert_eq!(setting.key(), SPLIT_MAX_UNIT_BYTES);
            assert!(setting.parse("1023").is_err() && setting.parse("1024").is_ok());
        }
    }

    #[test]
    fn a_refresh_interval_is_a_time_value_or_minus_one() {
        for good in ["1s", "500ms", "0", "-1"] {
            assert!(
                checked(&given(&[(REFRESH_INTERVAL, good)]), 1, false, false).is_ok(),
                "{good}"
            );
        }
        for bad in ["fast", "1", "-2", "1.5s", ""] {
            assert!(
                checked(&given(&[(REFRESH_INTERVAL, bad)]), 1, false, false).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_index_effort_is_a_dynamic_positive_signed_integer() {
        assert!(is_known(KNN_EF_SEARCH));
        assert!(!is_static(KNN_EF_SEARCH));
        for value in ["2", "02", "+2", "100", "2147483647"] {
            let kept = checked(&given(&[(KNN_EF_SEARCH, value)]), 1, false, false).unwrap();
            assert_eq!(kept[0].1, value);
        }
        for value in ["1", "-2", "2.5", " 1024 ", "2147483648"] {
            assert!(checked(&given(&[(KNN_EF_SEARCH, value)]), 1, false, false).is_err());
        }
    }

    #[test]
    fn the_percolator_text_mode_is_true_or_false_and_static() {
        for v in ["true", "false"] {
            let got = checked(&given(&[(PERCOLATOR_UNMAPPED_AS_TEXT, v)]), 1, false, false);
            assert_eq!(got.expect("kept").len(), 1, "{v}");
        }
        assert!(
            checked(
                &given(&[(PERCOLATOR_UNMAPPED_AS_TEXT, "yes")]),
                1,
                false,
                false
            )
            .is_err()
        );
        assert!(is_known(PERCOLATOR_UNMAPPED_AS_TEXT) && is_static(PERCOLATOR_UNMAPPED_AS_TEXT));
        #[cfg(feature = "reader")]
        assert_eq!(
            PERCOLATOR_UNMAPPED_AS_TEXT,
            oss_reader::unmapped::MAP_UNMAPPED_AS_TEXT
        );
    }

    #[test]
    fn the_partition_size_is_below_the_shard_count_or_one_for_one_shard() {
        let size =
            |n: &str, shards| checked(&given(&[(PARTITION_SIZE, n)]), shards, false, false).is_ok();
        assert!(size("1", 1) && !size("2", 1) && !size("0", 1));
        assert!(size("1", 4) && size("3", 4) && !size("4", 4) && !size("0", 4));
        assert!(!size("x", 4));
    }

    #[test]
    fn the_routing_shards_are_a_multiple_of_the_shard_count() {
        let routing =
            |n: &str, shards| checked(&given(&[(ROUTING_SHARDS, n)]), shards, false, false).is_ok();
        assert!(routing("4", 4) && routing("8", 4) && routing("1024", 4));
        assert!(!routing("2", 4) && !routing("6", 4) && !routing("0", 4) && !routing("x", 4));
    }

    #[test]
    fn other_keys_are_refused_together_sorted_and_own_keys_pass() {
        let set = given(&[
            ("index.blocks.write", "x"),
            ("index.b", "1"),
            ("own", "1"),
            (REFRESH_INTERVAL, "1s"),
        ]);
        let err = refuse_others(&set, |k| k == "own").expect_err("refused");
        assert_eq!(err.status(), 501);
        assert!(
            err.as_exception()
                .expect("a body")
                .reason()
                .contains("settings [index.b, index.blocks.write]"),
            "{err:?}"
        );
        assert!(refuse_others(&given(&[("own", "1")]), |k| k == "own").is_ok());
    }

    // docs/specs/ebs-opt-in AC-1, AC-2, AC-4
    #[test]
    fn the_storage_mode_is_hybrid_until_ebs_is_built_and_the_gate_takes_three_modes() {
        let kept = checked(&given(&[(STORAGE_MODE, "hybrid")]), 1, false, false).expect("hybrid");
        assert_eq!(kept, vec![(STORAGE_MODE.to_owned(), "hybrid".to_owned())]);
        let ebs = checked(&given(&[(STORAGE_MODE, "ebs")]), 1, false, false).expect_err("ebs");
        let x = ebs.as_exception().expect("exception");
        assert_eq!((ebs.status(), x.kind()), (501, "unsupported_index_option"));
        assert!(
            x.reason().contains("quorum write log and EBS-only repair"),
            "{}",
            x.reason()
        );
        let bad = checked(&given(&[(STORAGE_MODE, "tape")]), 1, false, false).expect_err("tape");
        assert_eq!(bad.status(), 400);
        assert!(is_static(STORAGE_MODE), "set at create only");
        // docs/specs/hybrid-quorum-log AC-1
        for log in ["s3", "quorum"] {
            let kept = checked(&given(&[(WRITE_LOG, log)]), 1, false, false).expect(log);
            assert_eq!(kept, vec![(WRITE_LOG.to_owned(), log.to_owned())]);
        }
        let tape = checked(&given(&[(WRITE_LOG, "tape")]), 1, false, false).expect_err("tape");
        assert_eq!(tape.status(), 400);
        assert!(is_static(WRITE_LOG), "set at create only");
        for mode in ["off", "observe", "enforce"] {
            assert!(
                checked(&given(&[(COPIES_PUBLISH_GATE, mode)]), 1, false, false).is_ok(),
                "{mode}"
            );
        }
        let bad = checked(&given(&[(COPIES_PUBLISH_GATE, "on")]), 1, false, false).expect_err("on");
        assert_eq!(bad.status(), 400);
        assert!(!is_static(COPIES_PUBLISH_GATE), "dynamic");
        assert!(checked(&given(&[(COPIES_SPARE, "2")]), 1, false, false).is_ok());
        let bad = checked(&given(&[(COPIES_SPARE, "3")]), 1, false, false).expect_err("3");
        assert_eq!(bad.status(), 400);
        assert!(!is_static(COPIES_SPARE), "dynamic");
        assert!(
            refuse_others(&given(&[("index.remote_store.enabled", "false")]), |_| {
                false
            })
            .is_err()
        );
    }
}
