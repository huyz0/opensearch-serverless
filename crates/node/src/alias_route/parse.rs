//! Reading what an alias request asks for: literal names, the write flag and
//! the list of actions.

use std::collections::HashSet;

use oss_coordinator::indices::admin::check_name;
use oss_doc::mapping::json::{Json, parse as parse_json};
use oss_rest::json::{Completion, Limits, Token, TokenSink, Tokenizer};
use oss_rest::{Exception, Request, RestError};

pub(super) fn refuse(status: u16, kind: &'static str, reason: impl Into<String>) -> RestError {
    RestError::exception(status, Exception::new(kind, reason))
}

pub(super) fn unsupported(reason: impl Into<String>) -> RestError {
    refuse(501, "unsupported_alias_option", reason)
}

pub(super) fn ack_timeout(req: &Request<'_>) -> Result<(), RestError> {
    if let Some(value) = req.param("timeout") {
        time_value(&value, "timeout")?;
    }
    Ok(())
}

pub(super) fn manager_timeout(req: &Request<'_>) -> Result<(), RestError> {
    let preferred = req.param("cluster_manager_timeout");
    if let Some(value) = &preferred {
        time_value(value, "cluster_manager_timeout")?;
    }
    if let Some(value) = req.param("master_timeout") {
        if preferred.is_some() {
            return Err(refuse(
                400,
                "parse_exception",
                "Please only use one of the request parameters [master_timeout, cluster_manager_timeout].",
            ));
        }
        time_value(&value, "master_timeout")?;
    }
    Ok(())
}

fn time_value(value: &str, param: &str) -> Result<(), RestError> {
    oss_coordinator::indices::time_value::parse_with_cause(value, param)
        .map(|_| ())
        .map_err(|(reason, number)| {
            let Some(number) = number else {
                return RestError::illegal_argument(reason);
            };
            // ALLOC: one numeric cause bounded by the timeout parameter.
            let cause = Exception::new(
                "number_format_exception",
                format!("For input string: \"{number}\""),
            );
            RestError::exception(
                400,
                Exception::new("illegal_argument_exception", reason).caused_by(cause),
            )
        })
}

/// One change of one alias.
pub(super) struct Change {
    pub(super) add: bool,
    pub(super) index: String,
    pub(super) alias: String,
    pub(super) write: Option<bool>,
}

/// Resolves the names the PUT/POST request supplies in the path, query or body.
pub(super) fn parse_put(req: &mut Request<'_>, body: &[u8]) -> Result<Change, RestError> {
    let mut fields = PutFields::default();
    if !body.is_empty() {
        // ALLOC: the tokenizer's buffers and distinct member names. A
        // member takes at least seven wire bytes, and keys are retained once.
        req.body()
            .reserve(body.len().saturating_mul(24).saturating_add(8 << 10))?;
        let mut tokenizer = Tokenizer::new(Limits {
            max_depth: 64,
            max_key_bytes: body.len().min(50_000),
            string_chunk: body.len().max(4),
            ..Limits::default()
        });
        tokenizer.feed(body, &mut fields)?;
        if tokenizer.finish(&mut fields)? == Completion::Empty {
            return Err(RestError::illegal_argument("No index alias is specified"));
        }
    }
    let index = fields
        .index
        .map(Into::into)
        .or_else(|| req.path_param("index").or_else(|| req.param("index")));
    let alias = fields
        .alias
        .map(Into::into)
        .or_else(|| req.path_param("name").or_else(|| req.param("name")));
    let index = index
        .filter(|name| !name.is_empty())
        .ok_or_else(|| RestError::illegal_argument("[indices] can't be empty"))?;
    let alias = alias
        .filter(|name| !name.is_empty())
        .ok_or_else(|| RestError::illegal_argument("[alias] can't be empty string"))?;
    check_literal(&index)?;
    check_literal(&alias)?;
    req.body()
        .reserve(index.len().saturating_add(alias.len()))?;
    // ALLOC: the two selected names, bounded and reserved above.
    Ok(Change {
        add: true,
        index: index.into_owned(),
        alias: alias.into_owned(),
        write: fields.write,
    })
}

#[derive(Default)]
struct PutFields {
    index: Option<String>,
    alias: Option<String>,
    write: Option<bool>,
    key: String,
    keys: HashSet<String>,
    started: bool,
}

impl TokenSink for PutFields {
    type Error = RestError;

    fn token(&mut self, token: Token<'_>) -> Result<(), RestError> {
        if !self.started {
            self.started = true;
            return if token == Token::StartObject {
                Ok(())
            } else {
                Err(RestError::illegal_argument("the body must be an object"))
            };
        }
        match token {
            Token::Key(key) => {
                // ALLOC: one copy per member and one buffer for the current member.
                if !self.keys.insert(key.to_owned()) {
                    return Err(RestError::json_parse(format!("Duplicate field '{key}'")));
                }
                self.key.clear();
                self.key.push_str(key);
                Ok(())
            }
            Token::Null | Token::StartArray | Token::EndArray | Token::EndObject => Ok(()),
            Token::StartObject if self.key == "filter" => Err(unsupported(
                "[filter] on an alias is not supported by this node",
            )),
            Token::StartObject => Err(self.unknown()),
            Token::Str { text, last: true } | Token::Number(text) => self.value(token, text),
            Token::Bool(flag) => self.value(token, if flag { "true" } else { "false" }),
            Token::Str { last: false, .. } => Err(RestError::illegal_argument(
                "an alias value exceeds the request limit",
            )),
        }
    }
}

