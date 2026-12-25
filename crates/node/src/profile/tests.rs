use super::*;

fn exit_three(_: &NodeSettings) -> ExitCode {
    ExitCode::from(3)
}

#[test]
fn no_name_and_serverless_choose_the_serverless_node() {
    for name in ["", "  ", "serverless"] {
        assert!(build(name, exit_three).is_ok(), "{name:?}");
    }
}

#[test]
fn stock_and_an_unknown_name_refuse_the_start_with_a_reason() {
    let stock = build("stock", exit_three).err().expect("refused");
    assert_eq!(
        stock,
        "[serverless.node.coordination] is stock, which this build cannot run yet"
    );
    let other = build("raft", exit_three).err().expect("refused");
    assert_eq!(
        other,
        "[serverless.node.coordination] is [raft], which is not one of serverless, stock"
    );
}

#[test]
fn the_seam_is_a_bootstrap_one_named_by_the_setting() {
    let row = COORDINATION.row();
    assert_eq!(row.id, "coordination");
    assert_eq!(row.setting_key, "OSS_NODE_COORDINATION");
    let names = include_str!("../boot/persisted/node_settings/names.tsv");
    assert!(names.contains(&format!(
        "{}\t{}",
        row.setting_key,
        COORDINATION_SETTING.key()
    )));
    assert_eq!(row.scope, Scope::Bootstrap);
    assert_eq!(row.default, "serverless");
    assert_eq!(row.valid, vec!["serverless"]);
}
