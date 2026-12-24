//! `queryGroups`: workload groups, the resource limits workload management
//! enforces per group.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/metadata/WorkloadGroupMetadata.java`,
//! `cluster/metadata/WorkloadGroup.java` and `wlm/MutableWorkloadGroupFragment.java`
//! at 3.10.0.

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::common::{read_string_map, write_string_map};
use super::value::{MapValue, Value};
use crate::ctx::WireCtx;
use crate::error::StateError;
use crate::map::Map;
use crate::wire::settings::Settings;
use crate::wire::{read_double_bits, write_double_bits};

/// `ResourceType` names.
const RESOURCES: [&str; 3] = ["cpu", "memory", "native_memory"];
/// `ResiliencyMode` names.
const MODES: [&str; 3] = ["soft", "enforced", "monitor"];

/// One workload group (`WorkloadGroup` and its `MutableWorkloadGroupFragment`).
#[derive(Debug, Clone, PartialEq)]
pub struct WorkloadGroup {
    /// The name.
    pub name: String,
    /// The id.
    pub id: String,
    /// Resource limits as double bits, by resource name; empty when unset.
    pub resource_limits: Map<String, u64>,
    /// The resiliency mode, when set.
    pub resiliency_mode: Option<String>,
    /// Its settings, when set.
    pub settings: Option<Settings>,
    /// Its throttling settings, when set.
    pub throttling: Option<Settings>,
    /// Last updated, epoch milliseconds.
    pub updated_at_millis: i64,
}

/// Two strings, four flags and a long.
const GROUP_MIN: usize = 14;

fn read_optional_settings(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<Option<Settings>, StateError> {
    if input.bool(what)? {
        Ok(Some(Settings::read(input)?))
    } else {
        Ok(None)
    }
}

fn write_optional_settings(
    out: &mut Output<'_>,
    settings: Option<&Settings>,
) -> Result<(), StateError> {
    match settings {
        None => Ok(out.bool(false)?),
        Some(settings) => {
            out.bool(true)?;
            settings.write(out)
        }
    }
}

impl WorkloadGroup {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let name = input.string("a workload group's name")?;
        let id = input.string("a workload group's id")?;
        let resource_limits = if input.bool("a workload group's limits")? {
            let limits = read_string_map(input, 8, "a workload group's limits", |i| {
                read_double_bits(i, "a resource limit")
            })?;
            if let Some(name) = limits.keys().find(|k| !RESOURCES.contains(&k.as_str())) {
                return Err(StateError::unsupported("a workload group's resource", name));
            }
            if limits.is_empty() {
                // Java writes an empty map as the absent flag.
                return Err(StateError::malformed(
                    "a workload group's limits",
                    "present limits are not empty",
                ));
            }
            limits
        } else {
            Map::new()
        };
        let resiliency_mode = input.optional_string("a workload group's mode")?;
        if let Some(mode) = resiliency_mode.as_deref().filter(|m| !MODES.contains(m)) {
            return Err(StateError::unsupported("a workload group's mode", mode));
        }
        Ok(Self {
            name,
            id,
            resource_limits,
            resiliency_mode,
            settings: read_optional_settings(input, "a workload group's settings")?,
            throttling: read_optional_settings(input, "a workload group's throttling")?,
            updated_at_millis: input.long("a workload group's update time")?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.name)?;
        out.string(&self.id)?;
        if self.resource_limits.is_empty() {
            out.bool(false)?;
        } else {
            out.bool(true)?;
            write_string_map(out, &self.resource_limits, |o, bits| {
                write_double_bits(o, *bits)
            })?;
        }
        out.optional_string(self.resiliency_mode.as_deref())?;
        write_optional_settings(out, self.settings.as_ref())?;
        write_optional_settings(out, self.throttling.as_ref())?;
        Ok(out.long(self.updated_at_millis)?)
    }
}

/// `WorkloadGroupMetadata`: the groups, by id.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorkloadGroups {
    /// The groups.
    pub groups: Map<String, WorkloadGroup>,
}

impl Value for WorkloadGroups {
    const NAME: &'static str = "queryGroups";
    const MIN_VERSION: WireVersion = WireVersion::from_id(3_000_099);

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            groups: read_string_map(input, GROUP_MIN, "workload groups", WorkloadGroup::read)?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_string_map(out, &self.groups, |o, g| g.write(o))
    }
}

impl MapValue for WorkloadGroups {
    type Entry = WorkloadGroup;

    fn entries(&self) -> &Map<String, WorkloadGroup> {
        &self.groups
    }

    fn from_entries(groups: Map<String, WorkloadGroup>) -> Self {
        Self { groups }
    }

    fn read_entry(input: &mut Input<'_>) -> Result<WorkloadGroup, StateError> {
        WorkloadGroup::read(input)
    }

    fn write_entry(entry: &WorkloadGroup, out: &mut Output<'_>) -> Result<(), StateError> {
        entry.write(out)
    }
}
