//! A Dashboards tenant's saved-object index: checked on use, and made on the
//! first write with the mapping of the shared Dashboards index
//! ([ADR 0180](../../../../docs/adr/0180-dashboards-tenants-are-isolated-by-a-request-namespace.md)).

use oss_coordinator::indices::admin::check_name;
use oss_coordinator::indices::create::parse;
use oss_meta::Target;
use oss_rest::{Request, RestError};
use serde_json::{Value, json};

use super::{IndexService, refusal, refuse};

/// The root `_meta` key that holds the exact tenant an index belongs to.
pub const TENANT_STAMP: &str = "oss_dashboards_tenant";

/// The Dashboards index tenants copy their mapping from.
const SOURCE: &str = ".kibana";

/// Whether `mapping` is stamped for `tenant`.
fn stamped_for(mapping: Option<&str>, tenant: &str) -> bool {
    mapping
        .and_then(|m| serde_json::from_str::<Value>(m).ok())
        .and_then(|v| v["_meta"][TENANT_STAMP].as_str().map(|s| s == tenant))
        .unwrap_or(false)
}

fn conflict() -> RestError {
    refuse(
        409,
        "tenant_index_conflict_exception",
        "the saved-object index for this tenant name belongs to another tenant",
    )
}

impl IndexService {
    /// Checks the tenant index `index` belongs to `tenant` (so two tenants
    /// whose names collide never share one), and, when `create`, makes it
    /// from the shared Dashboards mapping if it is not there. True when the
    /// index exists afterwards. Costs one descriptor read, and a create the
    /// first time; the caller remembers an index it has checked.
    ///
    /// # Errors
    ///
    /// A name that is not valid, a lookup that fails, an index of another
    /// tenant (409), or the create's own refusal.
    pub(crate) fn ensure_tenant_index(
        &self,
        req: &mut Request<'_>,
        index: &str,
        tenant: &str,
        create: bool,
    ) -> Result<bool, RestError> {
        check_name(index, true).map_err(refusal)?;
        // ALLOC: one read buffer a check, the descriptor budget.
        let mut buf = vec![0u8; self.buffer_bytes];
        let held = self
            .descriptors
            .resolve(index, &mut buf)
            .map_err(|e| refuse(500, "index_lookup_failure", e.to_string()))?;
        match held.target {
            Target::Index(record) => {
                return if stamped_for(record.mapping.as_deref(), tenant) {
                    Ok(true)
                } else {
                    Err(conflict())
                };
            }
            Target::Alias(_) => return Err(conflict()),
            Target::Absent => {}
        }
        if !create {
            return Ok(false);
        }
        let mut mapping = self.dashboards_mapping(&mut buf)?;
        mapping["_meta"][TENANT_STAMP] = Value::String(tenant.to_owned());
        let body = json!({"settings": {"index": {"number_of_shards": 1}}, "mappings": mapping});
        let asked = parse(1, Some(body.to_string().as_bytes())).map_err(refusal)?;
        match self.create_asked(req, index, asked) {
            Ok(_) => Ok(true),
            Err(first) => {
                // A concurrent first write made it: it is ours if stamped so.
                let held = self
                    .descriptors
                    .resolve(index, &mut buf)
                    .map_err(|e| refuse(500, "index_lookup_failure", e.to_string()))?;
                match held.target {
                    Target::Index(r) if stamped_for(r.mapping.as_deref(), tenant) => Ok(true),
                    Target::Index(_) => Err(conflict()),
                    _ => Err(first),
                }
            }
        }
    }

    /// The mapping of the shared Dashboards index (an alias is followed to
    /// its first index), or an empty one when there is none yet.
    fn dashboards_mapping(&self, buf: &mut [u8]) -> Result<Value, RestError> {
        let lookup = |e: oss_meta::MetaError| refuse(500, "index_lookup_failure", e.to_string());
        let mut name = SOURCE.to_owned();
        for _ in 0..2 {
            let held = self.descriptors.resolve(&name, buf).map_err(lookup)?;
            match held.target {
                Target::Index(record) => {
                    return Ok(record
                        .mapping
                        .as_deref()
                        .and_then(|m| serde_json::from_str::<Value>(m).ok())
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({})));
                }
                Target::Alias(alias) => match alias.indices.first() {
                    Some(first) => name = first.to_string(),
                    None => break,
                },
                Target::Absent => break,
            }
        }
        Ok(json!({}))
    }
}
