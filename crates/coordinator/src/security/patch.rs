//! RFC 6902 patches of security documents: `add`, `remove` and `replace`
//! (the plugin supports no more) over one document, and the bulk form whose paths start with a
//! document name.
//!
//! The patch is applied to the stored document and the result is checked as
//! a `PUT` body is, so a patch can never store what a put would refuse.

use oss_doc::mapping::json::{Json, parse, write_str};

use super::{Answer, Kind, validate};

/// What one operation does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Add,
    Remove,
    Replace,
}

/// One parsed operation: a verb, the path as unescaped tokens, and a value.
#[derive(Debug, Clone, PartialEq)]
pub struct Op {
    verb: Verb,
    tokens: Vec<String>,
    value: Option<Json>,
}

fn bad(message: &str) -> Answer {
    // ALLOC: error path; one message.
    let mut text = String::new();
    write_str(&mut text, message);
    Answer {
        status: 400,
        // ALLOC: error path; one message.
        body: format!(r#"{{"status":"BAD_REQUEST","message":{text}}}"#),
    }
}

fn missing_field(name: &str) -> Answer {
    // ALLOC: error path; one message.
    let mut text = String::new();
    write_str(&mut text, name);
    let inner = text
        .get(1..text.len().saturating_sub(1))
        .unwrap_or_default();
    Answer {
        status: 400,
        // ALLOC: error path; one message.
        body: format!(r#"{{"status":"BAD_REQUEST","message":"Missing field \"{inner}\""}}"#),
    }
}

fn not_found() -> Answer {
    Answer {
        status: 404,
        // ALLOC: error path; one message.
        body: r#"{"status":"NOT_FOUND","message":"Resource not found."}"#.to_owned(),
    }
}

/// The tokens of a JSON pointer: `""` is the document, `/a/b` its member
/// `b` of `a`, with `~1` for `/` and `~0` for `~`.
fn pointer(path: &str) -> Result<Vec<String>, Answer> {
    if path.is_empty() {
        // ALLOC: error path and patch parse; bounded by the 1 MiB body.
        return Ok(Vec::new());
    }
    let Some(rest) = path.strip_prefix('/') else {
        return Err(bad("A patch path must be empty or start with '/'."));
    };
    Ok(rest
        .split('/')
        // ALLOC: one token a path segment, bounded by the 1 MiB body.
        .map(|t| t.replace("~1", "/").replace("~0", "~"))
        // ALLOC: one token a path segment, bounded by the 1 MiB body.
        .collect())
}

fn compile(item: &Json) -> Result<Op, Answer> {
    let Json::Obj(_) = item else {
        return Err(bad("A patch operation must be an object."));
    };
    let verb = match item.get("op") {
        Some(Json::Str(s)) if s == "add" => Verb::Add,
        Some(Json::Str(s)) if s == "remove" => Verb::Remove,
        Some(Json::Str(s)) if s == "replace" => Verb::Replace,
        Some(Json::Str(s)) => {
            // ALLOC: error path; one message.
            return Err(bad(&format!(
                "Unsupported patch operation: {s}. Supported are: add,remove,replace"
            )));
        }
        _ => return Err(bad("A patch operation needs an 'op'.")),
    };
    let Some(Json::Str(path)) = item.get("path") else {
        return Err(bad("A patch operation needs a 'path'."));
    };
    let value = item.get("value").cloned();
    if matches!(verb, Verb::Add | Verb::Replace) && value.is_none() {
        return Err(bad("A patch operation needs a 'value'."));
    }
    Ok(Op {
        verb,
        tokens: pointer(path)?,
        value,
    })
}

/// Parses an RFC 6902 array of `add`, `remove` and `replace` operations.
///
/// # Errors
///
/// `400` for anything else.
pub fn parse_ops(body: &[u8]) -> Result<Vec<Op>, Answer> {
    let Ok(Json::Arr(items)) = parse(body) else {
        return Err(bad("Wrong request body"));
    };
    // ALLOC: one operation each, bounded by the 1 MiB body.
    items.iter().map(compile).collect()
}

fn index(token: &str, len: usize, allow_end: bool) -> Result<usize, Answer> {
    if allow_end && token == "-" {
        return Ok(len);
    }
    let plain = token == "0"
        || (!token.starts_with('0')
            && token.bytes().all(|b| b.is_ascii_digit())
            && !token.is_empty());
    match token.parse::<usize>() {
        Ok(i) if plain && (i < len || (allow_end && i == len)) => Ok(i),
        // ALLOC: error path; one message.
        _ => Err(bad(&format!("Array index {token} is out of bounds"))),
    }
}

fn child<'a>(node: &'a mut Json, token: &str) -> Result<&'a mut Json, Answer> {
    match node {
        Json::Obj(members) => members
            .iter_mut()
            .find(|(k, _)| k == token)
            .map(|(_, v)| v)
            .ok_or_else(|| missing_field(token)),
        Json::Arr(items) => {
            let at = index(token, items.len(), false)?;
            items.get_mut(at).ok_or_else(|| missing_field(token))
        }
        _ => Err(bad(
            "A patch path goes through a value that has no members.",
        )),
    }
}