impl PutFields {
    fn unknown(&self) -> RestError {
        // ALLOC: an error with one key bounded by the body.
        RestError::illegal_argument(format!("unknown field [{}]", self.key))
    }

    fn value(&mut self, token: Token<'_>, text: &str) -> Result<(), RestError> {
        match self.key.as_str() {
            // ALLOC: at most two names retained, bounded by the recorded body.
            "index" => self.index = Some(text.to_owned()),
            "alias" => self.alias = Some(text.to_owned()),
            "is_write_index" => {
                self.write = Some(match token {
                    Token::Bool(flag) => flag,
                    Token::Str { .. } if text == "true" => true,
                    Token::Str { .. } if text == "false" => false,
                    Token::Str { .. } => {
                        return Err(RestError::illegal_argument(format!(
                            "Failed to parse value [{text}] as only [true] or [false] are allowed."
                        )));
                    }
                    _ => {
                        return Err(RestError::illegal_argument(
                            "[is_write_index] must be a boolean",
                        ));
                    }
                });
            }
            "filter" | "routing" | "index_routing" | "indexRouting" | "index-routing"
            | "search_routing" | "searchRouting" | "search-routing" | "is_hidden" => {
                return Err(unsupported(format!(
                    "[{}] on an alias is not supported by this node",
                    self.key
                )));
            }
            _ => return Err(self.unknown()),
        }
        Ok(())
    }
}

/// The body keys of an alias that this node refuses by name.
const REFUSED_KEYS: &[&str] = &[
    "filter",
    "routing",
    "index_routing",
    "search_routing",
    "is_hidden",
    "must_exist",
];

pub(super) fn write_flag(object: &[(String, Json)]) -> Result<Option<bool>, RestError> {
    if let Some(key) = REFUSED_KEYS.iter().find(|k| {
        object
            .iter()
            .any(|(name, v)| name == **k && *v != Json::Null)
    }) {
        return Err(unsupported(format!(
            "[{key}] on an alias is not supported by this node"
        )));
    }
    match object.iter().find(|(k, _)| k == "is_write_index") {
        None | Some((_, Json::Null)) => Ok(None),
        Some((_, Json::Bool(b))) => Ok(Some(*b)),
        Some(_) => Err(RestError::illegal_argument(
            "[is_write_index] must be a boolean",
        )),
    }
}

/// The names under `singular` or `plural` of one action, literal each.
pub(super) fn named(
    action: &[(String, Json)],
    singular: &str,
    plural: &str,
) -> Result<Vec<String>, RestError> {
    let mut out = Vec::new();
    for (key, many) in [(singular, false), (plural, true)] {
        match action.iter().find(|(k, _)| k == key).map(|(_, v)| v) {
            None => {}
            Some(Json::Str(s)) => out.push(s.clone()),
            Some(Json::Arr(items)) if many => {
                for item in items {
                    let Json::Str(s) = item else {
                        return Err(RestError::illegal_argument(format!(
                            "[{key}] must hold strings"
                        )));
                    };
                    out.push(s.clone());
                }
            }
            Some(_) => {
                return Err(RestError::illegal_argument(format!("[{key}] is malformed")));
            }
        }
    }
    if out.is_empty() {
        return Err(RestError::illegal_argument(format!(
            "[{singular}] or [{plural}] is required"
        )));
    }
    for name in &out {
        check_literal(name)?;
    }
    Ok(out)
}

pub(super) fn parse_actions(body: &[u8]) -> Result<Vec<Change>, RestError> {
    let bad = |reason: &str| RestError::illegal_argument(reason.to_owned());
    let parsed =
        parse_json(body).map_err(|e| RestError::illegal_argument(format!("invalid body: {e}")))?;
    let Json::Obj(top) = parsed else {
        return Err(bad("the body must be an object"));
    };
    let Some((_, Json::Arr(actions))) = top.iter().find(|(k, _)| k == "actions") else {
        return Err(bad("[actions] is required"));
    };
    let mut changes = Vec::new();
    for action in actions {
        let Json::Obj(members) = action else {
            return Err(bad("an action names one of add or remove"));
        };
        let [(kind, spec)] = members.as_slice() else {
            return Err(bad("an action names one of add or remove"));
        };
        let add = match kind.as_str() {
            "add" => true,
            "remove" => false,
            "remove_index" => return Err(unsupported("[remove_index] is not supported")),
            other => {
                return Err(RestError::illegal_argument(format!(
                    "unknown action [{other}]"
                )));
            }
        };
        let Json::Obj(spec) = spec else {
            return Err(bad("an action's body must be an object"));
        };
        let write = write_flag(spec)?;
        let indices = named(spec, "index", "indices")?;
        let aliases = named(spec, "alias", "aliases")?;
        for index in &indices {
            for alias in &aliases {
                changes.push(Change {
                    add,
                    index: index.clone(),
                    alias: alias.clone(),
                    write,
                });
            }
        }
    }
    Ok(changes)
}

/// A literal name: no pattern, `_all`, comma list or reserved prefix.
pub(super) fn literal(req: &oss_rest::Request<'_>, param: &str) -> Result<String, RestError> {
    let name = req
        .path_param(param)
        .ok_or_else(|| RestError::illegal_argument(format!("a {param} is required")))?;
    check_literal(&name)?;
    Ok(name.into_owned())
}

pub(super) fn check_literal(name: &str) -> Result<(), RestError> {
    if name.contains(['*', ',']) {
        return Err(unsupported(format!(
            "[{name}] is a pattern or a list: aliases are addressed by literal name, a pattern needs a listing"
        )));
    }
    check_name(name, true).map_err(|r| refuse(r.status, r.kind, r.reason))
}
