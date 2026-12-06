//! The route table of the ML Commons registry, under `/_plugins/_ml`.

use std::sync::Arc;

use oss_rest::{Method, Request, Response, RestError, RouteError, Router};

use super::MlService;

/// The query parameters a registry request accepts: the timeouts every
/// admin route takes.
const PARAMS: &[&str] = &[
    "master_timeout",
    "cluster_manager_timeout",
    "timeout",
    "max_results",
    "next_token",
];

type Handler = fn(&MlService, &mut Request<'_>, &mut Response<'_>) -> Result<(), RestError>;

/// The model group and connector routes.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: &Arc<MlService>) -> Result<Router, RouteError> {
    let table: [(Method, &'static str, Handler); 72] = [
        (
            Method::Post,
            "/_plugins/_ml/model_groups/_register",
            MlService::register_group,
        ),
        (
            Method::Get,
            "/_plugins/_ml/model_groups/_search",
            MlService::search_groups,
        ),
        (
            Method::Post,
            "/_plugins/_ml/model_groups/_search",
            MlService::search_groups,
        ),
        (
            Method::Put,
            "/_plugins/_ml/model_groups/{model_group_id}",
            MlService::update_group,
        ),
        (
            Method::Get,
            "/_plugins/_ml/model_groups/{model_group_id}",
            MlService::get_group,
        ),
        (
            Method::Delete,
            "/_plugins/_ml/model_groups/{model_group_id}",
            MlService::delete_group,
        ),
        (
            Method::Post,
            "/_plugins/_ml/connectors/_create",
            MlService::create_connector,
        ),
        (
            Method::Get,
            "/_plugins/_ml/connectors/_search",
            MlService::search_connectors,
        ),
        (
            Method::Post,
            "/_plugins/_ml/connectors/_search",
            MlService::search_connectors,
        ),
        (
            Method::Put,
            "/_plugins/_ml/connectors/{connector_id}",
            MlService::update_connector,
        ),
        (
            Method::Get,
            "/_plugins/_ml/connectors/{connector_id}",
            MlService::get_connector,
        ),
        (
            Method::Get,
            "/_plugins/_ml/connectors/{connector_id}/tools",
            MlService::connector_tools,
        ),
        (
            Method::Delete,
            "/_plugins/_ml/connectors/{connector_id}",
            MlService::delete_connector,
        ),
        (
            Method::Post,
            "/_plugins/_ml/agents/_register",
            MlService::register_agent,
        ),
        (
            Method::Get,
            "/_plugins/_ml/agents/_search",
            MlService::search_agents,
        ),
        (
            Method::Post,
            "/_plugins/_ml/agents/_search",
            MlService::search_agents,
        ),
        (
            Method::Get,
            "/_plugins/_ml/agents/{agent_id}",
            MlService::get_agent,
        ),
        (
            Method::Put,
            "/_plugins/_ml/agents/{agent_id}",
            MlService::update_agent,
        ),
        (
            Method::Post,
            "/_plugins/_ml/agents/{agent_id}/_execute",
            MlService::execute_agent,
        ),
        (
            Method::Post,
            "/_plugins/_ml/memory",
            MlService::create_memory,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory",
            MlService::list_memories,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory/_search",
            MlService::search_memories,
        ),
        (
            Method::Post,
            "/_plugins/_ml/memory/_search",
            MlService::search_memories,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory/message/{message_id}",
            MlService::get_message,
        ),
        (
            Method::Put,
            "/_plugins/_ml/memory/message/{message_id}",
            MlService::update_message,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory/message/{message_id}/traces",
            MlService::get_traces,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory/{memory_id}",
            MlService::get_memory,
        ),
        (
            Method::Put,
            "/_plugins/_ml/memory/{memory_id}",
            MlService::update_memory,
        ),
        (
            Method::Delete,
            "/_plugins/_ml/memory/{memory_id}",
            MlService::delete_memory,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory/{memory_id}/_search",
            MlService::search_messages,
        ),
        (
            Method::Post,
            "/_plugins/_ml/memory/{memory_id}/_search",
            MlService::search_messages,
        ),
        (
            Method::Post,
            "/_plugins/_ml/memory/{memory_id}/messages",
            MlService::add_message,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory/{memory_id}/messages",
            MlService::list_messages,
        ),
        (
            Method::Delete,
            "/_plugins/_ml/agents/{agent_id}",
            MlService::delete_agent,
        ),
        (Method::Get, "/_plugins/_ml/tools", MlService::list_tools),
        (
            Method::Get,
            "/_plugins/_ml/tools/{tool_name}",
            MlService::get_tool,
        ),
        (
            Method::Get,
            "/_plugins/_ml/profile/models",
            MlService::profile_models,
        ),
        (
            Method::Get,
            "/_plugins/_ml/profile/models/{model_id}",
            MlService::profile_model,
        ),
        (
            Method::Get,
            "/_plugins/_ml/profile/tasks",
            MlService::profile_tasks,
        ),
        (Method::Get, "/_plugins/_ml/stats", MlService::ml_stats),
        (
            Method::Get,
            "/_plugins/_ml/stats/{stat}",
            MlService::ml_stats,
        ),
        (
            Method::Post,
            "/_plugins/_ml/models/meta",
            MlService::register_meta,
        ),
        (
            Method::Post,
            "/_plugins/_ml/models/{model_id}/upload_chunk/{chunk_number}",
            MlService::upload_chunk,
        ),
        (
            Method::Post,
            "/_plugins/_ml/models/_register",
            MlService::register_model,
        ),
        (
            Method::Get,
            "/_plugins/_ml/models/_search",
            MlService::search_models,
        ),
        (
            Method::Post,
            "/_plugins/_ml/models/_search",
            MlService::search_models,
        ),
        (
            Method::Put,
            "/_plugins/_ml/models/{model_id}",
            MlService::update_model,
        ),
        (
            Method::Get,
            "/_plugins/_ml/models/{model_id}",
            MlService::get_model,
        ),
        (
            Method::Delete,
            "/_plugins/_ml/models/{model_id}",
            MlService::delete_model,
        ),
        (
            Method::Post,
            "/_plugins/_ml/models/{model_id}/_deploy",
            MlService::deploy_model,
        ),
        (
            Method::Post,
            "/_plugins/_ml/models/{model_id}/_undeploy",
            MlService::undeploy_model,
        ),
        (
            Method::Get,
            "/_plugins/_ml/tasks/_search",
            MlService::search_tasks,
        ),
        (
            Method::Post,
            "/_plugins/_ml/tasks/_search",
            MlService::search_tasks,
        ),
        (
            Method::Get,
            "/_plugins/_ml/tasks/{task_id}",
            MlService::get_task,
        ),
        (
            Method::Delete,
            "/_plugins/_ml/tasks/{task_id}",
            MlService::delete_task,
        ),
        (
            Method::Post,
            "/_plugins/_ml/models/{model_id}/_predict",
            MlService::predict_model,
        ),
        (
            Method::Post,
            "/_plugins/_ml/_predict/{algorithm}/{model_id}",
            MlService::predict_algorithm,
        ),
        (
            Method::Post,
            "/_plugins/_ml/_train/{algorithm}",
            MlService::train_algorithm,
        ),
        (
            Method::Post,
            "/_plugins/_ml/_train_predict/{algorithm}",
            MlService::train_algorithm,
        ),
        (
            Method::Post,
            "/_plugins/_ml/_execute/{algorithm}",
            MlService::execute_algorithm,
        ),
        (
            Method::Post,
            "/_plugins/_ml/memory_containers/_create",
            MlService::create_container,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory_containers/_search",
            MlService::search_containers,
        ),
        (
            Method::Post,
            "/_plugins/_ml/memory_containers/_search",
            MlService::search_containers,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory_containers/{memory_container_id}",
            MlService::get_container,
        ),
        (
            Method::Put,
            "/_plugins/_ml/memory_containers/{memory_container_id}",
            MlService::update_container,
        ),
        (
            Method::Delete,
            "/_plugins/_ml/memory_containers/{memory_container_id}",
            MlService::delete_container,
        ),
        (
            Method::Post,
            "/_plugins/_ml/memory_containers/{memory_container_id}/memories",
            MlService::add_agentic_memory,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory_containers/{memory_container_id}/memories/{memory_type}/_search",
            MlService::search_agentic_memories,
        ),
        (
            Method::Post,
            "/_plugins/_ml/memory_containers/{memory_container_id}/memories/{memory_type}/_search",
            MlService::search_agentic_memories,
        ),
        (
            Method::Get,
            "/_plugins/_ml/memory_containers/{memory_container_id}/memories/{memory_type}/{memory_id}",
            MlService::get_agentic_memory,
        ),
        (
            Method::Put,
            "/_plugins/_ml/memory_containers/{memory_container_id}/memories/{memory_type}/{memory_id}",
            MlService::update_agentic_memory,
        ),
        (
            Method::Delete,
            "/_plugins/_ml/memory_containers/{memory_container_id}/memories/{memory_type}/{memory_id}",
            MlService::delete_agentic_memory,
        ),
    ];
    service.me.set(Arc::downgrade(service)).ok();
    let mut router = router;
    for (method, path, handler) in table {
        let service = Arc::clone(service);
        router = router.route(
            method,
            path,
            PARAMS,
            move |q: &mut Request<'_>, r: &mut Response<'_>| handler(&service, q, r),
        )?;
    }
    Ok(router)
}

