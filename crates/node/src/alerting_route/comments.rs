//! Comments on alerts: `POST /comments/{alertId}`, `PUT|DELETE
//! /comments/{id}` and `POST|GET /comments/_search`.
//!
//! A comment lives in the alert set of the monitor (or workflow) its alert
//! belongs to, in the set's `comments` array. Alert and comment ids lead with
//! the owner's id, so an id names its set without a scan; a search that pins
//! `entity_id` reads that one set, any other reads every monitor's set, as the
//! alert listing does.

use std::cmp::Ordering;

use oss_meta::MetaError;
use oss_rest::{Exception, JSON, Request, Response, RestError};
use serde_json::{Value, json};

use super::alert;
use super::search_query::{compare, matches, sort_value};
use super::{AlertingService, alerting, bad, failed, now_millis, status_cause};
use crate::route_util::{read_body, refuse};

/// The most comments one monitor's set holds.
const MAX_COMMENTS: usize = 200;
/// The most serialized bytes the comments of one set hold, so they never
/// crowd the alerts out of the set's own bound.
const MAX_COMMENT_BYTES: usize = 128 << 10;
/// The most sets one search reads.
const MAX_OWNERS: usize = 1000;
/// The longest comment body.
const MAX_CONTENT_BYTES: usize = 4 << 10;
/// The longest request body.
const MAX_REQUEST_BYTES: usize = 1 << 20;
/// The most hits a search skips and returns together.
const MAX_WINDOW: usize = 10_000;

/// The index a comment shows as its `_index`: the history index of the day.
// ARITH: the day count of an i64 of milliseconds is under 2^40, so every term stays far inside i64.
#[allow(clippy::arithmetic_side_effects)]
fn index_name(now_ms: i64) -> String {
    // Civil date from days since 1970-01-01, proleptic Gregorian.
    let z = now_ms.div_euclid(86_400_000).saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    // ALLOC: one name a hit, at most the page.
    format!(".opensearch-alerting-comments-history-{year:04}.{month:02}.{day:02}-1")
}

/// The id of the set a comment or alert id belongs to: what precedes its
/// last dot.
fn owner(id: &str) -> Option<&str> {
    id.rsplit_once('.').map(|(owner, _)| owner)
}

/// Whether `comments` plus one more of `text` would pass the byte budget.
fn over_budget(comments: &[Value], text: &str) -> bool {
    held_bytes(comments)
        .saturating_add(text.len())
        .saturating_add(256)
        > MAX_COMMENT_BYTES
}

/// The serialized size of `comments`.
fn held_bytes(comments: &[Value]) -> usize {
    comments.iter().map(|c| c.to_string().len()).sum()
}

fn missing(what: &str) -> RestError {
    alerting(
        404,
        format!("{what} not found"),
        status_cause(&format!("{what} not found")),
    )
}

/// The `content` of a request body, which a comment must have.
fn content(raw: &[u8]) -> Result<String, RestError> {
    let body: Value = serde_json::from_slice(raw)
        .map_err(|e| RestError::json_parse(format!("invalid body: {e}")))?;
    let text = body["content"].as_str().unwrap_or_default();
    if text.is_empty() {
        return Err(alerting(
            400,
            "Missing comment content",
            Some("java.lang.IllegalArgumentException: Missing comment content".to_owned()),
        ));
    }
    if text.len() > MAX_CONTENT_BYTES {
        return Err(bad("a comment is over its size bound"));
    }
    Ok(text.to_owned())
}

/// What a comment answers with: its id, position and source.
fn answer(stored: &Value) -> Value {
    json!({
        "_id": stored["id"],
        "_seq_no": stored["seq_no"],
        "_primary_term": 1,
        "comment": stored["source"],
    })
}

/// The `entity_id` values a query pins at its top level, or none when it
/// does not.
fn pinned(query: &Value) -> Option<Vec<String>> {
    let obj = query.as_object().filter(|q| q.len() == 1)?;
    let (kind, body) = obj.iter().next()?;
    let want = body
        .as_object()
        .filter(|b| b.len() == 1)?
        .get("entity_id")?;
    match kind.as_str() {
        "term" => {
            let one = want["value"].as_str().or_else(|| want.as_str())?;
            Some(vec![one.to_owned()])
        }
        "terms" => want
            .as_array()?
            .iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => None,
    }
}

