//! Tests of the slot divert's placement and the hop marker.

use oss_format::{ORIGINS_KEY, SELF_KEY, SLOTS_KEY};

use super::*;

// acme -> 7695, globex -> 12846, tenant-42 -> 3554.
const MAP: &str = "3;_;0-5000=a;5001-8000=a>b;8001-16383=b";
const ORIGINS: &str = "a=http://127.0.0.1:1,b=http://127.0.0.1:2";

fn live(this: &str) -> Arc<LiveClusters> {
    let live = Arc::new(LiveClusters::default());
    let held: &[(&str, &str)] = &[(SLOTS_KEY, MAP), (ORIGINS_KEY, ORIGINS), (SELF_KEY, this)];
    live.apply(&held);
    live
}

fn items_at(live: Arc<LiveClusters>) -> items::SlotItems {
    let forward = Arc::new(Forward {
        live: Arc::clone(&live),
        agent: relay::agent(CONNECT, TIMEOUT),
        in_flight: AtomicUsize::new(0),
        max_body: 1 << 20,
    });
    items::SlotItems::new(live, forward)
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|n| (*n).to_owned()).collect()
}

#[test]
fn a_request_goes_to_the_one_cluster_owning_its_names() {
    let live = live("a");
    let mapped = live.routing().unwrap().unwrap();
    assert_eq!(owner(&mapped, &names(&["tenant-42_x"])).unwrap(), None);
    // A moving slot is still its owner's.
    assert_eq!(owner(&mapped, &names(&["acme_x"])).unwrap(), None);
    assert_eq!(
        owner(&mapped, &names(&["globex_x", "globex_y"])).unwrap(),
        Some("b")
    );
    assert_eq!(
        owner(&mapped, &names(&["globex_x", "tenant-42_x"]))
            .unwrap_err()
            .status(),
        400
    );
    assert_eq!(mapped.origin("b"), Some("http://127.0.0.1:2"));
}

#[test]
fn the_marker_names_the_sender_its_epoch_and_its_fingerprint() {
    let live = live("a");
    let mapped = live.routing().unwrap().unwrap();
    assert_eq!(hop::marker(&mapped), "a;3;16384/_");
}

#[test]
fn a_marked_request_is_served_only_by_the_owner_of_its_names() {
    let at_b = live("b");
    let b = at_b.routing().unwrap().unwrap();
    let ok = |marker, list: &[&str]| hop::received(marker, &names(list), Some(&b));
    assert!(ok("a;3;16384/_", &["globex_x"]).is_ok());
    // An earlier map's marker is served: the owner's map is the newer.
    assert!(ok("a;2;16384/_", &["globex_x"]).is_ok());
    let status = |r: Result<(), RestError>| r.unwrap_err().status();
    // Not the owner, the target of a moving slot included.
    assert_eq!(status(ok("a;3;16384/_", &["tenant-42_x"])), 409);
    assert_eq!(status(ok("a;3;16384/_", &["acme_x"])), 409);
    // A later map than this node's: retry.
    assert_eq!(status(ok("a;4;16384/_", &["globex_x"])), 503);
    // Another fingerprint, or a marker that does not read.
    assert_eq!(status(ok("a;3;16384/-", &["globex_x"])), 400);
    assert_eq!(status(ok("a;3;1024/_", &["globex_x"])), 400);
    assert_eq!(status(ok("a;x;16384/_", &["globex_x"])), 400);
    assert_eq!(status(ok("a;3", &["globex_x"])), 400);
    assert_eq!(status(ok("a;3;16384/_;x", &["globex_x"])), 400);
    let long = format!("{};3;16384/_", "a".repeat(200));
    assert_eq!(status(ok(&long, &["globex_x"])), 400);
    // A node with no map is sent nothing marked.
    assert_eq!(
        hop::received("a;3;16384/_", &names(&["globex_x"]), None)
            .unwrap_err()
            .status(),
        400
    );
}

#[test]
fn only_a_forward_that_never_connected_is_answered_retry() {
    use crate::plugin_proxy::relay::Failed;
    let status = |e| forward::failed_for_tests(e).status();
    assert_eq!(status(Failed::Connect("refused".into())), 503);
    assert_eq!(status(Failed::Timeout), 504);
    assert_eq!(status(Failed::Other("reset".into())), 502);
    assert_eq!(status(Failed::TooLarge), 413);
    assert_eq!(status(Failed::Target("x".into())), 400);
}

