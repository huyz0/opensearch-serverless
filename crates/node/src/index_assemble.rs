//! The index service a node serves creates with: descriptors that record
//! their changes, the bucket join and leave, and the template sets when the
//! setting is on.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_meta::PitClock;

use crate::index_delete::{DeleteService, NoSnapshots, SnapshotPins, StoreSnapshotPins};
use crate::index_route::IndexService;
use crate::index_templates::TemplateSets;

// Declared here rather than in lib.rs, which is at its line limit: the
// migration routes are mounted only beside the alias routes they move.
#[path = "migration_route/mod.rs"]
mod migration_route;
// The slot move seal, over the same writer.
#[path = "slot_seal_route.rs"]
mod slot_seal_route;
// Likewise the follow routes, which create their followers with the index service.
#[path = "replication_route/mod.rs"]
pub(crate) mod replication_route;

pub(crate) fn index_service(
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    clock: &PitClock,
    bucket_wiring: Option<&Arc<crate::writer::BucketWiring>>,
    pins: Option<Arc<dyn crate::pin_policy::PinPolicy>>,
    events: &crate::lifecycle_bus::Bus,
) -> Result<Arc<IndexService>, crate::assemble::AssembleError> {
    // Every update and delete is recorded in the change stripes, which is
    // what lets a writer confirm an index it kept without reading it.
    let stripes = config
        .registers
        .stripes(Arc::clone(store), &config.base)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    let descriptors = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?
        .record_changes_in(stripes)
        // A route node keeps names it does not hold until their stripe
        // names a create, which it records only while it routes to Java.
        .bump_creates_while(config.live.stock_upstream.switch());
    let mut indices = IndexService::new(descriptors, Arc::clone(clock), config.pit_buffer_bytes)
        .with_alias_lease(ALIAS_LEASE_TTL_MILLIS);
    // A cluster where every index is `ebs` joins none to a shared bucket.
    if let Some(buckets) = bucket_wiring.filter(|_| !config.ebs_only) {
        let (joiner, leaver) = (Arc::clone(buckets), Arc::clone(buckets));
        indices = indices.with_bucket_join(
            Arc::new(move |group, name, uuid| joiner.join(group, name, uuid)),
            Arc::new(move |bucket, uuid| leaver.leave(bucket, uuid)),
        );
    }
    if config.index_templates {
        let sets = TemplateSets::open(store, &config.base)
            .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
        indices = indices.with_templates(sets);
    }
    if let Some(policy) = pins {
        indices = indices.with_pins(policy);
    }
    #[cfg(all(feature = "reader", feature = "writer"))]
    {
        let managed = config
            .registers
            .descriptors(Arc::clone(store), &config.base, config.delete_mode)
            .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
        let ism = crate::ism_route::IsmService::new(store, &config.base, config.pit_buffer_bytes)
            .with_descriptors(managed);
        let hook = Arc::new(ism).on_create();
        let on = Arc::clone(&config.live.ism);
        // A create attaches a matching policy only while ISM is on.
        indices = indices.with_created(Arc::new(move |scratch, index, uuid, created| {
            if crate::plugin_gates::PluginGates::on(&on) {
                hook(scratch, index, uuid, created);
            }
        }));
    }
    #[cfg(all(feature = "reader", feature = "writer"))]
    {
        let refs = Arc::new(crate::knn_model_refs::ModelRefs::new(
            store,
            &config.base,
            config.pit_buffer_bytes,
        ));
        indices = indices.with_model_refs(crate::index_route::ModelRefHooks {
            add: Arc::new(move |model, index| refs.add(model, index)),
        });
    }
    let indices = Arc::new(
        indices
            .with_events(events.clone())
            .with_knn_gate(Arc::clone(&config.live.knn))
            .with_nested_gate(Arc::clone(&config.live.nested))
            .with_wildcard_gate(Arc::clone(&config.live.wildcard))
            .with_knn_faiss_hnsw_gate(Arc::clone(&config.live.knn_faiss_hnsw))
            .with_geo(config.geo)
            .with_pipelines(config.ingest_pipelines)
            .with_quorum_writes(config.quorum_writes)
            .with_ebs_only(config.ebs_only)
            .with_ebs(crate::ebs_accept::EbsAccept::new(
                // Where every index is `ebs`, the switch is always on.
                if config.ebs_only {
                    Arc::new(true.into())
                } else {
                    Arc::clone(&config.live.ebs)
                },
                config.fleet.clone(),
            ))
            .with_search_pipelines_gate(Arc::clone(&config.live.search_pipelines)),
    );
    config.live.auto_create.bind(Arc::clone(&indices) as _);
    Ok(indices)
}

