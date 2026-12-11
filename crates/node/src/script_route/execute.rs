//! `POST|GET /_scripts/painless/_execute`: run a Painless script over its
//! `params` alone and answer what it returns, as the default `painless_test`
//! context of core's `PainlessExecuteAction` does.
//!
//! The answer is `{"result":"<text>"}`, the value as `Objects.toString` gives
//! it. The other contexts (`filter`, `score`), `context_setup` and a stored
//! script `id` are 501.

use lucene_painless::ingest::IngestError;
use lucene_painless::ir::Constant;
use oss_doc::mapping::json::{Json, parse as parse_json};
use oss_rest::{JSON, Request, Response, RestError, write_json_str};

use super::{MAX_SCRIPT_BYTES, bad};
use crate::route_util::{read_body, refuse};

/// The script and its parameters, from `{"script":{..},"context":..}`.
struct Asked {
    source: String,
    params: Constant,
}

fn not_served(what: &str) -> RestError {
    refuse(
        501,
        "not_implemented",
        // ALLOC: error path; one message.
        format!("{what} is not supported by _scripts/painless/_execute here"),
    )
}

fn constant(value: &Json) -> Constant {
    match value {
        Json::Null => Constant::Null,
        Json::Bool(b) => Constant::Bool(*b),
        Json::Num(text) => text.parse::<i64>().map_or_else(
            |_| Constant::Double(text.parse::<f64>().unwrap_or(0.0)),
            |n| i32::try_from(n).map_or(Constant::Long(n), Constant::Int),
        ),
        Json::Str(s) => Constant::Str(s.clone()),
        // ALLOC: one request's copy of its params, bounded by the body.
        Json::Arr(items) => Constant::List(items.iter().map(constant).collect()),
        Json::Obj(members) => Constant::Map(
            members
                .iter()
                // ALLOC: one request's copy of its params, bounded by the body.
                .map(|(k, v)| (Constant::Str(k.clone()), constant(v)))
                .collect(),
        ),
    }
}

impl Asked {
    fn read(body: &[u8]) -> Result<Self, RestError> {
        let Json::Obj(top) = parse_json(body).map_err(|e| bad(format!("invalid body: {e}")))?
        else {
            return Err(bad("the body must be an object"));
        };
        let mut script = None;
        for (name, value) in top {
            match (name.as_str(), value) {
                ("script", Json::Obj(members)) => script = Some(members),
                ("context", Json::Str(c)) if c == "painless_test" => {}
                ("context", Json::Str(c)) => return Err(not_served(&format!("the [{c}] context"))),
                ("context_setup", _) => return Err(not_served("[context_setup]")),
                _ => return Err(bad(format!("unknown field [{name}]"))),
            }
        }
        let script = script.ok_or_else(|| bad("[script] is required"))?;
        let (mut source, mut params) = (None, Constant::Map(Vec::new()));
        for (name, value) in script {
            match (name.as_str(), value) {
                ("source" | "inline", Json::Str(s)) => source = Some(s),
                ("lang", Json::Str(l)) if l == "painless" => {}
                ("lang", Json::Str(l)) => {
                    return Err(bad(format!("script_lang not supported [{l}]")));
                }
                ("params", value @ Json::Obj(_)) => params = constant(&value),
                ("id", _) => return Err(not_served("a stored script [id]")),
                ("options", Json::Obj(_)) => {}
                _ => {
                    return Err(bad(format!(
                        "unexpected or malformed script field [{name}]"
                    )));
                }
            }
        }
        let source = source
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("script [source] is required and must not be empty"))?;
        Ok(Self { source, params })
    }
}

/// The answer a script's failure becomes: core's `script_exception`.
fn failure(source: &str, error: &IngestError) -> RestError {
    let (status, kind, reason) = match error {
        IngestError::Compile { .. } => (400, "script_exception", "compile error"),
        IngestError::Thrown { .. } => (400, "script_exception", "runtime error"),
        _ => (501, "not_implemented", "unsupported"),
    };
    refuse(
        status,
        kind,
        // ALLOC: error path; one message.
        format!("{reason}: {error} (script [{source}])"),
    )
}

/// Serves one `_execute`.
pub(super) fn handle(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let body = read_body(
        req,
        MAX_SCRIPT_BYTES,
        "exceeded max allowed script size in bytes [65535]",
    )
    .map_err(|_| bad("exceeded max allowed script size in bytes [65535]"))?;
    let asked = Asked::read(&body)?;
    #[cfg(feature = "reader")]
    let native = oss_reader::painless_switch::native_compile();
    // The switch lives with the reader role: a node without it runs no Painless.
    #[cfg(not(feature = "reader"))]
    let native = false;
    if !native {
        return Err(refuse(
            501,
            "not_implemented",
            "Painless is not compiled on this node (serverless.scripting.painless.native_compile is off)",
        ));
    }
    let text = lucene_painless::painless_test::evaluate(&asked.source, &asked.params)
        .map_err(|e| failure(&asked.source, &e))?;
    let mut out = Vec::with_capacity(text.len().saturating_add(16));
    out.extend_from_slice(b"{\"result\":");
    write_json_str(&mut out, &text)?;
    out.push(b'}');
    resp.send(200, JSON, &out)
}
