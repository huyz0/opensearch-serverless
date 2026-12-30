//! The security and k-NN plugins' customs: `security` (cluster state), when
//! each security configuration index document last changed, and
//! `opensearch-knn-blocked-models` (metadata), the k-NN models being
//! deleted, which no index may use meanwhile.
//!
//! Ported from the 3.10.0.0 plugin jars of a 3.10.0 bundle:
//! `org.opensearch.security.state.SecurityMetadata`, `SecurityConfig` and
//! `securityconf.impl.CType` (opensearch-security), and
//! `org.opensearch.knn.indices.ModelGraveyard` with its
//! `ModelGraveyardDiff` (k-NN).

use std::collections::HashSet;

use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::common::{read_list, write_list};
use super::value::{NAMED_DIFF_VERSION, Value, downcast};
use crate::ctx::WireCtx;
use crate::custom::{Custom, CustomCodec, CustomDiff};
use crate::error::StateError;

/// `Instant.MIN` and `Instant.MAX` epoch seconds.
const MIN_SECOND: i64 = -31_557_014_167_219_200;
const MAX_SECOND: i64 = 31_556_889_864_403_199;
const NANOS_PER_SECOND: i32 = 1_000_000_000;

/// `readInstant`: epoch seconds (a long) and nanoseconds (an int).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Instant {
    /// Seconds since the epoch.
    pub seconds: i64,
    /// Nanoseconds within the second.
    pub nanos: i32,
}

impl Instant {
    /// `Instant.ofEpochSecond(seconds, nanos)` as Java reads it, refusing
    /// what it throws on or would normalise: Java never writes either.
    fn read(input: &mut Input<'_>, what: &'static str) -> Result<Self, StateError> {
        let seconds = input.long(what)?;
        let nanos = input.int(what)?;
        if !(MIN_SECOND..=MAX_SECOND).contains(&seconds) {
            return Err(StateError::malformed(
                what,
                "seconds outside Instant's range",
            ));
        }
        if !(0..NANOS_PER_SECOND).contains(&nanos) {
            return Err(StateError::malformed(what, "nanoseconds outside a second"));
        }
        Ok(Self { seconds, nanos })
    }

    fn write(self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.long(self.seconds)?;
        Ok(out.int(self.nanos)?)
    }
}

/// The highest `CType` ordinal 3.10.0 registers: action groups, allowlist,
/// audit, config, internal users, nodes DN, roles, roles mapping, tenants.
/// `CType.fromOrd` answers null for another, which Java fails on later.
const MAX_CONFIG_TYPE: i32 = 8;

/// One security configuration document (`SecurityConfig`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecurityConfig {
    /// Its `CType` ordinal.
    pub config_type: i32,
    /// The hash of its content.
    pub hash: String,
    /// When it last changed, when known.
    pub last_modified: Option<Instant>,
}

impl SecurityConfig {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let config_type = input.vint("a security config's type")?;
        if !(0..=MAX_CONFIG_TYPE).contains(&config_type) {
            return Err(StateError::malformed(
                "a security config's type",
                "no security config type has this ordinal",
            ));
        }
        Ok(Self {
            config_type,
            hash: input.string("a security config's hash")?,
            last_modified: if input.bool("a security config's modified time")? {
                Some(Instant::read(input, "a security config's modified time")?)
            } else {
                None
            },
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.vint(self.config_type)?;
        out.string(&self.hash)?;
        out.bool(self.last_modified.is_some())?;
        if let Some(at) = self.last_modified {
            at.write(out)?;
        }
        Ok(())
    }
}

/// `SecurityMetadata`.
#[derive(Debug, Clone, Eq)]
pub struct Security {
    /// When the security index was set up.
    pub created: Instant,
    /// Its configuration documents, a set in Java's wire order.
    pub configuration: Vec<SecurityConfig>,
}

impl PartialEq for Security {
    /// Java holds the documents in a set: order is not part of the value.
    fn eq(&self, other: &Self) -> bool {
        self.created == other.created
            && self.configuration.len() == other.configuration.len()
            && self
                .configuration
                .iter()
                .collect::<HashSet<_>>()
                .eq(&other.configuration.iter().collect())
    }
}

/// A type, an empty hash and an absent time.
const SECURITY_CONFIG_MIN: usize = 3;

impl Value for Security {
    const NAME: &'static str = "security";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        let created = Instant::read(input, "the security index's creation time")?;
        let configuration = read_list(
            input,
            SECURITY_CONFIG_MIN,
            "security configs",
            SecurityConfig::read,
        )?;
        // Refused rather than collapsed as Java's set would: Java never
        // writes a config twice, and a collapsed set would not write back.
        let mut seen = HashSet::new();
        if !configuration.iter().all(|c| seen.insert(c)) {
            return Err(StateError::malformed(
                "security configs",
                "a config appears twice",
            ));
        }
        Ok(Self {
            created,
            configuration,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        self.created.write(out)?;
        write_list(out, &self.configuration, |o, c| c.write(o))
    }
}

/// `ModelGraveyard`: the ids of the k-NN models being deleted.
#[derive(Debug, Clone, Default, Eq)]
pub struct BlockedModels {
    /// The model ids, a set in Java's wire order.
    pub model_ids: Vec<String>,
}

impl PartialEq for BlockedModels {
    /// Java holds the ids in a set: order is not part of the value.
    fn eq(&self, other: &Self) -> bool {
        self.model_ids.len() == other.model_ids.len()
            && self.model_ids.iter().collect::<HashSet<_>>()
                == other.model_ids.iter().collect::<HashSet<_>>()
    }
}

/// Reads a string list holding no id twice. Java would collapse a repeated
/// id into one, which could not be written back as read; Java never writes
/// one, so it is refused.
fn read_ids(input: &mut Input<'_>, what: &'static str) -> Result<Vec<String>, StateError> {
    let ids = read_list(input, 1, what, |i| Ok(i.string(what)?))?;
    let mut seen = HashSet::new();
    if !ids.iter().all(|id| seen.insert(id)) {
        return Err(StateError::malformed(what, "an id appears twice"));
    }
    Ok(ids)
}

fn write_ids(out: &mut Output<'_>, ids: &[String]) -> Result<(), StateError> {
    write_list(out, ids, |o, id| Ok(o.string(id)?))
}

impl Value for BlockedModels {
    const NAME: &'static str = "opensearch-knn-blocked-models";

