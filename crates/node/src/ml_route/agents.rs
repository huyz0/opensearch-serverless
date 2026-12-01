//! Agents: the definitions `agents/{id}/_execute` runs, one document each of the
//! `ml/agents/` set. The checks and merges are `oss_ml::agent`'s; this stores them.

use oss_format::DocKind;
use oss_ml::agent::{AgentError, executor_of, is_planner, parse, update_fields};
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::{MlService, bad, failed, fresh_id, now_millis, refuse};

/// What every agent shows as its `_index`.
const INDEX: &str = ".plugins-ml-agent";
/// The fields of an agent in the order stock writes them.
const ORDER: [&str; 11] = [
    "name",
    "type",
    "description",
    "llm",
    "tools",
    "parameters",
    "memory",
    "created_time",
    "last_updated_time",
    "app_type",
    "is_hidden",
];

fn refused(e: AgentError) -> RestError {
    match e {
        AgentError::Bad(reason) => bad(reason),
        AgentError::Server(reason) => refuse(500, "status_exception", reason),
    }
}

fn index_result(id: &str, result: &str) -> Value {
    json!({
        "_index": INDEX, "_id": id, "_version": 1, "result": result,
        "forced_refresh": true,
        "_shards": {"total": 1, "successful": 1, "failed": 0},
        "_seq_no": 0, "_primary_term": 1,
    })
}

fn not_found(reason: String) -> RestError {
    refuse(404, "status_exception", reason)
}

impl MlService {
    pub(super) fn agent_id(req: &Request<'_>) -> Result<String, RestError> {
        req.path_param("agent_id")
            .map(std::borrow::Cow::into_owned)
            .ok_or_else(|| bad("an agent id is required"))
    }

    fn write_agent(
        &self,
        id: &str,
        agent: &Map<String, Value>,
        create: bool,
        marker: &mut [u8],
    ) -> Result<(), RestError> {
        // ALLOC: the document's text, at most the kind's bound, checked by the put.
        let bytes = Value::Object(agent.clone()).to_string().into_bytes();
        self.set_of(DocKind::MlAgents)?
            .put_counted(id, &bytes, create, marker)
            .map(|_| ())
            .map_err(|e| failed(&e))
    }

    /// `POST /agents/_register`: the new agent's id. A planner is stored with the
    /// conversational agent it runs its steps through.
    pub(crate) fn register_agent(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let mut agent = parse(&Self::body(req)?).map_err(refused)?;
        let t = now_millis();
        agent.insert("created_time".into(), json!(t));
        agent.insert("last_updated_time".into(), json!(t));
        agent.insert("is_hidden".into(), json!(false));
        let mut marker = self.marker(req)?;
        if is_planner(&agent) {
            let mut executor = executor_of(&agent);
            executor.insert("created_time".into(), json!(t));
            executor.insert("last_updated_time".into(), json!(t));
            executor.insert("is_hidden".into(), json!(false));
            let executor_id = fresh_id()?;
            self.write_agent(&executor_id, &executor, true, &mut marker)?;
            let mut parameters = agent
                .get("parameters")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            parameters.insert("executor_agent_id".into(), json!(executor_id));
            agent.insert("parameters".into(), Value::Object(parameters));
        }
        let id = fresh_id()?;
        self.write_agent(&id, &agent, true, &mut marker)?;
        resp.send(200, JSON, json!({"agent_id": id}).to_string().as_bytes())
    }

    /// `GET /agents/{id}`.
    pub(crate) fn get_agent(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::agent_id(req)?;
        let mut marker = self.marker(req)?;
        let mut doc = Self::doc_buffer(req)?;
        let agent = self
            .stored_in(DocKind::MlAgents, &id, &mut marker, &mut doc)?
            .ok_or_else(|| {
                // ALLOC: error path; one message.
                not_found(format!(
                    "Failed to find agent with the provided agent id: {id}"
                ))
            })?;
        let ordered: Map<String, Value> = ORDER
            .iter()
            .filter_map(|k| {
                agent
                    .get(*k)
                    .filter(|v| !v.is_null())
                    .map(|v| ((*k).to_owned(), v.clone()))
            })
            .collect();
        resp.send(200, JSON, Value::Object(ordered).to_string().as_bytes())
    }

    /// `PUT /agents/{id}`: the fields of the body merged into the agent.
    pub(crate) fn update_agent(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::agent_id(req)?;
        let body = Self::body(req)?;
        let mut marker = self.marker(req)?;
        let mut doc = Self::doc_buffer(req)?;
        let mut agent = self
            .stored_in(DocKind::MlAgents, &id, &mut marker, &mut doc)?
            // ALLOC: error path; one message.
            .ok_or_else(|| not_found(format!("Failed to get agent with ID {id}")))?;
        let mut fields = update_fields(&agent, &body).map_err(refused)?;
        fields.insert("last_updated_time".into(), json!(now_millis()));
        agent.extend(fields);
        self.write_agent(&id, &agent, false, &mut marker)?;
        resp.send(
            200,
            JSON,
            index_result(&id, "updated").to_string().as_bytes(),
        )
    }

    /// `DELETE /agents/{id}`.
    pub(crate) fn delete_agent(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::agent_id(req)?;
        let mut marker = self.marker(req)?;
        if !self
            .set_of(DocKind::MlAgents)?
            .delete(&id, &mut marker)
            .map_err(|e| failed(&e))?
        {
            return Err(not_found("Fail to find ml agent".to_owned()));
        }
        resp.send(
            200,
            JSON,
            index_result(&id, "deleted").to_string().as_bytes(),
        )
    }

    /// `GET|POST /agents/_search`.
    pub(crate) fn search_agents(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.search_set(DocKind::MlAgents, INDEX, req, resp)
    }
}
