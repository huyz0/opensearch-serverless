use super::tests::{env, held};
use super::{over, warnings};
use crate::boot::config::NodeConfig;

#[test]
fn the_tenant_knobs_and_the_shard_cap_come_from_the_register_and_their_variables_are_ignored_and_named()
 {
    let pairs = [
        ("OSS_TENANT_LEVELS", "off"),
        ("OSS_TENANT_BUDGET_SMALL", "5"),
        ("OSS_MAX_SHARDS", "7"),
    ];
    let set = held(&[
        ("serverless.tenant.levels", "enforce"),
        ("serverless.tenant.default_tier", "small"),
        ("serverless.tenant.budget.large", "3000"),
        ("serverless.tenant.budget.small", "30"),
        ("serverless.tenant.budget.standard", "300"),
        ("serverless.tenant.tick_millis", "500"),
        ("serverless.activation.max_shards", "64"),
    ]);
    let c = NodeConfig::from_lookup(over(env(&pairs), &set)).expect("valid");
    assert_eq!(c.tenant_levels, "enforce");
    assert_eq!(c.tenant_default_tier, "small");
    assert_eq!(c.tenant_budget_per_minute, 3000);
    assert_eq!(c.tenant_budget_small, 30);
    assert_eq!(c.tenant_budget_standard, 300);
    assert_eq!(c.tenant_tick_millis, 500);
    assert_eq!(c.max_shards, 64);
    let none = NodeConfig::from_lookup(over(env(&pairs), &held(&[]))).expect("valid");
    assert_eq!(none.tenant_levels, "observe", "not the environment's off");
    assert_eq!(none.tenant_default_tier, "");
    assert_eq!(none.tenant_budget_per_minute, 2000);
    assert_eq!(none.tenant_budget_small, 20, "not the environment's 5");
    assert_eq!(none.tenant_budget_standard, 200);
    assert_eq!(none.tenant_tick_millis, 10_000);
    assert_eq!(none.max_shards, 0, "not the environment's 7");
    let warned = warnings(&env(&pairs), &set);
    assert_eq!(warned.len(), 3, "{warned:?}");
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.tenant.levels"))
    );
    assert!(
        warned
            .iter()
            .any(|w| w.contains("serverless.activation.max_shards"))
    );
}

#[test]
fn a_tenant_value_the_setting_refuses_falls_back_to_its_default_and_is_named() {
    for (key, value) in [
        ("serverless.tenant.levels", "sometimes"),
        ("serverless.tenant.default_tier", "huge"),
        ("serverless.tenant.budget.small", "0"),
        ("serverless.tenant.tick_millis", "1"),
    ] {
        let bad = held(&[(key, value)]);
        let c = NodeConfig::from_lookup(over(env(&[]), &bad)).expect("valid");
        assert_eq!(
            (
                c.tenant_levels,
                c.tenant_default_tier,
                c.tenant_budget_small,
                c.tenant_tick_millis
            ),
            ("observe", "", 20, 10_000),
            "{key}"
        );
        assert!(warnings(&env(&[]), &bad).iter().any(|w| w.contains(key)));
    }
}

#[test]
fn an_empty_default_tier_in_the_register_takes_the_modes_own() {
    let set = held(&[("serverless.tenant.default_tier", "")]);
    let c = NodeConfig::from_lookup(over(env(&[]), &set)).expect("valid");
    assert_eq!(c.tenant_default_tier, "");
}
