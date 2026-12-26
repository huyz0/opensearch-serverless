//! Telling a lost zone from a cut-off observer (spec
//! `docs/specs/zone-loss-takeover`, Z1). An observer stands down when more
//! than 30% of its sampled peers do not answer it, which is also what a lost
//! zone of a three-zone fleet looks like from every survivor. With the
//! relaxation on, an observer whose unanswered peers are all in the
//! suspect's zone, which is not its own, in a fleet of three zones or more,
//! judges instead (whatever their share), and its verdict then needs the
//! suspect's lease to have missed a renewal (`Membership::revoke_missed`)
//! and takes one slot for the whole zone. The suspect's zone-mates among
//! its watchers, left out of the sample, are pinged too and count toward the
//! lost zone, never toward the stand-down share. A minority observer (two
//! zones silent to it), a two-zone fleet and nodes with no zone still stand
//! down.

use oss_cluster::lease::heartbeat::{sample_peers, watchers};
use oss_cluster::lease::verdict::{SAMPLE, stands_down};
use oss_format::NodeLease;

use super::ping::Ping;

/// Sampled peers in the suspect's zone that must not answer for the zone to
/// be judged lost.
const MIN_SILENT_IN_ZONE: usize = 2;

/// What an observer's sample says of itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Standing {
    /// Enough of the sample answered.
    Clear,
    /// Too many did not, all in this zone, the suspect's: judged as lost.
    ZoneDown(String),
    /// Too many did not: this observer may be the one cut off.
    CutOff,
}

/// Pings a sample of peers outside the suspect's ring, ranked under `salt`
/// (a fresh one each judgement samples afresh), and says whether this node
/// may judge `suspect`; `zones` allows [`Standing::ZoneDown`].
pub fn standing(
    ping: &dyn Ping,
    live: &[NodeLease],
    me: &str,
    suspect: &NodeLease,
    zones: bool,
    salt: u64,
) -> Standing {
    let mut exclude = watchers(suspect, live);
    exclude.push(suspect.node_id.clone()); // ALLOC: one id.
    // ALLOC: the sample, at most SAMPLE leases.
    let sample: Vec<&NodeLease> = sample_peers(me, live, &exclude, SAMPLE, salt)
        .iter()
        .filter_map(|id| live.iter().find(|l| &l.node_id == id))
        .collect();
    let my_zone = live
        .iter()
        .find(|l| l.node_id == me)
        .and_then(NodeLease::zone);
    // The suspect's zone-mates among its watchers are left out of the
    // sample, but are evidence of its zone: with the zone verdict on, where
    // the zone could be judged lost (not this node's zone, three zones or
    // more), they are pinged too and count toward a lost zone, not the
    // stand-down share. Two of the three watchers then come from other
    // zones, so this is at most one ping more a judgement.
    let judgeable = suspect.zone().is_some() && my_zone != suspect.zone() && zones_in(live) >= 3;
    // ALLOC: at most WATCHERS leases.
    let mates: Vec<&NodeLease> = if zones && judgeable {
        exclude
            .iter()
            .filter(|id| id.as_str() != me && **id != suspect.node_id)
            .filter_map(|id| live.iter().find(|l| &l.node_id == id))
            .filter(|l| l.zone() == suspect.zone())
            .collect()
    } else {
        Vec::new()
    };
    // ALLOC: the sample and the zone-mates, at most SAMPLE + WATCHERS leases.
    let asked: Vec<&NodeLease> = sample.iter().chain(&mates).copied().collect();
    let answers: Vec<bool> = std::thread::scope(|scope| {
        // ALLOC: one thread and one answer a peer asked, at most SAMPLE + WATCHERS.
        let handles: Vec<_> = asked
            .iter()
            .map(|peer| scope.spawn(|| ping.ping(peer).is_none()))
            .collect(); // ALLOC: one handle a peer asked.
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or(true))
            .collect() // ALLOC: one answer a peer asked.
    });
    let failed = answers.get(..sample.len()).unwrap_or_default();
    let unanswered = failed.iter().filter(|f| **f).count();
    // A suspect whose zone alone explains the silence is judged as that
    // zone's, whether or not the silence passes the stand-down share: its
    // zone's suspects then share one slot instead of spending the cap a
    // node at a time while the share hovers about the threshold.
    if zones
        && answers.iter().any(|f| *f)
        && let Some(zone) = lost_zone(live, my_zone, suspect.zone(), &asked, &answers)
    {
        return Standing::ZoneDown(zone.to_owned());
    }
    if stands_down(sample.len(), unanswered) {
        Standing::CutOff
    } else {
        Standing::Clear
    }
}

/// The suspect's zone when it alone explains the unanswered peers of
/// `asked` (the sample and the suspect's zone-mates among its watchers):
/// every one of them is in it, at least two and most of the asked peers in
/// it did not answer (one or two dead nodes are not a lost zone, and keep
/// the per-node cap), it is not `my_zone`, some asked peer outside it
/// answered, and the live fleet spans three zones or more.
pub fn lost_zone<'a>(
    live: &[NodeLease],
    my_zone: Option<&str>,
    suspect_zone: Option<&'a str>,
    asked: &[&NodeLease],
    failed: &[bool],
) -> Option<&'a str> {
    let zone = suspect_zone?;
    if my_zone? == zone || zones_in(live) < 3 {
        return None;
    }
    let (mut answered_outside, mut inside, mut silent_inside) = (false, 0_usize, 0_usize);
    for (peer, failed) in asked.iter().zip(failed) {
        if peer.zone() != Some(zone) {
            if *failed {
                return None;
            }
            answered_outside = true;
        } else {
            inside = inside.saturating_add(1);
            silent_inside = silent_inside.saturating_add(usize::from(*failed));
        }
    }
    let most = silent_inside >= MIN_SILENT_IN_ZONE && silent_inside.saturating_mul(2) > inside;
    (answered_outside && most).then_some(zone)
}

/// How many distinct zones the live leases name, counting up to 3.
fn zones_in(live: &[NodeLease]) -> usize {
    let mut seen: [Option<&str>; 3] = [None; 3];
    let mut count = 0_usize;
    for zone in live.iter().filter_map(NodeLease::zone) {
        if count == seen.len() {
            break;
        }
        if !seen.iter().flatten().any(|z| *z == zone)
            && let Some(slot) = seen.get_mut(count)
        {
            *slot = Some(zone);
            count = count.saturating_add(1);
        }
    }
    count
}

#[cfg(test)]
#[path = "zone_down_tests.rs"]
mod tests;
