//! The suspect's zone-mates among its watchers, pinged as evidence of a
//! lost zone (spec `docs/specs/zone-loss-takeover`, Z1).

use std::sync::Mutex;

use super::*;

// docs/specs/zone-loss-takeover Z1: a suspect whose zone-mate is one of its
// watchers has one silent zone-mate in the sample; the watcher, pinged as
// evidence of its zone, makes the second, so the zone is judged lost
// whichever of its suspects is judged first.
#[test]
fn a_zone_mate_among_the_suspects_watchers_counts_toward_a_lost_zone() {
    let live = fleet(9, &ZONES); // three nodes a zone
    let (suspect, mate) = live
        .iter()
        .find_map(|s| {
            let ring = watchers(s, &live);
            ring.iter()
                .find(|w| {
                    live.iter()
                        .any(|l| &l.node_id == *w && l.zone() == s.zone())
                })
                .map(|w| (s.clone(), w.clone()))
        })
        .expect("a suspect watched by a zone-mate");
    let zone = suspect.zone().expect("a zone").to_owned();
    let observer = watchers(&suspect, &live)
        .into_iter()
        .find(|w| w != &mate)
        .expect("a watcher in another zone");
    let heard = Heard {
        dead: in_zone(&live, &zone),
        ..Heard::default()
    };
    assert_eq!(
        standing(&heard, &live, &observer, &suspect, true, 0),
        Standing::ZoneDown(zone)
    );
    // With the zone verdict off the mate is not asked: one silent node in
    // a sample of five is clear.
    assert_eq!(
        standing(&heard, &live, &observer, &suspect, false, 0),
        Standing::Clear
    );
}

/// A ping that notes whom it asked.
struct Noted<'a> {
    heard: &'a Heard,
    asked: Mutex<Vec<String>>,
}

impl Ping for Noted<'_> {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        if let Ok(mut asked) = self.asked.lock() {
            asked.push(lease.node_id.clone());
        }
        self.heard.ping(lease)
    }

    fn probe(&self, via: &NodeLease, target: &NodeLease) -> Probe {
        self.heard.probe(via, target)
    }
}

/// A suspect of `live` watched by a zone-mate, and that mate.
fn watched_by_a_mate(live: &[NodeLease]) -> (NodeLease, String) {
    live.iter()
        .find_map(|s| {
            watchers(s, live)
                .into_iter()
                .find(|w| live.iter().any(|l| &l.node_id == w && l.zone() == s.zone()))
                .map(|w| (s.clone(), w))
        })
        .expect("a suspect watched by a zone-mate")
}

// docs/specs/zone-loss-takeover Z1: the zone-mate watcher is evidence, not
// a verdict: the suspect and that mate silent, the zone's third node
// answering, is two dead nodes, not a lost zone.
#[test]
fn a_silent_zone_mate_watcher_with_an_answering_third_is_no_lost_zone() {
    let live = fleet(9, &ZONES);
    let (suspect, mate) = watched_by_a_mate(&live);
    let observer = watchers(&suspect, &live)
        .into_iter()
        .find(|w| w != &mate)
        .expect("a watcher in another zone");
    let heard = Heard {
        dead: [suspect.node_id.clone(), mate].into_iter().collect(),
        ..Heard::default()
    };
    assert_eq!(
        standing(&heard, &live, &observer, &suspect, true, 0),
        Standing::Clear
    );
}

// docs/specs/zone-loss-takeover Z1: a zone this node cannot judge lost (its
// own, or one of two zones) gets no ping to the suspect's zone-mate.
#[test]
fn a_zone_mate_watcher_is_not_pinged_where_its_zone_cannot_be_judged() {
    let two = fleet(8, &["a", "b"]);
    let (suspect, mate) = watched_by_a_mate(&two);
    let observer = watchers(&suspect, &two)
        .into_iter()
        .find(|w| w != &mate)
        .expect("a watcher in the other zone");
    let three = fleet(9, &ZONES);
    let (near, near_mate) = watched_by_a_mate(&three);
    let same_zone = three
        .iter()
        .find(|l| l.zone() == near.zone() && l.node_id != near.node_id && l.node_id != near_mate)
        .expect("the zone's third node");
    for (live, suspect, mate, me) in [
        (&two, &suspect, &mate, observer.as_str()),
        (&three, &near, &near_mate, same_zone.node_id.as_str()),
    ] {
        let heard = Heard::default();
        let noted = Noted {
            heard: &heard,
            asked: Mutex::default(),
        };
        let _ = standing(&noted, live, me, suspect, true, 0);
        let asked = noted.asked.lock().map(|a| a.clone()).unwrap_or_default();
        assert!(!asked.is_empty(), "the sample was pinged");
        assert!(!asked.contains(mate), "{mate} was pinged: {asked:?}");
    }
}