fn sort_fields(body: &Value) -> Result<Vec<(String, bool)>, RestError> {
    let items = match &body["sort"] {
        Value::Null => return Ok(Vec::new()),
        Value::Array(items) => items.clone(),
        one => vec![one.clone()],
    };
    let mut out = Vec::new();
    for item in &items {
        let (field, order) = match item {
            Value::String(f) => (f.as_str(), None),
            Value::Object(o) if o.len() == 1 => {
                let (f, spec) = o.iter().next().ok_or_else(|| bad("a sort names a field"))?;
                (f.as_str(), spec.as_str().or_else(|| spec["order"].as_str()))
            }
            _ => return Err(bad("a sort is a field or an object of one")),
        };
        if field == "_score" {
            continue;
        }
        let descending = match order {
            None | Some("asc") => false,
            Some("desc") => true,
            Some(other) => return Err(bad(format!("unknown sort order [{other}]"))),
        };
        // ALLOC: one field name per sort, once a request.
        out.push((field.to_owned(), descending));
    }
    Ok(out)
}

/// Orders two held comments by the request's sort, then by position and id.
fn order(a: &Held, b: &Held, by: &[(String, bool)]) -> Ordering {
    for (i, (_, descending)) in by.iter().enumerate() {
        let c = compare(
            a.0.get(i).and_then(Option::as_ref),
            b.0.get(i).and_then(Option::as_ref),
        );
        let c = if *descending { c.reverse() } else { c };
        if c != Ordering::Equal {
            return c;
        }
    }
    // Equal on every key: the order they were made in, which an edit keeps.
    a.2.cmp(&b.2)
}

/// A comment held for a search: its sort keys, its stored form, and where
/// it stands (its monitor's place in the search, then its place in the set).
type Held = (Vec<Option<Value>>, Value, (usize, usize));

fn count(body: &Value, name: &str, default: usize) -> Result<usize, RestError> {
    match &body[name] {
        Value::Null => Ok(default),
        v => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| bad(format!("[{name}] must be a non-negative integer"))),
    }
}

/// The stored comment `id` with its content replaced.
fn edited(stored: &mut Value, text: &str, now: i64) {
    stored["source"]["content"] = json!(text);
    stored["source"]["last_updated_time"] = json!(now);
    let version = stored["version"].as_i64().unwrap_or(1);
    stored["version"] = json!(version.saturating_add(1));
    stored["seq_no"] = json!(now);
}

impl AlertingService {
    /// `POST /comments/{alertId}`.
    pub(crate) fn comment_create(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let alert_id = Self::id_of(req)?;
        let raw = read_body(req, MAX_REQUEST_BYTES, "a comment is over its size bound")?;
        let text = content(&raw)?;
        let owner = owner(&alert_id).ok_or_else(|| missing("Alert"))?;
        let set = self.alert_set(req, owner)?;
        let now = now_millis();
        let mut made = Err(missing("Alert"));
        set.change(|current| {
            let alerts = alert::parse(current)
                .map_err(|_| MetaError::InvalidArgument("a stored alert set is unreadable"))?;
            if !alerts.iter().any(|a| a["id"] == alert_id.as_str()) {
                made = Err(missing("Alert"));
                return Ok(None);
            }
            let mut comments = alert::comments(current);
            if comments.len() >= MAX_COMMENTS || over_budget(&comments, &text) {
                made = Err(refuse(
                    429,
                    "too_many_requests_exception",
                    "a monitor's alerts hold no more comments",
                ));
                return Ok(None);
            }
            let stored = json!({
                "id": alert::alert_id(owner),
                "version": 1,
                "seq_no": now,
                "source": {
                    "entity_id": alert_id,
                    "entity_type": "alert",
                    "content": text,
                    "created_time": now,
                    "last_updated_time": now,
                    "user": null,
                },
            });
            made = Ok(answer(&stored));
            comments.push(stored);
            Ok(Some(alert::write_all(
                alerts,
                &alert::checkpoint(current),
                &comments,
            )))
        })
        .map_err(|e| failed(&e))?;
        resp.send(201, JSON, made?.to_string().as_bytes())
    }