/// The policy a create's pins are checked by: the module store, the
/// `all_access` role (every caller when security is off) and the cluster
/// setting `serverless.extensions.pins.allowed`. None, so that every pin is
/// refused, when the node is built without extensions or has no pool for
/// them.
#[cfg(feature = "extensions")]
pub(crate) fn pin_policy(
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    budget: &oss_mem::MemoryBudget,
    security: Option<Arc<crate::security_state::SecurityState>>,
) -> Result<Option<Arc<dyn crate::pin_policy::PinPolicy>>, crate::assemble::AssembleError> {
    if budget.limit(oss_mem::Pool::Extensions) == 0 {
        return Ok(None);
    }
    let admin: crate::extension_pins::Admin = match security {
        // Security off: every caller is the administrator.
        None => Arc::new(|_| true),
        Some(state) => Arc::new(move |user| {
            user.is_some_and(|u| {
                state
                    .config()
                    .is_ok_and(|c| c.all_access(crate::security_who::who(u)))
            })
        }),
    };
    let policy = crate::extension_pins::ModulePins::new(
        Arc::clone(store),
        &config.base,
        crate::extension_host::host(),
        budget.clone(),
        admin,
    )
    .gated_by_the_cluster_setting(&config.registers)
    .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    Ok(Some(Arc::new(policy)))
}

/// Without the `extensions` feature no pin is allowed.
#[cfg(not(feature = "extensions"))]
pub(crate) fn pin_policy(
    _config: &crate::assemble::Config,
    _store: &Arc<dyn BlobStore>,
    _budget: &oss_mem::MemoryBudget,
    _security: Option<Arc<crate::security_state::SecurityState>>,
) -> Result<Option<Arc<dyn crate::pin_policy::PinPolicy>>, crate::assemble::AssembleError> {
    Ok(None)
}

pub(crate) fn delete_service(
    role: &Arc<crate::writer::WriterRole>,
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    clock: &PitClock,
    bucket_wiring: Option<&Arc<crate::writer::BucketWiring>>,
    events: &crate::lifecycle_bus::Bus,
) -> Result<Arc<DeleteService>, crate::assemble::AssembleError> {
    // With the snapshot routes on, a delete reads the snapshots before it
    // purges: a shallow snapshot names the index's blobs and copies none.
    let snapshots: Arc<dyn SnapshotPins> = if config.snapshots {
        Arc::new(StoreSnapshotPins::new(
            Arc::clone(store),
            &config.base,
            config.janitor_max_views,
            config.pit_buffer_bytes,
        ))
    } else {
        Arc::new(NoSnapshots)
    };
    DeleteService::new(
        (&config.registers, store),
        &config.base,
        config.delete_mode,
        Arc::clone(clock),
        snapshots,
        config.pit_buffer_bytes,
        config.inline_purge_max_shards,
    )
    .map(|service| match bucket_wiring {
        Some(buckets) => {
            let leaver = Arc::clone(buckets);
            service.with_bucket_leave(Arc::new(move |bucket, uuid| leaver.leave(bucket, uuid)))
        }
        None => service,
    })
    .map(|mut service| {
        service.writer = Arc::downgrade(role);
        service.with_events(events.clone())
    })
    .map(Arc::new)
    .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))
}

/// The restore route, answering 501 until `serverless.snapshots.restore.enabled`
/// (with the take's switches) is on.
pub(crate) fn restore_routes(
    router: oss_rest::Router,
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    clock: &PitClock,
    deletes: &Arc<DeleteService>,
    budget: &oss_mem::MemoryBudget,
) -> Result<
    (
        oss_rest::Router,
        Option<Arc<crate::restore_background::BackgroundRestores>>,
    ),
    crate::assemble::AssembleError,
