//! The manifest's `schedules` key (docs/specs/job-framework AC-18).

use oss_ext::manifest::{Discovery, Manifest, ManifestError};
use oss_ext::{Capability, Tier};

fn with(schedules: &str, caps: &str, points: &str) -> String {
    format!(
        r#"{{"plugin":{{"id":"mon","version":"1.0.0","api":"1.0"}},
"points":[{points}],"capabilities":[{caps}],{schedules}"budget":{{"searches":2}}}}"#
    )
}

const JOB_RUN: &str = r#"{"name":"rest","version":1},{"name":"job_run","version":1}"#;
const ONE: &str = r#""schedules":[{"kind":"monitor","discovery":"tenant","min_interval_s":30,"max_jobs_per_tenant":100}],"#;

fn key_of(text: &str) -> String {
    match Manifest::parse(text.as_bytes()).expect_err("refused") {
        ManifestError::Invalid(e) => e.key().to_owned(),
        other => panic!("not a structural refusal: {other:?}"),
    }
}

#[test]
fn a_schedule_is_read_with_its_bounds() {
    let m = Manifest::parse(with(ONE, r#""schedule""#, JOB_RUN).as_bytes()).expect("parses");
    assert_eq!(m.schedules().len(), 1);
    let s = &m.schedules()[0];
    assert_eq!(s.kind(), "monitor");
    assert_eq!(s.discovery(), Discovery::Tenant);
    assert_eq!((s.min_interval_s(), s.max_jobs_per_tenant()), (30, 100));
    assert_eq!(m.capabilities(), [Capability::Schedule]);
    assert!(m.for_tier(Tier::Native).is_ok());
}

#[test]
fn discovery_defaults_to_tenant_and_shard_is_named() {
    let shard = ONE.replace(r#""discovery":"tenant""#, r#""discovery":"shard""#);
    let m = Manifest::parse(with(&shard, r#""schedule""#, JOB_RUN).as_bytes()).expect("parses");
    assert_eq!(m.schedules()[0].discovery(), Discovery::Shard);
    let bare = r#""schedules":[{"kind":"m","min_interval_s":30,"max_jobs_per_tenant":1}],"#;
    let m = Manifest::parse(with(bare, r#""schedule""#, JOB_RUN).as_bytes()).expect("parses");
    assert_eq!(m.schedules()[0].discovery(), Discovery::Tenant);
}

#[test]
fn a_schedule_needs_its_point_and_its_capability_and_the_reverse() {
    let rest = r#"{"name":"rest","version":1}"#;
    assert_eq!(key_of(&with(ONE, r#""schedule""#, rest)), "schedules");
    assert_eq!(key_of(&with(ONE, "", JOB_RUN)), "schedules");
    // The point and the capability without a declared kind.
    assert_eq!(key_of(&with("", r#""schedule""#, JOB_RUN)), "capabilities");
    assert_eq!(key_of(&with("", "", JOB_RUN)), "points");
}

#[test]
fn the_bounds_and_the_names_are_checked() {
    let cases = [
        (ONE.replace("30", "9"), "schedules[0].min_interval_s"),
        (ONE.replace("30", "86401"), "schedules[0].min_interval_s"),
        (ONE.replace("100", "0"), "schedules[0].max_jobs_per_tenant"),
        (
            ONE.replace("100", "1001"),
            "schedules[0].max_jobs_per_tenant",
        ),
        (ONE.replace("monitor", "Bad Name"), "schedules[0].kind"),
        (
            ONE.replace(r#""discovery":"tenant""#, r#""discovery":"node""#),
            "schedules[0].discovery",
        ),
        (ONE.replace("\"kind\"", "\"kinds\""), "schedules[0].kinds"),
    ];
    for (schedules, key) in cases {
        assert_eq!(key_of(&with(&schedules, r#""schedule""#, JOB_RUN)), key);
    }
    let twice = r#""schedules":[{"kind":"a","min_interval_s":30,"max_jobs_per_tenant":1},{"kind":"a","min_interval_s":30,"max_jobs_per_tenant":1}],"#;
    assert_eq!(
        key_of(&with(twice, r#""schedule""#, JOB_RUN)),
        "schedules[1].kind"
    );
    let five: String = (0..5)
        .map(|i| format!(r#"{{"kind":"k{i}","min_interval_s":30,"max_jobs_per_tenant":1}}"#))
        .collect::<Vec<_>>()
        .join(",");
    assert_eq!(
        key_of(&with(
            &format!(r#""schedules":[{five}],"#),
            r#""schedule""#,
            JOB_RUN
        )),
        "schedules"
    );
}

#[test]
fn only_a_native_plugin_may_schedule() {
    let m = Manifest::parse(with(ONE, r#""schedule""#, JOB_RUN).as_bytes()).expect("parses");
    assert!(m.for_tier(Tier::Wasm).is_err());
    assert!(m.for_tier(Tier::Grpc).is_err());
}

#[test]
fn four_kinds_are_the_most_and_the_point_takes_four_kilobytes() {
    let four: String = (0..4)
        .map(|i| format!(r#"{{"kind":"k{i}","min_interval_s":30,"max_jobs_per_tenant":1}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let m = Manifest::parse(
        with(
            &format!(r#""schedules":[{four}],"#),
            r#""schedule""#,
            JOB_RUN,
        )
        .as_bytes(),
    )
    .expect("four are allowed");
    assert_eq!(m.schedules().len(), 4);
    let spec = oss_ext::point("job_run").expect("in the catalogue");
    assert_eq!((spec.max_in, spec.max_out), (4096, 0));
}

#[test]
fn the_bounds_are_inclusive() {
    for (from, to) in [("30", "10"), ("30", "86400"), ("100", "1"), ("100", "1000")] {
        let text = with(&ONE.replace(from, to), r#""schedule""#, JOB_RUN);
        assert!(Manifest::parse(text.as_bytes()).is_ok(), "{from} to {to}");
    }
}
