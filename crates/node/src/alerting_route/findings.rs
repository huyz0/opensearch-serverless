//! `GET /findings/_search`: the findings a tenant's document-level monitors
//! wrote, read back from the findings index and shaped as the plugin shows
//! them.

use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Value, json};

use super::alert_routes::{number, param};
use super::execute_docs::FINDINGS_INDEX;
use super::{AlertingService, failed};

/// The most findings one search reads, and one answer holds.
const MAX_FINDINGS: usize = 1000;

/// A finding as the plugin shows it: the stored fields under the hit's id.
fn shape(hit: &Value) -> Value {
    let mut finding = hit["_source"].clone();
    finding["id"] = hit["_id"].clone();
    finding
}

impl AlertingService {
    /// `GET /findings/_search`: the findings of the tenant's monitors, or of
    /// the monitor `monitorId`; none while no document monitor has run.
    pub(crate) fn findings(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let ids: Vec<String> = self
            .monitors(req)?
            .index()
            .map_err(|e| failed(&e))?
            .iter()
            .map(|(id, _)| id.to_owned())
            .collect();
        let found = match (&self.search, ids.is_empty()) {
            (Some(search), false) => {
                let mut filter = vec![json!({"terms": {"monitor_id.keyword": ids}})];
                if let Some(one) = param(req, "findingId") {
                    filter.push(json!({"ids": {"values": [one]}}));
                }
                let body = json!({"size": MAX_FINDINGS, "query": {"bool": {"filter": filter}}});
                match search.search(&[FINDINGS_INDEX.to_owned()], &body) {
                    Ok(answer) => answer["hits"]["hits"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                    // No document monitor has written a finding yet.
                    Err(e) if e.status() == 404 => Vec::new(),
                    Err(e) => return Err(e),
                }
            }
            _ => Vec::new(),
        };
        let needle = param(req, "searchString")
            .unwrap_or_default()
            .to_lowercase();
        let sort = param(req, "sortString").unwrap_or_else(|| "id".to_owned());
        let descending = param(req, "sortOrder").is_some_and(|o| o.eq_ignore_ascii_case("desc"));
        let mut all: Vec<Value> = found
            .iter()
            .map(shape)
            .filter(|f| needle.is_empty() || f.to_string().to_lowercase().contains(&needle))
            .collect();
        all.sort_by(|a, b| {
            let order = super::search_query::compare(a.get(&sort), b.get(&sort));
            let order = if descending { order.reverse() } else { order };
            order.then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
        });
        let size = number(req, "size", 20)?.min(MAX_FINDINGS);
        let start = number(req, "startIndex", 0)?;
        let total = all.len();
        let page: Vec<Value> = all.into_iter().skip(start).take(size).collect();
        resp.send(
            200,
            JSON,
            json!({"total_findings": total, "findings": page})
                .to_string()
                .as_bytes(),
        )
    }
}