> {
    if !config.snapshots {
        return Ok((router, None));
    }
    if config.ebs_only {
        return crate::snapshot_restore_route::refused_routes(router)
            .map(|router| (router, None))
            .map_err(crate::assemble::AssembleError::Route);
    }
    let restores = crate::restore_background::BackgroundRestores::new(
        config.restore_background,
        budget.clone(),
    );
    let descriptors = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    let service = crate::snapshot_restore_route::SnapshotRestoreService::new(
        (config.registers.clone(), Arc::clone(store)),
        &config.base,
        descriptors,
        Arc::clone(deletes),
        Arc::clone(clock),
        config.snapshots_take && config.snapshots_restore,
        crate::snapshot_restore_route::COPY_CHUNK_BYTES,
    )
    .with_background(Arc::clone(&restores))
    .with_alias_buffers(config.pit_buffer_bytes, ALIAS_LEASE_TTL_MILLIS)
    .with_system_indices(crate::admin_assemble::system_indices(config))
    .with_stock(crate::stock_restore_route::StockRestoreSettings {
        enabled: config.snapshots_stock,
        roots: oss_blob::SourceRoots::parse(&config.stock_roots.0, &config.stock_roots.1),
        fanout: config.stock_fanout,
        s3: config
            .stock_s3
            .clone()
            .map(|s3| crate::stock_restore_route::StockS3 {
                source: s3,
                own_prefix: config.base.clone(),
            }),
    });
    crate::snapshot_restore_route::routes(router, Arc::new(service))
        .map(|router| (router, Some(restores)))
        .map_err(crate::assemble::AssembleError::Route)
}

/// How long an alias change's reservation holds before another writer may
/// undo it.
pub(crate) const ALIAS_LEASE_TTL_MILLIS: i64 = 30_000;

/// The alias routes, and the migration routes that move aliases at
/// cutover, over one alias service.
pub(crate) fn alias_routes(
    router: oss_rest::Router,
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    clock: &PitClock,
    role: &Arc<crate::writer::WriterRole>,
) -> Result<(oss_rest::Router, Arc<crate::alias_route::AliasService>), crate::assemble::AssembleError>
{
    let aliases = alias_service(config, store, clock)?;
    let router = crate::alias_route::routes(router, Arc::clone(&aliases))
        .map_err(crate::assemble::AssembleError::Route)?;
    let router = migration_route::mount(router, config, store, role, &aliases)?;
    let router = slot_seal_route::mount(
        router,
        role,
        &config.live.clusters,
        (seal_descriptors(config, store)?, config.pit_buffer_bytes),
    )
    .map_err(crate::assemble::AssembleError::Route)?;
    Ok((router, aliases))
}

/// The catalog a slot seal writes its record in, recording changes in the
/// same stripes as the index routes.
fn seal_descriptors(
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
) -> Result<oss_meta::DescriptorStore, crate::assemble::AssembleError> {
    let stripes = config
        .registers
        .stripes(Arc::clone(store), &config.base)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    Ok(config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?
        .record_changes_in(stripes))
}

/// The alias service over the same descriptors and change stripes as the
/// index routes.
pub(crate) fn alias_service(
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    clock: &PitClock,
) -> Result<Arc<crate::alias_route::AliasService>, crate::assemble::AssembleError> {
    let stripes = config
        .registers
        .stripes(Arc::clone(store), &config.base)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    let descriptors = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?
        .record_changes_in(stripes);
    Ok(Arc::new(crate::alias_route::AliasService::new(
        descriptors,
        Arc::clone(clock),
        config.pit_buffer_bytes,
        ALIAS_LEASE_TTL_MILLIS,
    )))
}

/// The settings update route over the same descriptors and change stripes as
/// the index routes, and the follow routes, whose stop lifts a block through it.
pub(crate) fn settings_routes(
    router: oss_rest::Router,
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    (role, indices, deletes, budget): (
        &Arc<crate::writer::WriterRole>,
        &Arc<IndexService>,
        &Arc<DeleteService>,
        &oss_mem::MemoryBudget,
    ),
) -> Result<
    (
        oss_rest::Router,
        Arc<crate::settings_route::SettingsService>,
    ),
    crate::assemble::AssembleError,
