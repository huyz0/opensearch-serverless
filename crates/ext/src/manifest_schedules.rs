//! The manifest's `schedules` key: the kinds of scheduled job a plugin runs
//! through the host's schedule (docs/specs/job-framework, AC-18;
//! [ADR 0103](../../../docs/adr/0103-one-job-framework-on-the-schedule-registry-and-node-tasks.md),
//! section 3).

use crate::capability::Capability;
use crate::descriptor::{DescriptorError, Members, path};
use crate::json::Value;
use crate::manifest::{ManifestPoint, array, serves};
use crate::meta_topics::valid_name;

/// The most kinds one plugin may declare.
pub const MAX_SCHEDULES: usize = 4;
/// The shortest and longest period a job may ask for, in seconds.
pub const INTERVAL_RANGE_S: (u32, u32) = (10, 86_400);
/// The most jobs one tenant may hold of one kind.
pub const MAX_JOBS: u32 = 1000;

/// How the host finds the tenants that hold jobs of a kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Discovery {
    /// By tenant: one register names the tenants of each registry shard.
    Tenant,
    /// By shard: a node walks the shards it owns and every tenant in them.
    Shard,
}

/// One kind of scheduled job a plugin declares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    kind: String,
    discovery: Discovery,
    min_interval_s: u32,
    max_jobs_per_tenant: u32,
}

impl Schedule {
    /// The kind's name, unique in the plugin.
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// How tenants with jobs are found.
    pub fn discovery(&self) -> Discovery {
        self.discovery
    }

    /// The shortest period a job of this kind may ask for.
    pub fn min_interval_s(&self) -> u32 {
        self.min_interval_s
    }

    /// The most jobs a tenant may hold of this kind.
    pub fn max_jobs_per_tenant(&self) -> u32 {
        self.max_jobs_per_tenant
    }
}

/// The kinds a manifest declares. They need the `job_run` point the host
/// calls and the `schedule` capability the plugin registers jobs with, and
/// neither is allowed without one.
pub(crate) fn schedules(
    top: &Members,
    points: &[ManifestPoint],
    capabilities: &[Capability],
) -> Result<Vec<Schedule>, DescriptorError> {
    let items = array(top, "schedules")?.unwrap_or_default();
    let wants = serves(points, "job_run");
    let holds = capabilities.contains(&Capability::Schedule);
    if items.is_empty() {
        if holds {
            return Err(DescriptorError::at(
                "capabilities",
                "schedule needs schedules",
            ));
        }
        if wants {
            return Err(DescriptorError::at("points", "job_run needs schedules"));
        }
        return Ok(Vec::new());
    }
    if items.len() > MAX_SCHEDULES {
        return Err(DescriptorError::at("schedules", "more than 4 schedules"));
    }
    if !wants || !holds {
        return Err(DescriptorError::at(
            "schedules",
            "needs the job_run point and the schedule capability",
        ));
    }
    // ALLOC: one manifest, at most MAX_SCHEDULES entries.
    let mut out: Vec<Schedule> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let one = read(i, item)?;
        if out.iter().any(|s| s.kind == one.kind) {
            return Err(DescriptorError::at(
                &format!("schedules[{i}].kind"),
                "repeated",
            ));
        }
        out.push(one);
    }
    Ok(out)
}

fn read(i: usize, item: &Value) -> Result<Schedule, DescriptorError> {
    // ALLOC: one manifest, a short key per schedule.
    let at = format!("schedules[{i}]");
    let Value::Obj(fields) = item else {
        return Err(DescriptorError::at(&at, "not an object"));
    };
    // ALLOC: one manifest, four members.
    let one = Members::new(
        &at,
        fields.clone(),
        &["kind", "discovery", "min_interval_s", "max_jobs_per_tenant"],
    )?;
    let kind = one.string("kind")?;
    if !valid_name(&kind) {
        return Err(DescriptorError::at(&path(&at, "kind"), "not a plain name"));
    }
    let discovery = if one.get("discovery").is_none() {
        Discovery::Tenant
    } else {
        match one.string("discovery")?.as_str() {
            "tenant" => Discovery::Tenant,
            "shard" => Discovery::Shard,
            _ => {
                return Err(DescriptorError::at(
                    &path(&at, "discovery"),
                    "not tenant or shard",
                ));
            }
        }
    };
    let (lo, hi) = INTERVAL_RANGE_S;
    let narrow = |n: u64| u32::try_from(n).unwrap_or(u32::MAX);
    Ok(Schedule {
        kind,
        discovery,
        min_interval_s: narrow(one.int("min_interval_s", u64::from(lo), u64::from(hi))?),
        max_jobs_per_tenant: narrow(one.int("max_jobs_per_tenant", 1, u64::from(MAX_JOBS))?),
    })
}
