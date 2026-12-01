use super::*;

fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn the_prompts_are_stocks_and_the_default_system_prompt_stands_alone() {
    assert!(prompt("planner_prompt_template").contains("${parameters.user_prompt}"));
    assert!(!prompt("planner_system_prompt").is_empty());
    assert_eq!(prompt("missing"), "");
    assert_eq!(
        planner_system_prompt(&params(&[]), None),
        prompt("planner_system_prompt")
    );
    assert_eq!(planner_system_prompt(&params(&[]), Some("mine")), "mine");
    assert_eq!(
        planner_system_prompt(&params(&[]), Some("")),
        prompt("planner_system_prompt")
    );
}

#[test]
fn a_prefix_a_result_format_or_rules_rebuild_the_system_prompt() {
    let p = planner_system_prompt(
        &params(&[
            ("planner_system_prompt_prefix", "PRE"),
            ("important_rules_expand", "RULES"),
        ]),
        Some("ignored"),
    );
    assert!(p.starts_with("PRE\n"));
    assert!(p.contains(prompt("planner_core")));
    assert!(p.contains(prompt("format_result")));
    assert!(p.ends_with("RULES\n"));
    let q = planner_system_prompt(&params(&[("result_expand_and_override", "RES")]), None);
    assert!(q.starts_with(prompt("planner_header")));
    assert!(q.contains("RES") && !q.contains(prompt("format_result")));
}

#[test]
fn tools_are_numbered_and_parameters_substituted() {
    let t = tools_prompt(&[("a".into(), "does a".into()), ("b".into(), "does b".into())]);
    assert!(t.contains("Tool 1 - a: does a\n\nTool 2 - b: does b\n\n"));
    assert!(t.ends_with("Only use tools to create the plan.\n\n"));
    assert_eq!(
        substitute(
            "x ${parameters.q} ${parameters.q} ${parameters.z}",
            &params(&[("q", "1")])
        ),
        "x 1 1 ${parameters.z}"
    );
}

#[test]
fn a_plan_is_read_from_json_with_or_without_a_fence() {
    assert_eq!(
        read("{\"steps\":[\"a\",\"b\"],\"result\":\"\"}"),
        Ok(Plan::Steps(vec!["a".into(), "b".into()]))
    );
    assert_eq!(
        read("text\n```json\n{\"result\":\"done\"}\n```\nmore"),
        Ok(Plan::Result("done".into()))
    );
    assert_eq!(
        read("```json\n{\"steps\":[1]}"),
        Ok(Plan::Steps(vec!["1".into()]))
    );
    assert_eq!(read("{\"result\":3}"), Ok(Plan::Result("3".into())));
}

#[test]
fn a_plan_stock_refuses_is_refused_with_its_text() {
    assert_eq!(
        read("nope"),
        Err("Failed to parse LLM output due to invalid JSON".into())
    );
    assert_eq!(
        read("[1]"),
        Err("Failed to parse LLM output due to invalid JSON".into())
    );
    assert_eq!(
        read("{\"x\":1}"),
        Err("Missing required fields 'steps' and 'result' in JSON response".into())
    );
    assert!(read("{\"steps\":[],\"result\":\"\"}").is_err());
}

#[test]
fn a_finished_step_is_two_blocks() {
    let (step, result, text) = step_blocks(2, "do", "ok");
    assert_eq!(step, "\n<step-2>\ndo\n</step-2>\n");
    assert!(result.starts_with("\n<step-2-result>\nok\n<step-traces>"));
    assert_eq!(text, "ok\n<step-traces>\n\n</step-traces>\n");
}
