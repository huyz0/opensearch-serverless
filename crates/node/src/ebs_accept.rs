//! Whether a create may make an `ebs` index (docs/specs/ebs-accept): the
//! cluster switch `serverless.storage.ebs.enabled` is on, and every live
//! node's lease says its build serves `ebs` indices. A Java node or an
//! older Rust build would serve such an index from an object store that
//! does not hold its segments, so one of them alive refuses the create.
//! The leases are the ones the node's lease thread last saw: no request.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_format::NodeLease;

use crate::copies_setting::EBS_MIN_COPIES;
use crate::writer::LiveLeases;

/// What a create checks before it makes an `ebs` index.
#[derive(Clone)]
pub struct EbsAccept {
    switch: Arc<AtomicBool>,
    fleet: Option<Arc<LiveLeases>>,
}

impl EbsAccept {
    /// Follows `switch` and judges the members `fleet` last saw; with no
    /// fleet, nothing is accepted.
    #[must_use]
    pub fn new(switch: Arc<AtomicBool>, fleet: Option<Arc<LiveLeases>>) -> Self {
        Self { switch, fleet }
    }

    /// Ok when an `ebs` index may be created now; else why not.
    ///
    /// # Errors
    ///
    /// The reason, for the refusal's message.
    pub fn check(&self) -> Result<(), String> {
        let live = self.fleet.as_ref().map(|f| f.get());
        refusal(
            self.switch.load(Ordering::Relaxed),
            live.as_deref().unwrap_or_default(),
        )
        .map_or(Ok(()), Err)
    }
}

/// Why `live` under the switch `on` refuses an `ebs` index, or `None`.
pub(crate) fn refusal(on: bool, live: &[NodeLease]) -> Option<String> {
    if !on {
        // ALLOC: refusal path; one message.
        return Some("serverless.storage.ebs.enabled is false".to_owned());
    }
    if live.is_empty() {
        // ALLOC: refusal path; one message.
        return Some("this node has not read the members yet".to_owned());
    }
    live.iter().find(|l| !l.caps.ebs).map(|l| {
        // ALLOC: refusal path; one message.
        format!(
            "node [{}] (build [{}]) does not serve ebs indices",
            l.node_id,
            l.version.as_deref().unwrap_or("unknown")
        )
    })
}

/// Why `index.serverless.copies.min` set to `value` may not stand on an
/// `ebs` index, or `None`: a count under [`EBS_MIN_COPIES`] is refused, a
/// reset (`None`) or a count that does not parse is left to the setting's
/// own check.
#[must_use]
pub fn copies_refusal(value: Option<&str>) -> Option<String> {
    let count = crate::copies_setting::INDEX_MIN_COPIES
        .parse(value?.trim())
        .ok()?;
    (usize::try_from(count).unwrap_or(0) < EBS_MIN_COPIES).then(|| {
        // ALLOC: refusal path; one message.
        format!(
            "an ebs index needs {} [{EBS_MIN_COPIES}] or more, not [{count}]",
            crate::copies_setting::INDEX_MIN_COPIES.key()
        )
    })
}

/// Refuses with 400 a create or settings update that sets
/// `index.serverless.copies.min` under [`EBS_MIN_COPIES`] on an index on
/// node disks (`on_disks`); any other index checks nothing.
///
/// # Errors
///
/// The refusal, as `illegal_argument_exception`.
pub fn refuse_copies(
    on_disks: bool,
    requested: &[(String, Option<String>)],
) -> Result<(), oss_rest::RestError> {
    if !on_disks {
        return Ok(());
    }
    let key = crate::copies_setting::INDEX_MIN_COPIES.key();
    match requested
        .iter()
        .filter(|(k, _)| k == key)
        .find_map(|(_, v)| copies_refusal(v.as_deref()))
    {
        Some(why) => Err(crate::route_util::refuse(
            400,
            "illegal_argument_exception",
            why,
        )),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(id: &str, ebs: bool) -> NodeLease {
        let mut l = NodeLease::new(id, "e", "127.0.0.1:1", 0);
        l.caps.ebs = ebs;
        l
    }

    // docs/specs/ebs-accept AC-1, AC-2
    #[test]
    fn the_switch_and_every_live_node_must_serve_ebs() {
        let fleet = [lease("a", true), lease("b", true)];
        assert_eq!(refusal(true, &fleet), None);
        let off = refusal(false, &fleet).expect("off");
        assert!(off.contains("serverless.storage.ebs.enabled"), "{off}");
        assert!(refusal(true, &[]).is_some(), "no members read yet");
        let mut java = lease("j", false);
        java.version = Some("3.1.0".to_owned());
        let mixed = [lease("a", true), java];
        let why = refusal(true, &mixed).expect("mixed");
        assert!(why.contains("[j]") && why.contains("[3.1.0]"), "{why}");
    }

    // docs/specs/ebs-accept AC-1, AC-2
    #[test]
    fn a_check_follows_the_switch_and_the_last_members_seen() {
        let switch = Arc::new(AtomicBool::new(false));
        let fleet = Arc::new(LiveLeases::default());
        let accept = EbsAccept::new(Arc::clone(&switch), Some(Arc::clone(&fleet)));
        fleet.set(vec![lease("a", true)].into());
        assert!(accept.check().is_err(), "off");
        switch.store(true, Ordering::Relaxed);
        assert!(accept.check().is_ok());
        fleet.set(vec![lease("a", true), lease("b", false)].into());
        assert!(accept.check().is_err(), "an old node joined");
        assert!(EbsAccept::new(switch, None).check().is_err(), "no fleet");
    }

    // docs/specs/ebs-accept AC-4
    #[test]
    fn a_count_under_two_is_refused() {
        assert!(copies_refusal(Some("1")).is_some());
        assert!(copies_refusal(Some(" 1 ")).is_some());
        assert_eq!(copies_refusal(Some("2")), None);
        assert_eq!(copies_refusal(None), None, "a reset");
        assert_eq!(copies_refusal(Some("x")), None, "the setting's own check");
        assert!(
            refuse_copies(
                false,
                &[("index.serverless.copies.min".into(), Some("1".into()))]
            )
            .is_ok()
        );
        assert!(
            refuse_copies(
                true,
                &[("index.serverless.copies.min".into(), Some("1".into()))]
            )
            .is_err()
        );
    }
}
