//! Publishing the mirror over the S3 emulator; compiled only under `#[cfg(test)]`.

use oss_blob::{ByteRange, Emulator, S3Op};
use oss_format::MirrorDocOrder;

use super::*;

fn read(seq_no: u64, body: &str) -> Read {
    Read {
        cluster_uuid: "c".to_owned(),
        index_uuid: "i".to_owned(),
        state: (1, 10),
        docs: [Some(MirrorDocOrder {
            primary_term: 1,
            seq_no,
        }); 8],
        body: body.as_bytes().to_vec(),
    }
}

fn pointer(store: &Emulator) -> MirrorPointer {
    let mut buf = vec![0u8; 8192];
    let r = store
        .read_register("base/security-mirror/pointer", &mut buf)
        .unwrap()
        .unwrap();
    MirrorPointer::parse(&buf[..r.len]).unwrap()
}

fn body_exists(store: &Emulator, key: &str) -> bool {
    store
        .head(&format!("base/security-mirror/body/{key}"))
        .unwrap()
        .is_some()
}

fn setup() -> (Arc<Emulator>, Publisher) {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let publisher = Publisher::new(store.clone(), "base/");
    (store, publisher)
}

#[test]
fn a_change_writes_a_body_then_the_pointer_and_a_heartbeat_only_the_pointer() {
    let (store, p) = setup();
    assert_eq!(
        p.publish(&read(1, "{\"a\":1}"), 100, 101, "n1"),
        Ok(Published::Changed)
    );
    let first = pointer(&store);
    assert!(first.body.ends_with("-n1") && body_exists(&store, &first.body));
    assert_eq!(
        (first.checked_at_millis, first.heartbeat_seconds),
        (100, HEARTBEAT_SECONDS)
    );

    let m = store.meter();
    let before = (m.count(S3Op::Put), m.count(S3Op::Get), m.total());
    assert_eq!(
        p.publish(&read(1, "{\"a\":1}"), 200, 201, "n2"),
        Ok(Published::Heartbeat)
    );
    let after = (m.count(S3Op::Put), m.count(S3Op::Get), m.total());
    assert_eq!(
        after,
        (before.0 + 1, before.1, before.2 + 1),
        "one pointer PUT and nothing else"
    );
    let beat = pointer(&store);
    assert_eq!(
        (beat.body.as_str(), beat.checked_at_millis),
        (first.body.as_str(), 200)
    );

    assert_eq!(
        p.publish(&read(2, "{\"a\":2}"), 300, 301, "n3"),
        Ok(Published::Changed)
    );
    let changed = pointer(&store);
    assert!(changed.body.ends_with("-n3"));
    assert_eq!(changed.retired, vec![(first.body.clone(), 301)]);
    assert!(
        body_exists(&store, &first.body),
        "kept for readers of the old pointer"
    );
}

#[test]
fn a_read_that_is_not_newer_writes_nothing_and_leaves_checked_at() {
    let (store, p) = setup();
    p.publish(&read(5, "{\"a\":5}"), 100, 100, "n1").unwrap();
    assert_eq!(
        p.publish(&read(4, "{\"a\":4}"), 200, 200, "n2"),
        Ok(Published::NotNewer)
    );
    assert_eq!(pointer(&store).checked_at_millis, 100);
    let mut same_order = read(5, "{\"other\":1}");
    same_order.state = (1, 99);
    assert_eq!(
        p.publish(&same_order, 300, 300, "n3"),
        Ok(Published::Changed),
        "the same documents cut another way"
    );
    assert!(pointer(&store).body.ends_with("-n3"));
    assert_eq!(
        p.publish(&same_order, 250, 400, "n4"),
        Ok(Published::Heartbeat)
    );
    assert_eq!(
        pointer(&store).checked_at_millis,
        300,
        "checked_at never goes back"
    );
}

#[test]
fn a_lost_swap_deletes_its_body_and_reads_the_pointer_again() {
    let (store, slow) = setup();
    let fast = Publisher::new(store.clone(), "base/");
    slow.publish(&read(1, "{\"a\":1}"), 100, 100, "n1").unwrap();
    fast.publish(&read(2, "{\"a\":2}"), 200, 200, "n2").unwrap();
    assert_eq!(
        slow.publish(&read(3, "{\"a\":3}"), 300, 300, "n3"),
        Ok(Published::Lost)
    );
    assert!(!body_exists(&store, &mirror_body_key(b"{\"a\":3}", "n3")));
    assert!(pointer(&store).body.ends_with("-n2"));
    assert_eq!(
        slow.publish(&read(3, "{\"a\":3}"), 400, 400, "n4"),
        Ok(Published::Changed)
    );
}

#[test]
fn retired_bodies_go_after_fifteen_minutes_or_past_eight() {
    let (store, p) = setup();
    let mut keys = Vec::new();
    for i in 0..10u64 {
        p.publish(&read(i, &format!("{{\"a\":{i}}}")), i, i, &format!("n{i}"))
            .unwrap();
        keys.push(pointer(&store).body);
    }
    let now = pointer(&store);
    assert_eq!(now.retired.len(), MIRROR_MAX_RETIRED);
    assert!(!body_exists(&store, &keys[0]), "pushed out of the eight");
    assert!(body_exists(&store, &keys[1]));
    let later = RETIRED_KEEP_MILLIS + 100;
    p.publish(&read(20, "{\"a\":20}"), later, later, "late")
        .unwrap();
    let after = pointer(&store);
    assert_eq!(after.retired.len(), 1, "only the body just retired");
    assert!(keys[1..9].iter().all(|k| !body_exists(&store, k)));
    assert!(body_exists(&store, &keys[9]), "the body just retired stays");
    let mut out = Vec::new();
    let mut sink = |chunk: &[u8]| {
        out.extend_from_slice(chunk);
        Ok(())
    };
    store
        .get(
            &format!("base/security-mirror/body/{}", after.body),
            ByteRange::Full,
            &mut [0u8; 64],
            &mut sink,
        )
        .unwrap();
    assert_eq!(out, b"{\"a\":20}");
}