    fn read(input: &mut Input<'_>, _: &WireCtx<'_>) -> Result<Self, StateError> {
        Ok(Self {
            model_ids: read_ids(input, "blocked k-NN models")?,
        })
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_ids(out, &self.model_ids)
    }
}

/// `ModelGraveyardDiff`: ids added, then ids removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedModelsDiff {
    /// Ids blocked since.
    pub added: Vec<String>,
    /// Ids unblocked since.
    pub removed: Vec<String>,
}

impl CustomDiff for BlockedModelsDiff {
    fn minimal_supported_version(&self) -> WireVersion {
        NAMED_DIFF_VERSION
    }

    fn write(&self, out: &mut Output<'_>, _: &WireCtx<'_>) -> Result<(), StateError> {
        write_ids(out, &self.added)?;
        write_ids(out, &self.removed)
    }

    /// The ids added, then those before that were not removed. Like Java,
    /// refuses removing more ids than there are.
    fn apply(&self, before: &dyn Custom) -> Result<Box<dyn Custom>, StateError> {
        let before = downcast::<BlockedModels>(before)?;
        if self.removed.len() > before.model_ids.len() {
            return Err(StateError::mismatch(
                "a blocked k-NN models diff",
                format_args!(
                    "removes {} ids of {}",
                    self.removed.len(),
                    before.model_ids.len()
                ),
            ));
        }
        let removed: HashSet<&String> = self.removed.iter().collect();
        let mut model_ids = self.added.clone();
        let mut seen: HashSet<String> = model_ids.iter().cloned().collect();
        for id in &before.model_ids {
            if !removed.contains(id) && seen.insert(id.clone()) {
                model_ids.push(id.clone());
            }
        }
        Ok(Box::new(BlockedModels { model_ids }))
    }

    fn clone_diff(&self) -> Box<dyn CustomDiff> {
        Box::new(self.clone())
    }
}

/// Reads the blocked models and their own diff.
pub struct BlockedModelsCodec;

impl CustomCodec for BlockedModelsCodec {
    fn name(&self) -> &'static str {
        BlockedModels::NAME
    }

    fn read(
        &self,
        input: &mut Input<'_>,
        ctx: &WireCtx<'_>,
    ) -> Result<Box<dyn Custom>, StateError> {
        Ok(Box::new(BlockedModels::read(input, ctx)?))
    }

    fn read_diff(
        &self,
        input: &mut Input<'_>,
        _: &WireCtx<'_>,
    ) -> Result<Box<dyn CustomDiff>, StateError> {
        Ok(Box::new(BlockedModelsDiff {
            added: read_ids(input, "blocked k-NN models added")?,
            removed: read_ids(input, "blocked k-NN models removed")?,
        }))
    }

