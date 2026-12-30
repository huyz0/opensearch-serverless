//! A restore's `index_settings` and `ignore_index_settings` applied to the
//! settings an index was captured with, checked before anything is written.

use oss_coordinator::snapshot_restore_settings::SettingsChange;
use oss_rest::RestError;

use crate::create_settings::{checked, refuse_others};
use crate::route_util::refused;

/// The settings an index of `shards` is restored with: `captured` changed as
/// `change` says. A request that names neither key returns `captured`
/// untouched, so its descriptor bytes are the same as before the keys existed.
///
/// # Errors
///
/// A fixed setting named, a key this node does not read (501), a value that
/// does not check (400), captured settings that are not flat text, or
/// settings that would keep the index off the object store (501: the `ebs`
/// storage mode is not accepted yet, docs/specs/ebs-opt-in).
pub(crate) fn apply(
    change: &SettingsChange,
    captured: Option<Vec<u8>>,
    shards: u32,
) -> Result<Option<Vec<u8>>, RestError> {
    // A restored follower is no follower: its mark goes.
    let captured = crate::settings_route::drop_follower_mark(captured);
    let restored = if change.is_empty() {
        captured
    } else {
        refuse_others(&change.set, |_| false)?;
        checked(&change.set, shards, false, false)?;
        Some(change.merge(captured.as_deref()).map_err(refused)?)
    };
    if restored
        .as_deref()
        .is_some_and(|settings| !oss_format::EngineCaps::of_settings(settings).segments_in_bucket)
    {
        return Err(RestError::exception(
            501,
            oss_rest::Exception::new(
                "unsupported_index_option",
                "index.serverless.storage.mode other than [hybrid] is not supported yet on a restore: restore with \"index_settings\": {\"index.serverless.storage.mode\": \"hybrid\"} to keep the restored index in the object store",
            ),
        ));
    }
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restored_follower_is_no_follower() {
        let unchanged = SettingsChange {
            set: Vec::new(),
            ignore: Vec::new(),
        };
        let follower = br#"{"index.blocks.write":"true","index.plugins.replication.follower.leader_index":"east:one"}"#;
        let restored = apply(&unchanged, Some(follower.to_vec()), 1)
            .expect("restored")
            .expect("settings");
        let text = String::from_utf8(restored).unwrap();
        assert!(!text.contains("follower.leader_index"), "{text}");
        assert!(text.contains("index.blocks.write"), "{text}");
    }

    // docs/specs/ebs-opt-in: a snapshot taken by another build may carry
    // the mode; this build takes none of an `ebs` index.
    #[test]
    fn a_captured_storage_mode_other_than_hybrid_is_refused() {
        let unchanged = SettingsChange {
            set: Vec::new(),
            ignore: Vec::new(),
        };
        let ebs = br#"{"index.serverless.storage.mode":"ebs"}"#.to_vec();
        let refused = apply(&unchanged, Some(ebs.clone()), 1).expect_err("ebs");
        assert_eq!(refused.status(), 501);
        let refresh = SettingsChange {
            set: vec![("index.refresh_interval".to_owned(), Some("7s".to_owned()))],
            ignore: Vec::new(),
        };
        assert!(apply(&refresh, Some(ebs), 1).is_err(), "nor merged");
        let plain = br#"{"index.serverless.storage.mode":"hybrid"}"#.to_vec();
        assert!(apply(&unchanged, Some(plain), 1).is_ok());
        let damaged = br#"{"index.serverless.storage.mode":"ebs""#.to_vec();
        assert!(
            apply(&unchanged, Some(damaged), 1).is_err(),
            "damaged, naming it"
        );
        let other = br#"{"index.refresh_interval":"1s""#.to_vec();
        assert!(
            apply(&unchanged, Some(other), 1).is_ok(),
            "damaged, not naming it"
        );
    }

    // docs/specs/ebs-accept AC-1: a restore into `ebs` stays 501.
    #[test]
    fn a_restore_setting_the_storage_mode_to_ebs_is_refused() {
        let into = SettingsChange {
            set: vec![(
                "index.serverless.storage.mode".to_owned(),
                Some("ebs".to_owned()),
            )],
            ignore: Vec::new(),
        };
        let plain = br#"{"index.refresh_interval":"1s"}"#.to_vec();
        let refused = apply(&into, Some(plain), 1).expect_err("into ebs");
        assert_eq!(refused.status(), 501);
        assert_eq!(
            apply(&into, None, 1).expect_err("none captured").status(),
            501
        );
    }
}
