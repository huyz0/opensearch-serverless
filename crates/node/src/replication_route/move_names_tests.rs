use super::*;

use super::super::move_record::Progress;

fn frozen() -> Entry {
    Entry {
        lo: 0,
        hi: 9,
        source: "a".into(),
        target: "b".into(),
        run: "r1".into(),
        step: Step::Frozen,
        start_epoch: 1,
        started_ms: 1,
        frozen_ms: Some(2),
        flip_epoch: None,
        flip_ms: None,
        ended_ms: None,
        retire: Progress::default(),
        names: Manifest::default(),
    }
}

#[test]
fn parts_are_posted_in_order_and_the_last_closes_the_list() {
    let mut entry = frozen();
    // Part 1 before part 0 does not follow.
    assert!(may_post(&entry, "r1", 1, false).is_err());
    entry.names = may_post(&entry, "r1", 0, false).unwrap();
    assert_eq!(
        entry.names,
        Manifest {
            parts: 1,
            done: false
        }
    );
    // Part 0 again (an answer lost) is allowed and changes nothing.
    assert_eq!(may_post(&entry, "r1", 0, false).unwrap(), entry.names);
    // A part below the highest is not the last.
    entry.names = may_post(&entry, "r1", 1, false).unwrap();
    assert!(may_post(&entry, "r1", 0, true).is_err());
    entry.names = may_post(&entry, "r1", 2, true).unwrap();
    assert_eq!(
        entry.names,
        Manifest {
            parts: 3,
            done: true
        }
    );
    // Closed: the last asked again is answered; no part follows it.
    assert_eq!(may_post(&entry, "r1", 2, true).unwrap(), entry.names);
    assert!(may_post(&entry, "r1", 3, false).is_err());
}

#[test]
fn only_the_run_driving_a_frozen_move_posts_names() {
    let entry = frozen();
    assert!(
        may_post(&entry, "r2", 0, false)
            .unwrap_err()
            .contains("driven by run [r1]")
    );
    for step in [
        Step::Moving,
        Step::Flipped,
        Step::Retiring,
        Step::CallingOff,
    ] {
        let mut other = entry.clone();
        other.step = step;
        assert!(
            may_post(&other, "r1", 0, false)
                .unwrap_err()
                .contains("frozen")
        );
    }
}

#[test]
fn a_body_names_one_to_a_thousand_names() {
    assert_eq!(
        names_of(br#"{"names":["t-1_x","t-1_y"]}"#).unwrap(),
        ["t-1_x", "t-1_y"]
    );
    for bad in [
        &br#"{"names":[]}"#[..],
        br#"{"names":[""]}"#,
        br#"{"names":[1]}"#,
        br#"{"names":["a\nb"]}"#,
        br#"{"other":["a"]}"#,
        b"not json",
    ] {
        assert!(names_of(bad).is_err(), "{}", String::from_utf8_lossy(bad));
    }
    let long = format!(r#"{{"names":["{}"]}}"#, "x".repeat(MAX_NAME_BYTES + 1));
    assert!(names_of(long.as_bytes()).is_err());
    let many: Vec<String> = (0..=PART_NAMES).map(|n| format!("\"n{n}\"")).collect();
    let many = format!(r#"{{"names":[{}]}}"#, many.join(","));
    assert!(names_of(many.as_bytes()).is_err());
}

#[test]
fn the_longest_part_fits_its_bound() {
    let names: Vec<String> = (0..PART_NAMES)
        .map(|n| format!("{n:0>width$}", width = MAX_NAME_BYTES))
        .collect();
    assert!(names.join("\n").len() <= PART_BYTES);
}
