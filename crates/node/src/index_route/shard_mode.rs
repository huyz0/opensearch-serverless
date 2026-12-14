//! The shard mode a create asks for: taken out of the settings, checked as
//! the Java checks it, and turned into the descriptor's unit layout.

use oss_rest::RestError;

/// Whether `key` is a setting a create takes beside the ones it stores: a
/// bucket or cost setting, or the shard mode.
pub(super) fn is_create_key(key: &str) -> bool {
    super::is_bucket_key(key)
        || key == oss_format::ShardMode::SETTING
        || super::analysis::is_custom_analysis_key(key)
}

/// The shard mode a create asks for, taken out of `settings` (the
/// descriptor holds it as its layout, never as a setting), refused as the
/// Java refuses a value that names no mode, or a mode beside a routing
/// partition, which a unit layout does not have.
pub(super) fn shard_mode(
    settings: &mut Vec<(String, Option<String>)>,
) -> Result<Option<oss_format::ShardMode>, RestError> {
    let key = oss_format::ShardMode::SETTING;
    let Some(at) = settings.iter().position(|(k, _)| k == key) else {
        return Ok(None);
    };
    let (_, value) = settings.remove(at);
    let Some(value) = value else {
        return Ok(None);
    };
    let mode = oss_format::ShardMode::parse(&value).ok_or_else(|| {
        // ALLOC: error path; one message.
        super::refuse(
            400,
            "illegal_argument_exception",
            format!("[{key}] must be [fixed] or [adaptive], got [{value}]"),
        )
    })?;
    let partition = crate::create_settings::PARTITION_SIZE;
    if settings
        .iter()
        .any(|(k, v)| k == partition && v.as_deref().is_some_and(|v| v.trim() != "1"))
    {
        return Err(super::refuse(
            400,
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "[{key}] cannot be set with [{partition}]: a unit layout has no routing partitions"
            ),
        ));
    }
    Ok(Some(mode))
}

/// The layout record a create of `declared` shards writes for `mode`, and the
/// descriptor's shard count: the layout's slots, as the Java's `withLayout`
/// writes them; no bytes and `declared` for an index without a mode.
pub(super) fn initial(
    mode: Option<oss_format::ShardMode>,
    declared: u32,
) -> Result<(Vec<u8>, u32), RestError> {
    let Some(mode) = mode else {
        return Ok((Vec::new(), declared));
    };
    let layout = oss_cluster::routing::UnitLayout::initial(mode, declared)
        .map_err(|e| super::refuse(400, "illegal_argument_exception", e.to_string()))?;
    // ALLOC: one layout record a moded create: a unit is written in at most
    // 70 bytes (two 16-digit hex hashes and an id), so 128 bytes and 80 a
    // unit hold it; at most 4,096 units, under MAX_UNIT_LAYOUT_BYTES.
    let bound = layout
        .unit_count()
        .saturating_mul(80)
        .saturating_add(128)
        .min(oss_format::MAX_UNIT_LAYOUT_BYTES);
    let mut buf = vec![0u8; bound];
    let n = layout
        .to_record()
        .write(&mut buf)
        .map_err(|e| super::refuse(500, "index_create_failure", e.to_string()))?;
    buf.truncate(n);
    Ok((buf, layout.next_unit_id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_format::{ShardMode, UnitLayoutRecord};

    fn given(pairs: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Some((*v).to_owned())))
            .collect()
    }

    #[test]
    fn the_mode_is_taken_out_and_checked() {
        let mut settings = given(&[(ShardMode::SETTING, " ADAPTIVE "), ("index.codec", "x")]);
        assert_eq!(
            shard_mode(&mut settings).unwrap(),
            Some(ShardMode::Adaptive)
        );
        assert_eq!(settings, given(&[("index.codec", "x")]));
        assert_eq!(shard_mode(&mut settings).unwrap(), None);
        let mut nulled = vec![(ShardMode::SETTING.to_owned(), None)];
        assert_eq!(shard_mode(&mut nulled).unwrap(), None);
        assert!(nulled.is_empty());
        assert!(shard_mode(&mut given(&[(ShardMode::SETTING, "bogus")])).is_err());
        let partitioned = &[
            (ShardMode::SETTING, "fixed"),
            (crate::create_settings::PARTITION_SIZE, "2"),
        ];
        assert!(shard_mode(&mut given(partitioned)).is_err());
        let one = &[
            (ShardMode::SETTING, "fixed"),
            (crate::create_settings::PARTITION_SIZE, "1"),
        ];
        assert_eq!(shard_mode(&mut given(one)).unwrap(), Some(ShardMode::Fixed));
        assert!(is_create_key(ShardMode::SETTING) && !is_create_key("index.codec"));
    }

    #[test]
    fn the_initial_layout_and_its_slots_are_the_javas() {
        assert_eq!(initial(None, 7).unwrap(), (Vec::new(), 7));
        let (bytes, slots) = initial(Some(ShardMode::Adaptive), 5).unwrap();
        assert_eq!(slots, 1);
        let record = UnitLayoutRecord::parse(&bytes).unwrap();
        assert_eq!((record.declared_shards, record.units.len()), (5, 1));
        // The largest fixed index fits the bound the buffer is sized by.
        let (bytes, slots) = initial(Some(ShardMode::Fixed), 4_096).unwrap();
        assert_eq!(slots, 4_096);
        assert_eq!(UnitLayoutRecord::parse(&bytes).unwrap().units.len(), 4_096);
    }
}