> {
    let stripes = config
        .registers
        .stripes(Arc::clone(store), &config.base)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    let descriptors = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?
        .record_changes_in(stripes);
    let service = Arc::new(
        crate::settings_route::SettingsService::new(
            descriptors,
            config.pit_buffer_bytes,
            config.ingest_pipelines,
        )
        .with_search_pipelines_gate(Arc::clone(&config.live.search_pipelines))
        .with_role(Arc::clone(role))
        .with_follows(Arc::clone(store), &config.base),
    );
    let router = crate::settings_route::routes(router, &service)
        .map_err(crate::assemble::AssembleError::Route)?;
    let router = replication_route::mount(
        router,
        config,
        store,
        (indices, &service, deletes, budget, role),
    )?;
    Ok((router, service))
}

/// Adds the settings update, data stream and rollover routes: backing indices are made by `indices` and
/// removed by `deletes`.
pub(crate) fn stream_routes<S: BlobStore + 'static>(
    router: oss_rest::Router,
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    clock: &PitClock,
    indices: &Arc<IndexService>,
    deletes: &Arc<DeleteService>,
    search: &Arc<crate::search::SearchService<S>>,
) -> Result<oss_rest::Router, crate::assemble::AssembleError> {
    let descriptors = || {
        let stripes = config
            .registers
            .stripes(Arc::clone(store), &config.base)
            .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
        config
            .registers
            .descriptors(Arc::clone(store), &config.base, config.delete_mode)
            .map(|d| d.record_changes_in(stripes))
            .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))
    };
    let rollover = Arc::new(
        crate::rollover_route::RolloverService::new(
            Arc::clone(indices),
            Arc::clone(deletes),
            descriptors()?,
            Arc::clone(clock),
            config.pit_buffer_bytes,
            ALIAS_LEASE_TTL_MILLIS,
        )
        .with_counter(Arc::new(crate::rollover_route::SearchCount::new(
            Arc::clone(search),
        ))),
    );
    let service = Arc::new(crate::data_stream_route::DataStreamService::new(
        Arc::clone(indices),
        Arc::clone(deletes),
        descriptors()?,
        Arc::clone(clock),
        config.pit_buffer_bytes,
        ALIAS_LEASE_TTL_MILLIS,
    ));
    let router = crate::data_stream_route::routes(router, service)
        .map_err(crate::assemble::AssembleError::Route)?;
    crate::rollover_route::routes(router, rollover).map_err(crate::assemble::AssembleError::Route)
}

#[cfg(all(test, feature = "extensions"))]
mod tests {
    use oss_blob::Emulator;
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};

    use super::*;
    use crate::assemble::Config;

    fn budget(extensions: usize) -> MemoryBudget {
        let mut c = BudgetConfig::new(256 << 20)
            .with_pool(Pool::RequestBodies, 32 << 20)
            .expect("fits");
        if extensions > 0 {
            c = c.with_pool(Pool::Extensions, extensions).expect("fits");
        }
        MemoryBudget::new(&c)
    }

    fn store() -> Arc<dyn BlobStore> {
        Arc::new(Emulator::new(1 << 24, 1))
    }

    // docs/specs/extension-analyzer AC-14
    #[test]
    fn a_node_with_no_extensions_pool_has_no_pin_policy() {
        let config = Config::new("", "n", [0; 6]);
        let none = pin_policy(&config, &store(), &budget(0), None).expect("built");
        assert!(none.is_none());
        let some = pin_policy(&config, &store(), &budget(16 << 20), None).expect("built");
        assert!(some.is_some());
    }

    // docs/specs/extension-analyzer AC-9
    #[test]
    fn with_security_off_every_caller_may_pin_and_the_cluster_setting_is_the_gate() {
        let config = Config::new("", "n", [0; 6]);
        let policy = pin_policy(&config, &store(), &budget(16 << 20), None)
            .expect("built")
            .expect("a policy");
        assert!(policy.authorised(None));
        assert!(
            policy.allowed().is_err(),
            "nothing is written to the cluster register: pins are off"
        );
    }
}
