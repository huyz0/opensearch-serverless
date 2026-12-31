//! Slot map tests; compiled only under `#[cfg(test)]`.

use super::Gate as SlotGate;
use super::*;

const ORIGINS: &str = "a=https://a.example:9200,b=http://10.0.0.2:9200,c=http://[::1]:9200";

fn values<'a>(this: &'a str, slots: Option<&'a str>) -> ClusterValues<'a> {
    ClusterValues {
        this: Some(this),
        origins: Some(ORIGINS),
        slots,
    }
}

#[test]
fn slots_are_pinned() {
    // A change to the hash moves every tenant: these must never change.
    assert_eq!(slot_of("acme"), 7695);
    assert_eq!(slot_of("globex"), 12846);
    assert_eq!(slot_of("initech"), 11329);
    assert_eq!(slot_of("tenant-42"), 3554);
    assert_eq!(slot_of(""), 8997);
}

#[test]
fn tenant_keys() {
    assert_eq!(tenant_key("acme_logs", "_"), "acme");
    assert_eq!(tenant_key("acme__logs", "__"), "acme");
    assert_eq!(tenant_key("acme", "_"), "acme");
    assert_eq!(tenant_key("_logs", "_"), "_logs");
    assert_eq!(tenant_key("acme_logs", ""), "acme_logs");
    assert_eq!(tenant_key(".ds-acme_logs-000001", "_"), "acme");
    assert_eq!(tenant_key(".ds-logs-1-000001", ""), "logs-1");
    assert_eq!(tenant_key(".ds-x", "_"), ".ds-x");
    // Only a numbered generation is cut: `.ds-acme-web` is an index of its own.
    assert_eq!(tenant_key(".ds-acme-web", ""), ".ds-acme-web");
    assert_eq!(tenant_key(".ds--000001", ""), ".ds--000001");
    // A stream and its backing indices share a key, whatever the separator.
    for stream in ["logs", "acme-web", "acme_logs", "a.b~c", "logs-1"] {
        for sep in ["", "_", "-", "__", "."] {
            for generation in ["000001", "000042", "1234567"] {
                let backing = format!(".ds-{stream}-{generation}");
                assert_eq!(
                    tenant_key(&backing, sep),
                    tenant_key(stream, sep),
                    "{backing} {sep}"
                );
            }
        }
    }
}

#[test]
fn a_map_places_every_slot() {
    let map = SlotMap::parse("3;_;0-99=a;100-8000=b>c;8001-16383=c").unwrap();
    assert_eq!(map.epoch(), 3);
    assert_eq!(map.separator(), "_");
    assert_eq!(map.clusters().collect::<Vec<_>>(), ["a", "b", "c"]);
    let at = |slot| map.place(slot).unwrap();
    assert_eq!(at(0).owner, "a");
    assert_eq!(at(99).owner, "a");
    assert_eq!(
        at(100),
        Placement {
            owner: "b",
            target: Some("c"),
            gained_ms: None,
            frozen: false
        }
    );
    assert_eq!(at(8000).owner, "b");
    assert_eq!(
        at(8001),
        Placement {
            owner: "c",
            target: None,
            gained_ms: None,
            frozen: false
        }
    );
    assert_eq!(at(16_383).owner, "c");
    assert_eq!(map.place(16_384), None);
    // acme -> 7695, in b's moving range.
    assert_eq!(map.place_name("acme_logs").owner, "b");
    assert_eq!(map.place_name(".ds-acme_logs-000003").owner, "b");
    assert_eq!(map.place_name("globex_x").owner, "c");
}

#[test]
fn bad_maps_are_refused() {
    for bad in [
        "",
        "0;;0-16383=a",
        "+1;;0-16383=a",
        "x;;0-16383=a",
        "1",
        "1;/;0-16383=a",
        "1;_________;0-16383=a",
        "1;;",
        "1;;0-16382=a",
        "1;;1-16383=a",
        "1;;0-10=a;12-16383=a",
        "1;;0-10=a;10-16383=a",
        "1;;0-16384=a",
        "1;;5-4=a;0-16383=a",
        "1;;0-16383",
        "1;;0-16383=A",
        "1;;0-16383=a>a",
        "1;;0-16383=a>",
        "1;;0=a",
        "1;;0-16383=a;",
        "9007199254740993;;0-16383=a",
        "18446744073709551615;;0-16383=a",
    ] {
        assert!(SlotMap::parse(bad).is_err(), "{bad} was read");
    }
}