#[test]
fn a_map_that_does_not_read_keeps_requests_here_and_refuses_hops() {
    let unread = || Some(Err(String::from("unread")));
    let globex = names(&["globex_x"]);
    assert!(!sends(unread(), None, &globex).unwrap());
    assert_eq!(
        sends(unread(), Some("a;3;16384/_"), &globex)
            .unwrap_err()
            .status(),
        503
    );
    // Without a map: nothing is sent, and a marked request is refused.
    assert!(!sends(None, None, &globex).unwrap());
    assert_eq!(
        sends(None, Some("a;3;16384/_"), &globex)
            .unwrap_err()
            .status(),
        400
    );
    // With one: another's names are sent, a marked request never is.
    let at_a = live("a");
    assert!(sends(at_a.routing(), None, &globex).unwrap());
    let at_b = live("b");
    assert!(!sends(at_b.routing(), Some("a;3;16384/_"), &globex).unwrap());
}

#[test]
fn a_moved_answer_is_told_from_any_other_conflict() {
    assert!(forward::moved_for_tests(
        br#"{"error":{"type":"serverless_slot_moved_exception"},"status":409}"#
    ));
    assert!(!forward::moved_for_tests(
        br#"{"error":{"type":"version_conflict_engine_exception"},"status":409}"#
    ));
    assert!(!forward::moved_for_tests(b"not json"));
}

#[test]
fn an_item_is_served_here_only_when_its_name_is_this_clusters() {
    use oss_rest::ItemPlace as _;
    // globex: slot 12846 (b); tenant-42: 3554 (a).
    let at_a = items_at(live("a"));
    assert!(at_a.place("tenant-42_x").is_ok());
    assert!(at_a.place(".plugins-x").is_ok());
    let (status, e) = at_a.place("globex_x").unwrap_err();
    assert_eq!(status, 400);
    assert_eq!(e.kind(), "illegal_argument_exception");
    assert!(
        e.reason()
            .starts_with(crate::settings::clusters_live::ELSEWHERE),
        "{}",
        e.reason()
    );
    assert!(!e.reason().contains("[b]"), "{}", e.reason());
    assert!(items_at(live("b")).place("globex_x").is_ok());

    // Without a map, or while it does not read, every name is served here.
    let none = items_at(Arc::new(LiveClusters::default()));
    assert!(none.place("globex_x").is_ok());
    let unread = Arc::new(LiveClusters::default());
    let held: &[(&str, &str)] = &[
        (SLOTS_KEY, "garbage"),
        (ORIGINS_KEY, ORIGINS),
        (SELF_KEY, "a"),
    ];
    unread.apply(&held);
    assert!(items_at(Arc::clone(&unread)).place("globex_x").is_ok());
}

#[test]
fn a_continuation_is_served_by_the_cluster_its_tag_names() {
    use oss_rest::{Continued, ItemPlace as _};
    // Ids made while a map reads carry this cluster's id.
    assert_eq!(items_at(live("a")).tag().as_deref(), Some("a"));
    assert_eq!(items_at(Arc::new(LiveClusters::default())).tag(), None);
    let unread = Arc::new(LiveClusters::default());
    let held: &[(&str, &str)] = &[
        (SLOTS_KEY, "garbage"),
        (ORIGINS_KEY, ORIGINS),
        (SELF_KEY, "a"),
    ];
    unread.apply(&held);
    assert_eq!(items_at(Arc::clone(&unread)).tag(), None);

    // This cluster's tag is served here, marked or not; another known
    // cluster's is sent on unless the request was already sent here; an
    // unknown one finds no view.
    assert_eq!(items::continued_at("a", true, false, "a"), Continued::Here);
    assert_eq!(items::continued_at("a", false, true, "a"), Continued::Here);
    assert_eq!(
        items::continued_at("a", true, false, "b"),
        Continued::Elsewhere
    );
    assert_eq!(items::continued_at("a", true, true, "b"), Continued::Gone);
    assert_eq!(items::continued_at("a", false, false, "z"), Continued::Gone);
    // Every other cluster is asked by a request from a client, none by one
    // another cluster sent, nor without a map that reads.
    // A map that does not read refuses rather than leave clusters out.
    assert_eq!(
        items::others_under(live("a").routing(), false).unwrap(),
        ["b"]
    );
    assert!(
        items::others_under(live("a").routing(), true)
            .unwrap()
            .is_empty()
    );
    assert!(items::others_under(None, false).unwrap().is_empty());
    assert_eq!(
        items::others_under(unread.routing(), false)
            .unwrap_err()
            .status(),
        503
    );
    assert!(
        items::others_under(unread.routing(), true)
            .unwrap()
            .is_empty()
    );
    // Over the live map: a tag while the map does not read answers 503.
    let at_a = live("a");
    assert_eq!(
        items::continued_under(at_a.routing(), false, "b").unwrap(),
        Continued::Elsewhere
    );
    assert_eq!(
        items::continued_under(at_a.routing(), false, "z").unwrap(),
        Continued::Gone
    );
    assert_eq!(
        items::continued_under(None, true, "b").unwrap(),
        Continued::Here
    );
    let e = items::continued_under(unread.routing(), false, "b").unwrap_err();
    assert_eq!(e.status(), 503);
}