fn step(root: &mut Json, op: &Op) -> Result<(), Answer> {
    let Some((last, parents)) = op.tokens.split_last() else {
        return Err(bad("unreachable"));
    };
    let mut node = root;
    for token in parents {
        node = child(node, token)?;
    }
    let value = op.value.clone();
    match (op.verb, node) {
        (Verb::Add, Json::Obj(members)) => {
            let value = value.unwrap_or(Json::Null);
            match members.iter_mut().find(|(k, _)| k == last) {
                Some((_, slot)) => *slot = value,
                // ALLOC: one member a patch operation, bounded by the 1 MiB body.
                None => members.push((last.clone(), value)),
            }
            Ok(())
        }
        (Verb::Add, Json::Arr(items)) => {
            let at = index(last, items.len(), true)?;
            items.insert(at, value.unwrap_or(Json::Null));
            Ok(())
        }
        (Verb::Replace, Json::Obj(members)) => {
            let slot = members
                .iter_mut()
                .find(|(k, _)| k == last)
                .ok_or_else(|| missing_field(last))?;
            slot.1 = value.unwrap_or(Json::Null);
            Ok(())
        }
        (Verb::Replace, Json::Arr(items)) => {
            let at = index(last, items.len(), false)?;
            if let Some(slot) = items.get_mut(at) {
                *slot = value.unwrap_or(Json::Null);
            }
            Ok(())
        }
        (Verb::Remove, Json::Obj(members)) => {
            let before = members.len();
            members.retain(|(k, _)| k != last);
            if members.len() == before {
                return Err(bad("A patch path is not in the document."));
            }
            Ok(())
        }
        (Verb::Remove, Json::Arr(items)) => {
            let at = index(last, items.len(), false)?;
            items.remove(at);
            Ok(())
        }
        _ => Err(bad(
            "A patch path goes through a value that has no members.",
        )),
    }
}

/// Applies `ops` to `doc` (`None` is a document that is not there) and
/// returns the result: `None` when the whole document was removed.
///
/// # Errors
///
/// `400` for a path that is not in the document, a failed `test` or an
/// index that is not there; `404` for an operation inside a document that
/// is not there.
pub fn apply_ops(doc: Option<Json>, ops: &[Op]) -> Result<Option<Json>, Answer> {
    let mut root = doc;
    for op in ops {
        if op.tokens.is_empty() {
            root = match (op.verb, root) {
                (Verb::Add, _) => op.value.clone(),
                (Verb::Replace, Some(_)) => op.value.clone(),
                (Verb::Remove, Some(_)) => None,
                // Removing what is not there changes nothing.
                (Verb::Remove, None) => None,
                (_, None) => return Err(not_found()),
            };
        } else {
            let Some(found) = root.as_mut() else {
                return Err(not_found());
            };
            step(found, op)?;
        }
    }
    Ok(root)
}

/// Patches the stored `doc` of `kind` with the RFC 6902 array `body` and
/// checks the result as a `PUT` body is checked.
///
/// # Errors
///
/// The `400` of a patch that is not an array of supported operations, does
/// not apply, or leaves a document `PUT` would refuse.
pub fn patch_document(kind: Kind, doc: Json, body: &[u8]) -> Result<Json, Answer> {
    let ops = parse_ops(body)?;
    let Some(patched) = apply_ops(Some(doc), &ops)? else {
        return Err(bad("A patch cannot remove the document it patches."));
    };
    // ALLOC: one copy of the patched document, bounded by the 1 MiB body.
    validate(kind, patched.to_json().as_bytes())
}