#[test]
fn ranges_and_clusters_are_bounded() {
    let mut text = String::from("1;");
    for i in 0..1_024u32 {
        text.push_str(&format!(";{}-{}=a", i * 16, i * 16 + 15));
    }
    assert!(SlotMap::parse(&text).is_ok());
    let mut over = String::from("1;;0-0=a");
    for i in 1..1_025u32 {
        over.push_str(&format!(";{i}-{i}=a"));
    }
    over.push_str(";1025-16383=a");
    assert!(SlotMap::parse(&over).unwrap_err().contains("1024"));
    let mut many = String::from("1;");
    for i in 0..65u32 {
        many.push_str(&format!(";{i}-{i}=c{i}"));
    }
    many.push_str(";65-16383=a");
    assert!(SlotMap::parse(&many).unwrap_err().contains("64 clusters"));
}

#[test]
fn origins() {
    let o = Origins::parse(ORIGINS).unwrap();
    assert_eq!(o.get("c"), Some("http://[::1]:9200"));
    assert_eq!(o.get("b"), Some("http://10.0.0.2:9200"));
    assert_eq!(o.get("d"), None);
    assert_eq!(o.ids().collect::<Vec<_>>(), ["a", "b", "c"]);
    for bad in [
        "",
        "a",
        "a=ftp://h:1",
        "a=http://h",
        "a=http://h:0",
        "a=http://h:99999",
        "a=http://h:92/x",
        "a=http://u@h:92",
        "a=http://:92",
        "A=http://h:92",
        "a=http://h:92,a=http://g:92",
        "a=http://h:92:93",
        "a=http://::1:9200",
        "a=http://[]:9200",
        "a=http://[x]:9200",
        "a=http://[:]:9200",
        "a=http://[1]:9200",
    ] {
        assert!(Origins::parse(bad).is_err(), "{bad} was read");
    }
    let mut many = Vec::new();
    for i in 0..65 {
        many.push(format!("c{i}=http://h:9200"));
    }
    assert!(Origins::parse(&many.join(",")).is_err());
    assert!(Origins::parse(&many[..64].join(",")).is_ok());
}

#[test]
fn self_is_set_once() {
    let set = ClusterValues {
        this: Some("a"),
        ..ClusterValues::default()
    };
    assert_eq!(judge(ClusterValues::default(), set), Ok(()));
    assert_eq!(judge(set, set), Ok(()));
    let other = ClusterValues {
        this: Some("b"),
        ..ClusterValues::default()
    };
    assert!(judge(set, other).unwrap_err().contains("set once"));
    assert!(judge(set, ClusterValues::default()).is_err());
    let bad = ClusterValues {
        this: Some("B"),
        ..ClusterValues::default()
    };
    assert!(judge(ClusterValues::default(), bad).is_err());
}

#[test]
fn a_first_map_needs_self_and_origins() {
    let map = Some("1;_;0-8000=a;8001-16383=b");
    assert_eq!(judge(ClusterValues::default(), values("a", map)), Ok(()));
    let no_self = ClusterValues {
        this: None,
        ..values("a", map)
    };
    assert!(judge(ClusterValues::default(), no_self).is_err());
    assert!(judge(ClusterValues::default(), values("z", map)).is_err());
    let unknown = values("a", Some("1;_;0-8000=a;8001-16383=d"));
    assert!(
        judge(ClusterValues::default(), unknown)
            .unwrap_err()
            .contains("[d]")
    );
    let no_origins = ClusterValues {
        origins: None,
        ..values("a", map)
    };
    assert!(judge(ClusterValues::default(), no_origins).is_err());
    // Origins changed under a held map must still name its clusters.
    let held = values("a", map);
    let dropped = ClusterValues {
        origins: Some("a=http://h:1"),
        ..held
    };
    assert!(judge(held, dropped).is_err());
}

