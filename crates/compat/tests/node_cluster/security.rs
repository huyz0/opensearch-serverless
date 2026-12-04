//! Recorded account and credential revocation outcomes.

use super::{replay_full, root};
use oss_compat::{Fixture, load_dir};

/// The recorded management scenario also exercises revocation through a
/// caller's own account. Replay its prerequisites and exact answers, without
/// the demo-configuration lists and cluster internals outside this contract.
#[test]
fn password_changes_and_user_deletion_revoke_as_the_stock_security_plugin_did() {
    let mut fixture = oss_compat::load_file(&root().join("compat/security-api/security-api.json"))
        .expect("recording");
    let steps = [
        "put user",
        "put user again",
        "patch one user",
        "patch one user add attribute",
        "put role",
        "put rolesmapping",
        "account as a created user",
        "change own password with a wrong current one",
        "change own password",
        "login with the old password",
        "login with the new password",
        "delete the user while mapped",
        "login after delete",
    ];
    fixture
        .steps
        .retain(|step| steps.contains(&step.name.as_str()));
    assert_eq!(fixture.steps.len(), steps.len());
    let failed = replay_full(fixture, false, true, false);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn an_assembled_node_answers_every_security_management_fixture_as_the_stock_plugin_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/security"))
        .expect("fixtures load")
        .into_iter()
        .filter(|(_, f)| f.name != "security authn and authz")
        .map(|(_, f)| f)
        .collect();
    assert_eq!(fixtures.len(), 5, "a fixture a kind");
    let failed: Vec<String> = fixtures
        .into_iter()
        .flat_map(|f| replay_full(f, false, true, false))
        .collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn an_assembled_node_authenticates_and_authorizes_as_the_stock_plugin_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/security"))
        .expect("fixtures load")
        .into_iter()
        .filter(|(_, f)| f.name == "security authn and authz")
        .map(|(_, f)| f)
        .collect();
    assert_eq!(fixtures.len(), 1);
    let failed: Vec<String> = fixtures
        .into_iter()
        .flat_map(|f| replay_full(f, false, true, false))
        .collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