    /// `PUT /comments/{id}`.
    pub(crate) fn comment_update(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::id_of(req)?;
        let raw = read_body(req, MAX_REQUEST_BYTES, "a comment is over its size bound")?;
        let text = content(&raw)?;
        let now = now_millis();
        let done = self.change_comment(req, &id, |comments, at| {
            edited(&mut comments[at], &text, now);
            answer(&comments[at])
        })?;
        resp.send(200, JSON, done.to_string().as_bytes())
    }

    /// `DELETE /comments/{id}`.
    pub(crate) fn comment_delete(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::id_of(req)?;
        let done = self.change_comment(req, &id, |comments, at| {
            comments.remove(at);
            json!({"_id": id})
        })?;
        resp.send(200, JSON, done.to_string().as_bytes())
    }

    /// Applies `edit` to comment `id` of its set, or answers not found.
    fn change_comment(
        &self,
        req: &Request<'_>,
        id: &str,
        edit: impl Fn(&mut Vec<Value>, usize) -> Value,
    ) -> Result<Value, RestError> {
        let owner = owner(id).ok_or_else(|| missing("Comment"))?;
        let set = self.alert_set(req, owner)?;
        let mut done = Err(missing("Comment"));
        set.change(|current| {
            let mut comments = alert::comments(current);
            let Some(at) = comments.iter().position(|c| c["id"] == id) else {
                done = Err(missing("Comment"));
                return Ok(None);
            };
            done = Ok(edit(&mut comments, at));
            if held_bytes(&comments) > MAX_COMMENT_BYTES {
                done = Err(refuse(
                    429,
                    "too_many_requests_exception",
                    "a monitor's alerts hold no more comment bytes",
                ));
                return Ok(None);
            }
            let alerts = alert::parse(current)
                .map_err(|_| MetaError::InvalidArgument("a stored alert set is unreadable"))?;
            Ok(Some(alert::write_all(
                alerts,
                &alert::checkpoint(current),
                &comments,
            )))
        })
        .map_err(|e| failed(&e))?;
        done
    }