#[test]
fn a_changed_map_keeps_the_moves() {
    let old = values("a", Some("4;_;0-8000=a;8001-16383=b"));
    let judged = |slots| judge(old, values("a", Some(slots)));
    assert_eq!(judged("4;_;0-8000=a;8001-16383=b"), Ok(()));
    assert_eq!(judged("5;_;0-99=a>c;100-8000=a;8001-16383=b"), Ok(()));
    assert!(
        judged("4;_;0-99=a>c;100-8000=a;8001-16383=b")
            .unwrap_err()
            .contains("epoch")
    );
    assert!(judged("3;_;0-99=a>c;100-8000=a;8001-16383=b").is_err());
    assert!(
        judged("5;-;0-8000=a;8001-16383=b")
            .unwrap_err()
            .contains("separator")
    );
    assert!(
        judged("5;_;0-99=c;100-8000=a;8001-16383=b")
            .unwrap_err()
            .contains("slot 0")
    );
    assert!(
        judge(old, ClusterValues { slots: None, ..old })
            .unwrap_err()
            .contains("removed")
    );
    // A move finishes at its target once frozen, or goes back to its owner.
    let moving = values("a", Some("5;_;0-99=a>c;100-8000=a;8001-16383=b"));
    let frozen = values("a", Some("6;_;0-99=a>c!;100-8000=a;8001-16383=b"));
    assert_eq!(judge(moving, frozen), Ok(()));
    assert_eq!(
        judge(
            frozen,
            values("a", Some("7;_;0-99=c@1000;100-8000=a;8001-16383=b"))
        ),
        Ok(())
    );
    assert_eq!(
        judge(moving, values("a", Some("6;_;0-8000=a;8001-16383=b"))),
        Ok(())
    );
    assert!(
        judge(
            moving,
            values("a", Some("6;_;0-99=b;100-8000=a;8001-16383=b"))
        )
        .is_err()
    );
    // Finishing a move and starting another in one write is refused.
    assert!(
        judge(
            moving,
            values("a", Some("6;_;0-99=c>b;100-8000=a;8001-16383=b"))
        )
        .is_err()
    );
    // Retargeting a move without ending it is refused.
    assert!(
        judge(
            moving,
            values("a", Some("6;_;0-99=a>b;100-8000=a;8001-16383=b"))
        )
        .unwrap_err()
        .contains("ends at its target")
    );
    // A held value that no longer reads may be mended, keeping what reads.
    let broken = values("a", Some("garbage"));
    assert_eq!(judge(broken, values("a", Some("1;;0-16383=b"))), Ok(()));
    let half = values("a", Some("7;_;0-5=a"));
    assert_eq!(judge(half, values("a", Some("8;_;0-16383=b"))), Ok(()));
    assert!(
        judge(half, values("a", Some("7;_;0-16383=b")))
            .unwrap_err()
            .contains("epoch")
    );
    assert!(
        judge(half, values("a", Some("8;-;0-16383=b")))
            .unwrap_err()
            .contains("separator")
    );
    // Every refusal names the setting.
    let bad_self = ClusterValues {
        this: Some("B"),
        ..ClusterValues::default()
    };
    assert!(
        judge(ClusterValues::default(), bad_self)
            .unwrap_err()
            .starts_with("[serverless.clusters.self]")
    );
    assert!(
        judged("4;_;0-8000=b;8001-16383=b")
            .unwrap_err()
            .starts_with("[serverless.clusters.slots]")
    );
}

#[test]
fn a_slot_changing_owner_says_when() {
    let old = values("a", Some("4;_;0-99=a>c!;100-8000=a@500;8001-16383=b"));
    let judged = |slots| judge(old, values("a", Some(slots)));
    // Finishing the move needs a gained time no earlier than the latest held.
    assert!(
        judged("5;_;0-99=c;100-8000=a@500;8001-16383=b")
            .unwrap_err()
            .contains("must say when")
    );
    assert!(
        judged("5;_;0-99=c@499;100-8000=a@500;8001-16383=b")
            .unwrap_err()
            .contains("no earlier than 500")
    );
    assert_eq!(judged("5;_;0-99=c@500;100-8000=a@500;8001-16383=b"), Ok(()));
    // A slot keeping its owner keeps its time or drops it, never moves it.
    assert_eq!(judged("5;_;0-99=a>c;100-8000=a;8001-16383=b"), Ok(()));
    assert!(
        judged("5;_;0-99=a>c!;100-8000=a@600;8001-16383=b")
            .unwrap_err()
            .contains("keeps its gained time")
    );
    // Going back to the owner is a change of owner only when it changed.
    let thawed = values("a", Some("5;_;0-99=a>c;100-8000=a@500;8001-16383=b"));
    let back = |slots| judge(thawed, values("a", Some(slots)));
    assert_eq!(back("6;_;0-8000=a@500;8001-16383=b"), Err(
        "[serverless.clusters.slots]: slot 0 stays with [a] and keeps its gained time or drops it".into()
    ));
    assert_eq!(back("6;_;0-99=a;100-8000=a@500;8001-16383=b"), Ok(()));
    // Bad times are refused at parse.
    assert!(
        SlotMap::parse("1;;0-16383=a@x")
            .unwrap_err()
            .contains("gained time")
    );
    assert!(
        SlotMap::parse("1;;0-16383=a@9007199254740993")
            .unwrap_err()
            .contains("gained time")
    );
    assert_eq!(
        SlotMap::parse("1;;0-16383=a>b@7")
            .unwrap()
            .place(0)
            .unwrap()
            .gained_ms,
        Some(7)
    );
}

