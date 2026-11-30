//! The keys only a native library states: `threading`, `panic` and
//! `allocator` (docs/specs/plugin-system, slice 5).

use oss_ext::Tier;
use oss_ext::manifest::{Allocator, Manifest, ManifestError, Threading};

fn with(plugin_extra: &str) -> String {
    format!(
        r#"{{"plugin":{{"id":"geo","version":"1.0.0","api":"1.0"{plugin_extra}}},"points":[{{"name":"rest","version":1}}]}}"#
    )
}

fn parse(text: &str) -> Result<Manifest, ManifestError> {
    Manifest::parse(text.as_bytes())
}

fn key_of(text: &str) -> String {
    match parse(text).expect_err("refused") {
        ManifestError::Invalid(e) => e.key().to_owned(),
        other => panic!("not a structural refusal: {other:?}"),
    }
}

#[test]
fn the_three_keys_are_read_when_stated() {
    let m = parse(&with(
        r#","threading":"concurrent","panic":"unwind","allocator":"host""#,
    ))
    .expect("parses");
    assert_eq!(m.threading(), Some(Threading::Concurrent));
    assert_eq!(m.allocator(), Allocator::Host);
    let m = parse(&with(r#","threading":"serial","allocator":"system""#)).expect("parses");
    assert_eq!(m.threading(), Some(Threading::Serial));
    assert_eq!(m.allocator(), Allocator::System);
}

#[test]
fn a_manifest_that_states_none_is_read_as_unstated_and_the_system_allocator() {
    let m = parse(&with("")).expect("parses");
    assert_eq!(m.threading(), None);
    assert_eq!(m.allocator(), Allocator::System);
}

#[test]
fn a_value_that_is_not_one_of_the_words_names_its_key() {
    assert_eq!(key_of(&with(r#","threading":"many""#)), "plugin.threading");
    assert_eq!(key_of(&with(r#","threading":1"#)), "plugin.threading");
    assert_eq!(key_of(&with(r#","panic":"explode""#)), "plugin.panic");
    assert_eq!(key_of(&with(r#","allocator":"mine""#)), "plugin.allocator");
}

#[test]
fn a_dynamic_library_needs_threading_and_is_refused_when_it_aborts() {
    let none = parse(&with("")).expect("parses");
    let e = none.for_dynamic_library().expect_err("needs threading");
    assert_eq!(e.key(), "plugin.threading");
    let abort = parse(&with(r#","threading":"serial","panic":"abort""#)).expect("parses");
    let e = abort.for_dynamic_library().expect_err("aborts");
    assert_eq!(e.key(), "plugin.panic");
    let good = parse(&with(r#","threading":"serial","panic":"unwind""#)).expect("parses");
    good.for_dynamic_library().expect("accepted");
    let unstated_panic = parse(&with(r#","threading":"concurrent""#)).expect("parses");
    unstated_panic
        .for_dynamic_library()
        .expect("unwind is the default");
}

#[test]
fn the_tiers_themselves_do_not_need_threading() {
    let none = parse(&with("")).expect("parses");
    none.for_tier(Tier::Wasm).expect("wasm");
    none.for_tier(Tier::Native).expect("a linked-in plugin");
}