    /// `POST|GET /comments/_search`.
    pub(crate) fn comment_search(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let raw = read_body(req, MAX_REQUEST_BYTES, "a search is over its size bound")?;
        if raw.iter().all(u8::is_ascii_whitespace) {
            return Err(RestError::exception(
                400,
                Exception::new(
                    "parse_exception",
                    "request body or source parameter is required",
                ),
            ));
        }
        let body: Value = serde_json::from_slice(&raw)
            .map_err(|e| RestError::json_parse(format!("invalid body: {e}")))?;
        let query = match &body["query"] {
            Value::Null => json!({"match_all": {}}),
            q => q.clone(),
        };
        let (from, size) = (count(&body, "from", 0)?, count(&body, "size", 10)?);
        let window = from.saturating_add(size);
        if window > MAX_WINDOW {
            return Err(bad(format!(
                "Result window is too large, from + size must be less than or equal to: [{MAX_WINDOW}] but was [{window}]"
            )));
        }
        let by = sort_fields(&body)?;
        let owners: Vec<String> = match pinned(&query) {
            Some(ids) => {
                let mut owners: Vec<String> = ids
                    .iter()
                    .filter_map(|id| owner(id).map(str::to_owned))
                    .collect();
                owners.sort();
                owners.dedup();
                if owners.len() > MAX_OWNERS {
                    return Err(bad("a search names too many alerts"));
                }
                owners
            }
            None => self
                .monitors(req)?
                .index()
                .map_err(|e| failed(&e))?
                .iter()
                .map(|(id, _)| id.to_owned())
                .collect(),
        };
        // ALLOC: the best from+size matches so far, at most MAX_WINDOW of at most MAX_CONTENT_BYTES each.
        let mut held: Vec<Held> = Vec::new();
        let mut total = 0_usize;
        for (place, id) in owners.iter().enumerate() {
            let Ok(sets) = self.alert_set(req, id) else {
                continue;
            };
            let set = sets.read().map_err(|e| failed(&e))?;
            for (at, stored) in alert::comments(&set).into_iter().enumerate() {
                let source = &stored["source"];
                if matches(&query, stored["id"].as_str().unwrap_or_default(), source)? {
                    total = total.saturating_add(1);
                    let keys = by.iter().map(|(f, _)| sort_value(source, f)).collect();
                    held.push((keys, stored, (place, at)));
                }
            }
            if held.len() > window {
                held.sort_by(|a, b| order(a, b, &by));
                held.truncate(window);
            }
        }
        held.sort_by(|a, b| order(a, b, &by));
        let sorted = !by.is_empty();
        let page: Vec<Value> = held
            .into_iter()
            .skip(from)
            .take(size)
            .map(|(keys, stored, _)| {
                let mut hit = json!({
                    "_index": index_name(now_millis()),
                    "_id": stored["id"],
                    "_version": stored["version"],
                    "_seq_no": stored["seq_no"],
                    "_primary_term": 1,
                    "_score": if sorted { Value::Null } else { json!(1.0) },
                    "_source": stored["source"],
                });
                if sorted {
                    hit["sort"] =
                        Value::Array(keys.into_iter().map(|k| k.unwrap_or(Value::Null)).collect());
                }
                hit
            })
            .collect();
        let max_score = if sorted || total == 0 {
            Value::Null
        } else {
            json!(1.0)
        };
        let answer = json!({
            "took": 0,
            "timed_out": false,
            "_shards": {"total": 1, "successful": 1, "skipped": 0, "failed": 0},
            "hits": {
                "total": {"value": total, "relation": "eq"},
                "max_score": max_score,
                "hits": page,
            },
        });
        resp.send(200, JSON, answer.to_string().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_leads_with_the_set_it_belongs_to() {
        assert_eq!(owner("mon.abc"), Some("mon"));
        assert_eq!(owner("nodot"), None);
    }

    #[test]
    fn a_search_pins_only_a_lone_entity_id_term_or_terms() {
        assert_eq!(
            pinned(&json!({"term": {"entity_id": "a.b"}})),
            Some(vec!["a.b".to_owned()])
        );
        assert_eq!(
            pinned(&json!({"term": {"entity_id": {"value": "a.b"}}})),
            Some(vec!["a.b".to_owned()])
        );
        assert_eq!(
            pinned(&json!({"terms": {"entity_id": ["a.b", "c.d"]}})),
            Some(vec!["a.b".to_owned(), "c.d".to_owned()])
        );
        assert_eq!(pinned(&json!({"match_all": {}})), None);
        assert_eq!(pinned(&json!({"term": {"content": "x"}})), None);
    }

    #[test]
    fn comments_equal_on_every_sort_key_keep_the_order_they_were_made_in() {
        let by = [("created_time".to_owned(), false)];
        let held = |at: usize| -> Held { (vec![Some(json!(5))], json!({"id": "z"}), (0, at)) };
        assert_eq!(order(&held(0), &held(1), &by), Ordering::Less);
        assert_eq!(order(&held(1), &held(0), &by), Ordering::Greater);
        assert_eq!(order(&held(1), &held(1), &by), Ordering::Equal);
        let later = (vec![Some(json!(6))], json!({"id": "a"}), (0, 0));
        assert_eq!(order(&held(1), &later, &by), Ordering::Less);
    }

    #[test]
    fn the_index_name_carries_the_utc_date() {
        assert_eq!(
            index_name(1_796_601_600_000),
            ".opensearch-alerting-comments-history-2026.12.07-1"
        );
        assert_eq!(
            index_name(951_782_400_000),
            ".opensearch-alerting-comments-history-2000.02.29-1"
        );
    }

    #[test]
    fn the_comment_budget_leaves_the_alerts_room_in_the_set() {
        assert_eq!(MAX_COMMENT_BYTES, 131_072);
        const { assert!(MAX_COMMENT_BYTES * 4 <= oss_format::MAX_ALERT_SET_BYTES) };
        assert_eq!(MAX_OWNERS, 1000);
        assert_eq!(MAX_COMMENTS, 200);
        assert_eq!(MAX_CONTENT_BYTES, 4096);
    }
}
