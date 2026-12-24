//! Which log an index's writes are acknowledged on, read from its
//! descriptor's settings (docs/specs/hybrid-quorum-log).

use oss_rest::RestError;
use oss_writer::mapping::json::{Json, parse};

use crate::descriptor_routes::{off_hybrid, value_of};

/// Whether an index's writes go to the node's quorum write log: any
/// storage mode but `hybrid` (its copies are its durability), or a
/// `hybrid` index whose `index.serverless.write_log` is `quorum`
/// (docs/specs/hybrid-quorum-log). Only the text `quorum` counts: a create
/// refuses any other value, so every node reads a stored one alike.
pub(crate) fn quorum_logged(settings: &[(String, Json)]) -> bool {
    off_hybrid(settings)
        || value_of(settings, crate::copies_setting::WRITE_LOG.key())
            .is_some_and(|v| matches!(v, Json::Str(text) if text.trim() == "quorum"))
}

/// [`quorum_logged`] of a descriptor's settings JSON, the mode judged as
/// every reader judges it (`oss_format::EngineCaps`); any unparseable
/// settings count as quorum-logged, so the opener fails closed.
pub(crate) fn storage_quorum_logged(settings: &[u8]) -> bool {
    oss_format::EngineCaps::of_settings(settings).quorum_log
        || match parse(settings) {
            Ok(Json::Obj(members)) => quorum_logged(&members),
            _ => !settings.is_empty(),
        }
}

/// Refuses with 501 a create naming `index.serverless.write_log: quorum`
/// on a fleet that writes no quorum write log (`quorum_writes` false): no
/// writer could open the index (docs/specs/hybrid-quorum-log).
pub(crate) fn refuse_quorum_log(
    read: &[(String, String)],
    quorum_writes: bool,
) -> Result<(), RestError> {
    if quorum_writes
        || !read
            .iter()
            .any(|(k, v)| k == crate::copies_setting::WRITE_LOG.key() && v == "quorum")
    {
        return Ok(());
    }
    Err(RestError::exception(
        501,
        oss_rest::Exception::new(
            "unsupported_index_option",
            "index.serverless.write_log [quorum] needs the quorum write log on (serverless.wal.node_log.quorum.enabled)",
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/hybrid-quorum-log AC-1
    #[test]
    fn a_create_names_the_quorum_log_only_where_the_fleet_writes_one() {
        let key = crate::copies_setting::WRITE_LOG.key().to_owned();
        let quorum = vec![(key.clone(), "quorum".to_owned())];
        let off = refuse_quorum_log(&quorum, false).expect_err("no quorum log");
        assert_eq!(off.status(), 501);
        assert!(refuse_quorum_log(&quorum, true).is_ok());
        assert!(refuse_quorum_log(&[(key, "s3".to_owned())], false).is_ok());
    }

    // docs/specs/hybrid-quorum-log AC-1
    #[test]
    fn the_write_log_takes_s3_or_quorum_at_create_only() {
        use crate::create_settings::{WRITE_LOG, checked, is_static};
        let given = |v: &str| vec![(WRITE_LOG.to_owned(), Some(v.to_owned()))];
        for log in ["s3", "quorum"] {
            let kept = checked(&given(log), 1, false, false).expect(log);
            assert_eq!(kept, vec![(WRITE_LOG.to_owned(), log.to_owned())]);
        }
        let tape = checked(&given("tape"), 1, false, false).expect_err("tape");
        assert_eq!(tape.status(), 400);
        assert!(is_static(WRITE_LOG), "set at create only");
    }
}
