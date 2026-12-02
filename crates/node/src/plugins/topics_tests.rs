//! docs/specs/plugin-change-hint: a plugin's topics, their cost bounds and
//! the one event a peer's change becomes.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_ext::host::HostError;
use oss_ext::lifecycle::Event;
use oss_ext::meta_topics::{EVENT_KIND, TopicSink};

use super::topics::{GAP_FLOOR, MAX_PER_PLUGIN, PluginTopics};
use crate::lifecycle_bus::{Bus, Events};
use crate::meta_hint::Topics;

#[derive(Default)]
struct Seen(Mutex<Vec<(String, Event)>>);

impl Events for Seen {
    fn publish(&self, _: &Event) {}
    fn publish_to(&self, plugin: &str, event: &Event) {
        self.0
            .lock()
            .expect("seen")
            .push((plugin.to_owned(), event.clone()));
    }
}

struct Rig {
    sink: PluginTopics,
    topics: Topics,
    seen: Arc<Seen>,
    sent: Arc<Mutex<Vec<String>>>,
}

fn rig(gap: Duration) -> Rig {
    let bus = Bus::default();
    let seen = Arc::new(Seen::default());
    assert!(bus.set(seen.clone()));
    let topics = Topics::default();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    let sink = PluginTopics::new(
        topics.clone(),
        bus,
        gap,
        Arc::new(move |topic: &str| log.lock().expect("sent").push(topic.to_owned())),
        || 7,
    );
    Rig {
        sink,
        topics,
        seen,
        sent,
    }
}

#[test]
fn a_peers_change_becomes_one_event_for_the_plugin_that_registered_the_topic() {
    let r = rig(Duration::from_secs(10));
    r.sink.register("alerting", "schedules").expect("register");
    assert!(r.topics.apply("plugin/alerting/schedules"));
    assert!(
        !r.topics.apply("plugin/ism/schedules"),
        "not another plugin's"
    );
    let seen = r.seen.0.lock().expect("seen");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "alerting");
    assert_eq!(
        (
            seen[0].1.kind.as_str(),
            seen[0].1.index.as_str(),
            seen[0].1.at_ms
        ),
        (EVENT_KIND, "schedules", 7)
    );
}

#[test]
fn a_plugin_may_hold_so_many_topics_and_a_second_registration_of_one_costs_nothing() {
    let r = rig(Duration::from_secs(10));
    for i in 0..MAX_PER_PLUGIN {
        r.sink.register("a", &format!("t{i}")).expect("within");
    }
    assert_eq!(r.sink.register("a", "one-more"), Err(HostError::Budget));
    r.sink.register("a", "t0").expect("again");
    r.sink
        .register("b", "one-more")
        .expect("another plugin has its own");
}

#[test]
fn a_change_is_named_only_for_a_registered_topic_and_once_a_gap() {
    let r = rig(Duration::from_secs(60));
    assert_eq!(r.sink.changed("a", "nope"), Err(HostError::Invalid));
    r.sink.register("a", "t").expect("register");
    for _ in 0..50 {
        r.sink.changed("a", "t").expect("changed");
    }
    // One now; the rest wait for the end of the gap as one.
    assert_eq!(*r.sent.lock().expect("sent"), ["plugin/a/t"]);
}

#[test]
fn what_waited_is_sent_once_when_the_gap_ends() {
    let r = rig(GAP_FLOOR);
    r.sink.register("a", "t").expect("register");
    for _ in 0..20 {
        r.sink.changed("a", "t").expect("changed");
    }
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while r.sent.lock().expect("sent").len() < 2 && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(r.sent.lock().expect("sent").len(), 2);
}

#[test]
fn the_node_holds_no_more_topics_than_the_hint_registry_does() {
    let r = rig(Duration::from_secs(10));
    for i in 0..crate::meta_hint::MAX_TOPICS {
        assert!(
            r.topics
                .register(&format!("core/{i}"), Duration::ZERO, Arc::new(|| {}))
        );
    }
    assert_eq!(r.sink.register("a", "t"), Err(HostError::Unavailable));
}

#[test]
fn a_gap_below_the_floor_is_the_floor_and_an_unset_one_is_ten_seconds() {
    assert_eq!(super::topics::gap_from(None), Duration::from_secs(10));
    assert_eq!(super::topics::gap_from(Some("250")), GAP_FLOOR);
    assert_eq!(
        super::topics::gap_from(Some("30000")),
        Duration::from_secs(30)
    );
    assert_eq!(
        super::topics::gap_from(Some("junk")),
        Duration::from_secs(10)
    );
}
