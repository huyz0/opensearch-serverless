//! `_train/{algorithm}`, `_train_predict/{algorithm}` and `_execute/{algorithm}`: the classic
//! algorithms. A name stock does not know is stock's 400; the sample calculator runs; every
//! other algorithm is refused 400 naming it.

use oss_ml::algorithm::{Refusal, calculate, known};
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Value, json};

use super::{MlService, bad, refuse};

/// The algorithm of the path, checked to be one stock knows.
fn algorithm(req: &Request<'_>) -> Result<String, RestError> {
    let name = req
        .path_param("algorithm")
        .map(std::borrow::Cow::into_owned)
        .unwrap_or_default();
    if known(&name) {
        Ok(name)
    } else {
        Err(refuse(
            400,
            "illegal_argument_exception",
            "Wrong function name",
        ))
    }
}

fn not_served(name: &str) -> RestError {
    refuse(
        400,
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!("The algorithm [{name}] is not served by this node"),
    )
}

impl MlService {
    /// `POST /_train/{algorithm}` and `POST /_train_predict/{algorithm}`.
    pub(crate) fn train_algorithm(
        &self,
        req: &mut Request<'_>,
        _resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        Err(not_served(&algorithm(req)?))
    }

    /// `POST /_execute/{algorithm}`.
    pub(crate) fn execute_algorithm(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let name = algorithm(req)?;
        let body = Self::body_or_empty(req)?;
        if !name.eq_ignore_ascii_case("local_sample_calculator") {
            return Err(not_served(&name));
        }
        let operation = body
            .get("operation")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("operation is required"))?;
        let input: Vec<f64> = match body.get("input_data") {
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_f64).collect(),
            _ => return Err(bad("input_data is required")),
        };
        match calculate(operation, &input) {
            Ok(result) => resp.send(200, JSON, json!({"result": result}).to_string().as_bytes()),
            Err(Refusal::Operation) => {
                let out = json!({"status": 400, "error": {
                    "type": "IllegalArgumentException",
                    "reason": "Invalid Request",
                    "details": "can't support this operation"}});
                resp.send(400, JSON, out.to_string().as_bytes())
            }
            Err(Refusal::Input) => Err(bad("input_data must not be empty")),
        }
    }
}