/// Mounts the registry routes, served while the node's ML switch is on.
pub(crate) fn mount(
    router: Router,
    store: &Arc<dyn oss_blob::BlobStore>,
    config: &crate::assemble::Config,
    budget: &oss_mem::MemoryBudget,
    search: Arc<dyn crate::ad_route::WindowSearch>,
    memory: (Arc<crate::bulk_route::BulkService>, Indices),
) -> Result<Router, crate::assemble::AssembleError> {
    // Operator setting, never a cluster setting: the endpoints connectors may call.
    let pattern = std::env::var("OSS_ML_TRUSTED_ENDPOINTS").unwrap_or_default();
    let trusted = oss_ml::connector::Trusted::parse(&pattern)
        .map_err(crate::assemble::AssembleError::Security)?;
    let urls = std::env::var("OSS_ML_TRUSTED_URL_REGEX").unwrap_or_default();
    let trusted_url = oss_ml::connector::Trusted::parse(&urls)
        .map_err(crate::assemble::AssembleError::Security)?;
    let ml = MlService::new(store, &config.base, config.pit_buffer_bytes)
        .with_trusted(trusted)
        .with_trusted_url(trusted_url)
        .with_node_id(&config.node_id)
        .with_local(local_of(budget))
        .with_memory(Arc::new(memory_store(memory, &search)))
        .with_search(search)
        .with_agent_limits(super::AgentLimits::from_env());
    let router = router.gated(Some(Arc::clone(&config.live.ml)));
    router
        .mount_for("ml", |router| routes(router, &Arc::new(ml)))
        .map(|router| router.gated(None))
        .map_err(crate::assemble::AssembleError::Route)
}

