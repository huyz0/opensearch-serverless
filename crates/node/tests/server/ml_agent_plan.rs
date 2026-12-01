//! docs/specs/ml-commons slice 5d: `agents/{id}/_execute` for `plan_execute_and_reflect`
//! agents: the planner's plan, the executor's steps, the reflection and the bound on steps.

use std::sync::Arc;

use oss_node::ml_route::{AgentLimits, MemoryStore};
use serde_json::{Value, json};

use super::ml_agent_chat::{Docs, OPENAI, answer, execute, llm_reading};
use super::ml_agent_run::{Rig, agent_of, ok, rig_with};
use super::ml_predict::Fixture;

/// A model that plans one step, then, once a step's result is shown, returns `result`; as the
/// executor it answers `step done`. With `endless` it plans a step every time.
fn model(result: &'static str, endless: bool) -> Fixture {
    Fixture::start(Box::new(move |seen| {
        let body: Value = serde_json::from_str(&seen.body).unwrap();
        let user = body["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .to_owned();
        let text = if !user.contains("Objective:") {
            "step done".to_owned()
        } else if user.contains("<step-1-result>") && !endless {
            json!({"result": result}).to_string()
        } else if result == "bad" {
            "not json".to_owned()
        } else {
            format!(
                "```json\n{}\n```",
                json!({"steps": ["step one"], "result": ""})
            )
        };
        let reply = json!({"choices": [{"message": {"role": "assistant", "content": text}}]});
        (200, reply.to_string())
    }))
}

fn planner(r: &Rig, model_id: &str, extra: &Value) -> String {
    let mut parameters = json!({"_llm_interface": OPENAI});
    for (k, v) in extra.as_object().unwrap() {
        parameters[k] = v.clone();
    }
    agent_of(
        r,
        &json!({"name": "p", "type": "plan_execute_and_reflect", "description": "d",
            "llm": {"model_id": model_id}, "parameters": parameters,
            "tools": [{"type": "WriteToScratchPadTool", "name": "pad"}],
            "memory": {"type": "conversation_index"}}),
    )
}

fn rig(f: &Fixture, docs: Option<Arc<Docs>>) -> (Rig, String) {
    let r = rig_with(
        f.port,
        AgentLimits::default(),
        false,
        docs.map(|d| d as Arc<dyn MemoryStore>),
    );
    let id = llm_reading(&r, f.port, "prompt");
    (r, id)
}

#[test]
fn a_plan_is_run_step_by_step_and_the_planners_result_is_the_answer() {
    let f = model("the final answer", false);
    let docs = Arc::new(Docs::default());
    let (r, m) = rig(&f, Some(Arc::clone(&docs)));
    let id = planner(&r, &m, &json!({}));
    let out = ok(&execute(&r, &id, &json!({"question": "do the thing"})));
    let items = out["inference_results"][0]["output"].as_array().unwrap();
    let names: Vec<&str> = items.iter().map(|i| i["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "memory_id",
            "parent_interaction_id",
            "executor_agent_memory_id",
            "executor_agent_parent_interaction_id",
            "response"
        ],
        "{out}"
    );
    assert_eq!(answer(&out), "the final answer");
    let parent = items[1]["result"].as_str().unwrap();
    let all = docs.0.lock().unwrap();
    let turn = all.iter().find(|(_, id, _)| id == parent).unwrap();
    assert_eq!(turn.2["input"], "do the thing");
    assert_eq!(turn.2["response"], "the final answer");
    let trace = all
        .iter()
        .find(|(_, _, s)| s["origin"] == "PlanExecuteReflect Agent")
        .unwrap();
    assert_eq!(trace.2["input"], "step one");
    assert!(
        trace.2["response"]
            .as_str()
            .unwrap()
            .starts_with("step done\n<step-traces>")
    );
    // Three planner or executor calls: plan, step, revise; the executor's own turn is separate.
    drop(all);
    let seen = f.requests();
    assert_eq!(seen.len(), 3);
    assert!(seen[2].body.contains("<step-1-result>"), "{}", seen[2].body);
}

#[test]
fn a_plan_past_max_steps_stops_and_says_where() {
    let f = model("unused", true);
    let (r, m) = rig(&f, Some(Arc::new(Docs::default())));
    let id = planner(&r, &m, &json!({"max_steps": "1"}));
    let out = ok(&execute(&r, &id, &json!({"question": "q"})));
    let text = answer(&out).as_str().unwrap();
    assert!(
        text.starts_with("Max Steps Limit (1) Reached. Use memory_id with same task to restart."),
        "{text}"
    );
    assert!(text.contains("<step-1>"), "{text}");
    assert_eq!(f.requests().len(), 2);
}

#[test]
fn what_stock_refuses_is_refused_with_its_text() {
    let f = model("bad", false);
    let (r, m) = rig(&f, Some(Arc::new(Docs::default())));
    let id = planner(&r, &m, &json!({}));
    let bad = execute(&r, &id, &json!({"question": "q"}));
    assert_eq!(bad.status, 500, "{}", bad.text());
    assert!(
        bad.text()
            .contains("Failed to parse LLM output due to invalid JSON")
    );
    let none = execute(&r, &id, &json!({}));
    assert_eq!(none.status, 400, "{}", none.text());
    let other = execute(&r, &id, &json!({"question": "q", "_llm_interface": "x"}));
    assert_eq!(other.status, 501, "{}", other.text());
    assert!(other.text().contains("needs a supported _llm_interface"));
}
