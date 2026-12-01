//! The native opt-out (docs/specs/plugin-system AC-32): with
//! `serverless.plugins.native.enabled` false no library file is read and an
//! entry naming one is ignored; unset, it is on.

use oss_blob::Emulator;

use super::NativeStuck;
use super::assemble::{configured_modules, native_ignored};
use crate::plugins::Policy;

const POLICY: &str = r#"{"plugins":[
{"id":"nolib","tier":"native","library":"/nonexistent/oss-optout-test.so","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
{"id":"linked","tier":"native"}]}"#;

fn modules(native: bool) -> Vec<String> {
    let store = Emulator::new(1 << 20, 1);
    let config = oss_mem::BudgetConfig::new(64 << 20);
    let budget = oss_mem::MemoryBudget::new(&config);
    let mut names: Vec<String> = configured_modules(
        POLICY,
        &store,
        "base",
        &budget,
        false,
        native,
        NativeStuck::default(),
    )
    .into_keys()
    .collect();
    names.sort();
    names
}

#[test]
fn off_reads_no_library_and_on_tries_the_one_the_policy_names() {
    assert!(
        modules(false).is_empty(),
        "off: nothing loaded, nothing read"
    );
    // On, the library is tried: it is missing, so it is registered as refused.
    assert_eq!(modules(true), ["nolib"]);
}

#[test]
fn the_ignored_entries_are_those_that_name_a_library() {
    let policy = Policy::parse(POLICY).expect("policy");
    assert_eq!(native_ignored(&policy), ["nolib"]);
}

#[test]
fn the_setting_is_on_by_default() {
    assert!(crate::plugins_native_setting::NATIVE_ENABLED.default());
}