/// The node's local-model budget: the ONNX runtime from `OSS_ML_ONNX_RUNTIME_PATH`, and
/// the TorchScript worker from `OSS_ML_TORCH_WORKER` with libtorch's directory in
/// `OSS_ML_LIBTORCH_PATH`.
fn local_of(budget: &oss_mem::MemoryBudget) -> super::Local {
    let path = |name: &str| std::env::var_os(name).map(std::path::PathBuf::from);
    let local = super::Local::new(budget, path("OSS_ML_ONNX_RUNTIME_PATH"));
    match path("OSS_ML_TORCH_WORKER") {
        Some(worker) => local.with_torch(super::Torch {
            worker,
            libtorch: path("OSS_ML_LIBTORCH_PATH"),
        }),
        None => local,
    }
}

/// The node's memory store over `bulk`, creating its indexes through `indices` when it has them.
fn memory_store(
    (bulk, indices): (Arc<crate::bulk_route::BulkService>, Indices),
    search: &Arc<dyn crate::ad_route::WindowSearch>,
) -> crate::ml_memory_store::NodeMemory {
    let store = crate::ml_memory_store::NodeMemory::new(bulk, Arc::clone(search));
    #[cfg(feature = "coordinator")]
    let store = match indices {
        Some(indices) => store.with_indices(indices),
        None => store,
    };
    #[cfg(not(feature = "coordinator"))]
    let _ = indices;
    store
}

/// The service that creates an index, where the node has one.
#[cfg(feature = "coordinator")]
pub(crate) type Indices = Option<Arc<crate::index_route::IndexService>>;
/// The service that creates an index, where the node has one.
#[cfg(not(feature = "coordinator"))]
pub(crate) type Indices = Option<std::convert::Infallible>;