#[test]
fn creates_wait_for_the_owner_the_move_and_the_pause() {
    // acme -> 7695, globex -> 12846, initech -> 11329, tenant-42 -> 3554.
    let map = SlotMap::parse("3;_;0-5000=a;5001-8000=a>b;8001-12000=b@1000;12001-16383=c").unwrap();
    let gate = |name, this| map.gate(name, this, 1_500, 1_000);
    assert_eq!(gate("tenant-42_x", "a"), SlotGate::Here);
    assert_eq!(gate("tenant-42_x", "b"), SlotGate::Elsewhere("a"));
    assert_eq!(gate("acme_x", "a"), SlotGate::Moving);
    assert_eq!(gate("acme_x", "b"), SlotGate::Moving);
    assert_eq!(gate("acme_x", "c"), SlotGate::Elsewhere("a"));
    assert_eq!(gate("initech_x", "b"), SlotGate::Paused { until_ms: 2_000 });
    assert_eq!(map.gate("initech_x", "b", 2_000, 1_000), SlotGate::Here);
    assert_eq!(gate("globex_x", "c"), SlotGate::Here);
}

#[test]
fn a_move_ends_at_its_target_only_once_frozen() {
    let held = |slots| values("a", Some(slots));
    let moving = held("5;_;0-99=a>c;100-8000=a;8001-16383=b");
    let frozen = held("6;_;0-99=a>c!;100-8000=a;8001-16383=b");
    let at = SlotMap::parse("6;_;0-99=a>c!@7;100-8000=a;8001-16383=b").unwrap();
    let placed = at.place(0).unwrap();
    assert!(placed.frozen);
    assert_eq!(
        (placed.owner, placed.target, placed.gained_ms),
        ("a", Some("c"), Some(7))
    );
    assert!(!at.place(100).unwrap().frozen);
    assert!(SlotMap::parse("1;;0-16383=a!").is_err());
    assert!(SlotMap::parse("1;;0-16383=a>!").is_err());
    assert!(SlotMap::parse("1;;0-16383=a>b!!").is_err());
    assert!(SlotMap::parse("1;;0-16383=a!>b").is_err());
    assert!(SlotMap::parse("1;;0-16383=a>b@5!").is_err());
    assert!(
        SlotMap::parse("1;;0-16383=a>a!")
            .unwrap_err()
            .contains("moves to the cluster that owns it")
    );
    // Frozen slots take no creates on either side.
    assert_eq!(slot_of("t457"), 85);
    assert_eq!(at.gate("t457", "a", 0, 0), SlotGate::Moving);
    assert_eq!(at.gate("t457", "c", 0, 0), SlotGate::Moving);
    // A move goes to its target only from frozen.
    let flip = held("7;_;0-99=c@1;100-8000=a;8001-16383=b");
    assert!(
        judge(moving, flip)
            .unwrap_err()
            .contains("before its move is frozen")
    );
    assert_eq!(judge(frozen, flip), Ok(()));
    // Only a move already under way to that target freezes.
    let still = held("4;_;0-8000=a;8001-16383=b");
    assert!(
        judge(still, frozen)
            .unwrap_err()
            .contains("frozen only while it already moves")
    );
    let elsewhere = held("5;_;0-99=a>b;100-8000=a;8001-16383=b");
    assert!(
        judge(elsewhere, frozen)
            .unwrap_err()
            .contains("frozen only while it already moves")
    );
    // A frozen move thaws before it goes back to its owner.
    let back = held("7;_;0-8000=a;8001-16383=b");
    assert!(judge(frozen, back).unwrap_err().contains("thaws"));
    let thawed = held("7;_;0-99=a>c;100-8000=a;8001-16383=b");
    assert_eq!(judge(frozen, thawed), Ok(()));
    assert_eq!(judge(thawed, held("8;_;0-8000=a;8001-16383=b")), Ok(()));
    // Staying frozen is kept.
    assert_eq!(
        judge(frozen, held("7;_;0-99=a>c!;100-8000=a;8001-16383=b")),
        Ok(())
    );
    // A first map may say anything.
    assert_eq!(judge(ClusterValues::default(), frozen), Ok(()));
}
