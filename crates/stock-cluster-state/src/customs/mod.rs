//! The customs a node decodes: every `Metadata.Custom` and
//! `ClusterState.Custom` a default 3.10.0 distribution can write, or the
//! reason one is refused at join.
//!
//! Ported from `ClusterModule.getNamedWriteables` at 3.10.0 and the
//! bundled plugins' `getNamedWriteables`. A custom has no length prefix, so
//! one no codec decodes refuses the whole state by its name.

pub mod common;
pub mod data_streams;
pub mod deployments;
pub mod graveyard;
pub mod in_progress;
pub mod pipelines;
pub mod plugins;
pub mod replication;
pub mod replication_tasks;
pub mod repositories;
pub mod routing;
pub mod snapshots;
pub mod tasks;
pub mod templates;
pub mod value;
pub mod views;
pub mod workload;

use std::sync::Arc;

use crate::custom::{CustomCodec, CustomRegistry, CustomScope};

use self::value::{CompleteCodec, MapCodec, WholeCodec};

/// The codecs, by scope.
fn codecs() -> Vec<(CustomScope, Arc<dyn CustomCodec>)> {
    use CustomScope::{ClusterState, Metadata};
    vec![
        (Metadata, Arc::new(graveyard::GraveyardCodec)),
        (
            Metadata,
            Arc::new(CompleteCodec::<repositories::Repositories>::new()),
        ),
        (
            Metadata,
            Arc::new(MapCodec::<pipelines::IngestPipelines>::new()),
        ),
        (
            Metadata,
            Arc::new(MapCodec::<pipelines::SearchPipelines>::new()),
        ),
        (
            Metadata,
            Arc::new(MapCodec::<pipelines::StoredScripts>::new()),
        ),
        (
            Metadata,
            Arc::new(CompleteCodec::<routing::WeightedRouting>::new()),
        ),
        (
            Metadata,
            Arc::new(CompleteCodec::<routing::Decommission>::new()),
        ),
        (Metadata, Arc::new(MapCodec::<views::Views>::new())),
        (
            Metadata,
            Arc::new(MapCodec::<templates::ComponentTemplates>::new()),
        ),
        (
            Metadata,
            Arc::new(MapCodec::<templates::ComposableTemplates>::new()),
        ),
        (
            Metadata,
            Arc::new(MapCodec::<data_streams::DataStreams>::new()),
        ),
        (
            Metadata,
            Arc::new(MapCodec::<replication::ReplicationStates>::new()),
        ),
        (
            Metadata,
            Arc::new(WholeCodec::<replication::BulkReplication>::new()),
        ),
        (Metadata, Arc::new(plugins::BlockedModelsCodec)),
        (
            ClusterState,
            Arc::new(CompleteCodec::<plugins::Security>::new()),
        ),
        (
            Metadata,
            Arc::new(CompleteCodec::<deployments::Deployments>::new()),
        ),
        (
            Metadata,
            Arc::new(MapCodec::<workload::WorkloadGroups>::new()),
        ),
        (
            ClusterState,
            Arc::new(CompleteCodec::<in_progress::Cleanups>::new()),
        ),
        (
            ClusterState,
            Arc::new(CompleteCodec::<in_progress::Deletions>::new()),
        ),
        (
            ClusterState,
            Arc::new(CompleteCodec::<in_progress::Restores>::new()),
        ),
        (
            ClusterState,
            Arc::new(CompleteCodec::<snapshots::Snapshots>::new()),
        ),
        (
            Metadata,
            Arc::new(CompleteCodec::<tasks::PersistentTasks>::new()),
        ),
    ]
}

/// The registry a node decodes cluster states with.
pub fn registry() -> CustomRegistry {
    let mut registry = CustomRegistry::empty();
    for (scope, codec) in codecs() {
        // Every name in `codecs` is distinct (`every_codec_registers_once`
        // holds it), so this never refuses.
        registry.register(scope, codec).ok();
    }
    registry
}

/// The customs a 3.10.0 distribution with its bundled plugins can write
/// that [`registry`] does not decode, and why: a state carrying one is
/// refused at join with the custom's name.
pub const REFUSED: &[(CustomScope, &str, &str)] = &[];

/// Why a stock custom is refused at join, for the message a refused
/// state is reported with; none for a name that is decoded or unknown.
pub fn refusal_reason(scope: CustomScope, name: &str) -> Option<&'static str> {
    reason_in(REFUSED, scope, name)
}

fn reason_in(
    table: &[(CustomScope, &str, &'static str)],
    scope: CustomScope,
    name: &str,
) -> Option<&'static str> {
    table
        .iter()
        .find(|(s, n, _)| *s == scope && *n == name)
        .map(|(_, _, reason)| *reason)
}

#[cfg(test)]
#[path = "fixture_tests.rs"]
mod fixture_tests;

#[cfg(test)]
#[path = "value_tests.rs"]
mod value_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::StateError;

    #[test]
    fn every_codec_registers_once() {
        let registry = registry();
        let total = [CustomScope::Metadata, CustomScope::ClusterState]
            .iter()
            .map(|s| registry.names(*s).count())
            .sum::<usize>();
        assert_eq!(total, codecs().len());
    }

    /// A name no codec decodes is refused by its scope and name.
    #[test]
    fn the_stub_refuses_every_custom_by_name() {
        let registry = registry();
        for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
            assert_eq!(
                registry.codec(scope, "no-such-custom").err(),
                Some(StateError::UnknownCustom {
                    scope,
                    name: "no-such-custom".to_owned()
                })
            );
        }
    }

    #[test]
    fn a_refused_custom_is_refused_by_name_and_never_decoded() {
        // Every custom a 3.10.0 bundle writes is decoded today, so REFUSED
        // is empty; the same checks run on a table holding a name the
        // registry lacks, as a later version's custom would be.
        assert!(REFUSED.is_empty());
        assert_refused(REFUSED);
        assert_refused(&[(CustomScope::ClusterState, "later", "not ported yet")]);
        assert_eq!(
            refusal_reason(CustomScope::Metadata, "index-graveyard"),
            None
        );
    }

    /// Each name of `table` has its reason and is refused by name.
    fn assert_refused(table: &[(CustomScope, &str, &'static str)]) {
        let registry = registry();
        for (scope, name, reason) in table {
            assert!(!reason.is_empty());
            assert_eq!(reason_in(table, *scope, name), Some(*reason));
            assert_eq!(reason_in(table, *scope, "index-graveyard"), None);
            assert_eq!(
                registry.codec(*scope, name).err(),
                Some(StateError::UnknownCustom {
                    scope: *scope,
                    name: (*name).to_owned()
                })
            );
        }
    }
}