    fn diff(
        &self,
        before: &dyn Custom,
        after: &dyn Custom,
    ) -> Result<Box<dyn CustomDiff>, StateError> {
        let before = &downcast::<BlockedModels>(before)?.model_ids;
        let after = &downcast::<BlockedModels>(after)?.model_ids;
        let added = after
            .iter()
            .filter(|id| !before.contains(id))
            .cloned()
            .collect();
        let removed = before
            .iter()
            .filter(|id| !after.contains(id))
            .cloned()
            .collect();
        Ok(Box::new(BlockedModelsDiff { added, removed }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(write: impl FnOnce(&mut Output<'_>)) -> Vec<u8> {
        let mut buf = Vec::new();
        write(&mut Output::new(&mut buf, 1 << 10));
        buf
    }

    fn config(config_type: i32) -> SecurityConfig {
        SecurityConfig {
            config_type,
            hash: "h".to_owned(),
            last_modified: None,
        }
    }

    fn security(configuration: Vec<SecurityConfig>) -> Vec<u8> {
        let value = Security {
            created: Instant {
                seconds: 1,
                nanos: 2,
            },
            configuration,
        };
        bytes(|o| {
            value.created.write(o).unwrap();
            write_list(o, &value.configuration, |o, c| c.write(o)).unwrap();
        })
    }

    #[test]
    fn a_config_type_out_of_range_or_a_config_twice_is_refused() {
        let registry = crate::customs::registry();
        let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
        let read = |b: &[u8]| Security::read(&mut Input::new(b), &ctx);
        assert!(read(&security(vec![config(0), config(MAX_CONFIG_TYPE)])).is_ok());
        for bad in [-1, MAX_CONFIG_TYPE + 1] {
            let refused = read(&security(vec![config(bad)])).unwrap_err();
            assert!(refused.to_string().contains("ordinal"), "{refused}");
        }
        let refused = read(&security(vec![config(1), config(1)])).unwrap_err();
        assert!(refused.to_string().contains("twice"), "{refused}");
    }

    #[test]
    fn an_instant_java_would_refuse_or_normalise_is_refused() {
        let at = |seconds: i64, nanos: i32| bytes(|o| Instant { seconds, nanos }.write(o).unwrap());
        let read = |b: Vec<u8>| Instant::read(&mut Input::new(&b), "an instant");
        assert!(read(at(MIN_SECOND, 0)).is_ok());
        assert!(read(at(MAX_SECOND, NANOS_PER_SECOND - 1)).is_ok());
        for (seconds, nanos) in [
            (MIN_SECOND - 1, 0),
            (MAX_SECOND + 1, 0),
            (0, -1),
            (0, NANOS_PER_SECOND),
        ] {
            assert!(read(at(seconds, nanos)).is_err(), "{seconds} {nanos}");
        }
    }

    #[test]
    fn a_set_compares_without_order() {
        let a = Security {
            created: Instant {
                seconds: 1,
                nanos: 0,
            },
            configuration: vec![config(1), config(2)],
        };
        let mut b = a.clone();
        b.configuration.reverse();
        assert_eq!(a, b);
        b.configuration[0].hash = "other".to_owned();
        assert_ne!(a, b);
        b.configuration.pop();
        assert_ne!(a, b);
    }

    fn blocked(ids: &[&str]) -> BlockedModels {
        BlockedModels {
            model_ids: ids.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    fn diff(added: &[&str], removed: &[&str]) -> BlockedModelsDiff {
        BlockedModelsDiff {
            added: added.iter().map(|s| (*s).to_owned()).collect(),
            removed: removed.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn a_blocked_models_diff_adds_and_removes_and_refuses_removing_too_many() {
        let before = blocked(&["a", "b"]);
        let after = diff(&["c", "b"], &["a"]).apply(&before).unwrap();
        assert!(after.eq_custom(&blocked(&["b", "c"])));
        // An id removed that was never there still counts, as in Java.
        assert!(diff(&[], &["x", "y"]).apply(&before).is_ok());
        let refused = diff(&[], &["a", "b", "c"]).apply(&before).unwrap_err();
        assert!(matches!(refused, StateError::DiffMismatch { .. }));
        assert!(
            diff(&[], &[])
                .apply(&Security {
                    created: Instant {
                        seconds: 0,
                        nanos: 0
                    },
                    configuration: Vec::new(),
                })
                .is_err()
        );
        let d = diff(&["a"], &["b"]);
        assert_eq!(d.minimal_supported_version(), NAMED_DIFF_VERSION);
        assert!(format!("{:?}", d.clone_diff()).contains("BlockedModelsDiff"));
    }

    #[test]
    fn an_id_listed_twice_is_refused() {
        let twice = bytes(|o| write_ids(o, &["m".to_owned(), "m".to_owned()]).unwrap());
        assert!(read_ids(&mut Input::new(&twice), "ids").is_err());
        assert_ne!(blocked(&["a"]), blocked(&["a", "b"]));
    }
}