/// Splits a bulk patch by document: `/name` is the whole document and
/// `/name/key` is inside it. Names come in the order first seen; the
/// operations of a name keep their order, with the name taken off the path.
///
/// # Errors
///
/// `400` for anything but an array of `add`, `remove` and `replace`
/// operations whose path starts with a name.
pub fn plan_bulk(body: &[u8]) -> Result<Vec<(String, Vec<Op>)>, Answer> {
    // ALLOC: one entry a distinct name, bounded by the 1 MiB body.
    let mut plan: Vec<(String, Vec<Op>)> = Vec::new();
    for mut op in parse_ops(body)? {
        if op.tokens.first().is_none_or(String::is_empty) {
            return Err(bad("A bulk patch path must start with a name."));
        }
        let name = op.tokens.remove(0);
        match plan.iter_mut().find(|(n, _)| *n == name) {
            Some((_, ops)) => ops.push(op),
            // ALLOC: one entry a distinct name, bounded by the 1 MiB body.
            None => plan.push((name, vec![op])),
        }
    }
    Ok(plan)
}

/// Plans a `PUT` of a whole kind: a body keyed by document name, each value
/// the whole document, as stock 3.10's bulk `PUT` takes it. Each becomes one
/// whole-document `add`, so the bulk patch path validates and writes it.
///
/// # Errors
///
/// The recorded-shape `400` for a body that is not JSON, not a non-empty
/// object, holds more than `max` documents, an empty name or a value that is
/// not an object.
pub fn plan_put(body: &[u8], max: usize) -> Result<Vec<(String, Vec<Op>)>, Answer> {
    let Ok(Json::Obj(members)) = parse(body) else {
        return Err(match parse(body) {
            Ok(_) => bad("Request body must be a non-empty object keyed by resource name."),
            Err(_) => bad("Request body must be valid JSON."),
        });
    };
    if members.is_empty() {
        return Err(bad(
            "Request body must be a non-empty object keyed by resource name.",
        ));
    }
    if members.len() > max {
        // ALLOC: error path; one message.
        let n = members.len();
        return Err(bad(&format!(
            "Request contains {n} resources; the maximum is {max}."
        )));
    }
    // ALLOC: one entry a document, at most `max`.
    let mut plan: Vec<(String, Vec<Op>)> = Vec::with_capacity(members.len());
    for (name, value) in members {
        if name.is_empty() {
            return Err(bad("No resource name specified."));
        }
        if !matches!(value, Json::Obj(_)) {
            // ALLOC: error path; one message.
            return Err(bad(&format!("Resource '{name}' must be a JSON object.")));
        }
        if plan.iter().any(|(n, _)| *n == name) {
            // ALLOC: error path; one message.
            return Err(bad(&format!("Resource '{name}' is named twice.")));
        }
        // ALLOC: one operation a document; the empty path allocates nothing.
        let op = Op {
            verb: Verb::Add,
            tokens: Vec::new(),
            value: Some(value),
        };
        // ALLOC: one operation a document.
        plan.push((name, vec![op]));
    }
    Ok(plan)
}

/// The answer to a `PUT` of a whole kind.
pub fn resources_updated() -> Answer {
    Answer {
        status: 200,
        // ALLOC: one answer a request.
        body: r#"{"status":"OK","message":"Resources updated."}"#.to_owned(),
    }
}

/// The answer to a bulk patch that changed nothing.
pub fn no_updates() -> Answer {
    Answer {
        status: 200,
        // ALLOC: one answer a request.
        body: r#"{"status":"OK","message":"No updates required"}"#.to_owned(),
    }
}

/// The answer to a bulk patch that changed something.
pub fn bulk_updated() -> Answer {
    Answer {
        status: 200,
        // ALLOC: one answer a request.
        body: r#"{"status":"OK","message":"Resource updated."}"#.to_owned(),
    }
}
