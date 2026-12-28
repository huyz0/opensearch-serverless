//! A node that joins a stock OpenSearch cluster as a member (spec
//! `docs/specs/stock-member`).
//!
//! It binds the transport with the coordination actions as plain stock
//! actions, runs the Zen2 follower of `oss-stock-coordination` on one
//! thread, and applies each published state with `oss-stock-cluster-state`.
//! The data plane acts on each applied state for the `hybrid` and `ebs`
//! copies the manager assigns here (spec `docs/specs/stock-shard-lifecycle`).
//! A member advertises no data role yet, so none is assigned; one placed
//! anyway is failed by name, and the member makes no object-store request.

mod applier;
mod calls;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the shard lifecycle and REST slices call it")
)]
mod catalog;
mod committed;
mod config;
mod data_plane;
mod driver;
mod errors;
mod handlers;
mod host;
mod http_tls;
mod no_manager;
mod nodes;
mod placement;
mod repo_verify;
mod rest;
mod shard_actions;
mod tls;

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc::sync_channel;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_stock_coordination::Follower;
use oss_transport::client::{Client, ClientConfig};
use oss_transport::server::{Server, ServerConfig};

use crate::boot::persisted::node_settings::NodeSettings;
use crate::profile::Profile;

pub(crate) use config::MemberConfig;

/// The memory a member holds for transport frames: a published cluster
/// state is one frame, inflated once.
const TRANSPORT_BYTES: usize = 768 * 1024 * 1024;
/// The largest cluster state accepted, once inflated.
const STATE_LIMIT: usize = 256 * 1024 * 1024;
/// The bytes of requests waiting for the follower's thread, and the largest
/// frame: one compressed state fits.
const QUEUED_BYTES: usize = 256 * 1024 * 1024;
/// Requests the follower's thread may have waiting.
const INBOX: usize = 1024;
/// Members of the stock cluster the server is sized for.
const MAX_MEMBERS: usize = 256;

/// The stock member profile.
pub(crate) struct Member;

/// A running member. Dropping it closes the data plane's copies first,
/// while the transport still serves: an `ebs` primary's last commit is
/// kept by holders that read it from this member, as a serverless node
/// closes its shards before its transport. A shard request reaching a copy
/// being closed is refused as not held. Then the transport stops, so
/// answers still owed fail without a socket write, then the follower.
pub(crate) struct Running {
    /// Taken first when the member drops, whatever the fields' order.
    data_plane: Option<data_plane::DataPlane>,
    server: Server,
    /// The signed serverless actions of a member serving `ebs`: its quorum
    /// log replica, closed once the transport stops.
    _signed: Option<data_plane::Signed>,
    /// The lease renewal, and the bucket it fences, of a member serving a
    /// storage mode.
    _bucket: Option<(data_plane::Fence, data_plane::Bucket)>,
    driver: driver::Driver,
    committed: Arc<committed::Committed>,
    client: Arc<Client>,
    local: Arc<nodes::Local>,
}

impl Drop for Running {
    fn drop(&mut self) {
        // The copies close while the transport, the replica and the lease
        // still serve them; the other parts then drop in field order.
        drop(self.data_plane.take());
    }
}

impl Running {
    /// The transport address the member listens on.
    pub(crate) fn address(&self) -> std::net::SocketAddr {
        self.server.address()
    }

    /// Reports the HTTP listener at `address`, taking bodies up to
    /// `max_content_length` bytes, in the member's node info.
    pub(crate) fn serving_http(&self, address: std::net::SocketAddr, max_content_length: u64) {
        self.local.serving_http(address, max_content_length);
    }

    /// The manager followed, and the version and UUID of the last state
    /// applied.
    pub(crate) fn view(&self) -> (Option<String>, Option<i64>, Option<String>) {
        let view = self.driver.view();
        let view = view
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            view.leader.as_ref().map(|l| l.name.clone()),
            view.applied_version,
            view.applied_uuid.clone(),
        )
    }

    /// The transport client, for the HTTP front's questions to Java nodes.
    pub(crate) fn client(&self) -> Arc<Client> {
        Arc::clone(&self.client)
    }

    /// Where serverless indices' settings records go, on a member serving
    /// a storage mode.
    pub(crate) fn records(&self) -> Option<Arc<dyn catalog::settings::RecordStore>> {
        self._bucket.as_ref().map(|(_, bucket)| {
            Arc::new(catalog::settings::BucketRecords::new(
                Arc::clone(&bucket.store),
                &bucket.config.base,
            )) as Arc<dyn catalog::settings::RecordStore>
        })
    }

    /// The applied state, for the HTTP front.
    pub(crate) fn committed(&self) -> Arc<committed::Committed> {
        Arc::clone(&self.committed)
    }

    /// Closes the copies, then stops the transport, then the follower: a
    /// Java manager sees the connection drop and removes the node.
    pub(crate) fn stop(self) {
        drop(self);
    }

    /// Begins the stop: no copy's close starts at or past `by` (a copy
    /// left open stays held, and a successor replays it), then waiting
    /// reads end, which also wakes the data plane to close its copies. The
    /// deadline is set first: the plane reads it as soon as it wakes.
    pub(crate) fn begin_stop(&self, by: std::time::Instant) {
        if let Some(plane) = &self.data_plane {
            plane.stop_by(by);
        }
        self.committed.close();
    }
}

/// Starts a member with `config`.
///
/// # Errors
///
/// The memory split, the transport bind or the follower thread failing.
pub(crate) fn start(config: &MemberConfig) -> Result<Running, String> {
    let budget = BudgetConfig::new(TRANSPORT_BYTES)
        .with_pool(Pool::Transport, TRANSPORT_BYTES)
        .map_err(|e| format!("memory: {e}"))?;
    let budget = MemoryBudget::new(&budget);
    let (events, inbox) = sync_channel(INBOX);
    let client_config = ClientConfig {
        security: config.tls.clone(),
        ..ClientConfig::default()
    };
    let client = Arc::new(Client::new(client_config, budget.clone()));
    // The bind names its port, so the node describes itself before binding.
    let me = config.local(config.bind);
    let mut handlers = handlers::handlers(&events, QUEUED_BYTES);
    let local = Arc::new(nodes::Local::new(
        me.clone(),
        &config.cluster,
        Arc::clone(client.traffic()),
    ));
    nodes::add_handlers(&mut handlers, &local);
    let ledger = Arc::new(std::sync::Mutex::new(data_plane::Ledger::default()));
    let later = Arc::new(data_plane::Later::default());
    let settled = Arc::new(data_plane::Settled::default());
    let engine: Arc<dyn data_plane::Engine> = Arc::clone(&later) as Arc<dyn data_plane::Engine>;
    let committed = Arc::new(committed::Committed::default());
    let reporter = Arc::new(data_plane::OverTransport(Arc::clone(&client)));
    let (engine, guard) =
        placement::guard::guard(&config.placement, engine, &committed, reporter.clone());
    shard_actions::add(
        &mut handlers,
        Arc::new(data_plane::Held {
            ledger: Arc::clone(&ledger),
            engine: Arc::clone(&engine),
        }),
        shard_actions::Member::over(&committed, &client, &settled),
    );
    data_plane::add_handlers(&mut handlers, (&me, &config.placement), &committed, &engine);
    let mut server_config =
        ServerConfig::new(me, &config.cluster, MAX_MEMBERS).counting_in(client.traffic());
    server_config.max_frame_bytes = QUEUED_BYTES;
    server_config.lanes = shard_actions::lanes();
    repo_verify::wire(
        (&mut handlers, &mut server_config.lanes),
        config,
        &committed,
    );
    // A Java node opens a dozen channels to each peer and may never use
    // most of them; one closed drops the connection, and the node with it.
    server_config.handshake_timeout = std::time::Duration::ZERO;
    server_config.idle_timeout = std::time::Duration::ZERO;
    server_config.security = config.tls.clone();
    // A member serving a mode opens its object store once, for the signed
    // actions' secret and for the bucket.
    let store = match &config.data {
        Some(data) => Some(
            crate::boot::support::store_of(&data.store)
                .map_err(|e| format!("the object store: {e}"))?,
        ),
        None => None,
    };
    let signed = match (&config.data, &store) {
        (Some(data), Some(store)) => data_plane::Signed::add(
            (&mut handlers, &mut server_config),
            data,
            (store, &config.ephemeral),
        )?,
        _ => None,
    };
    let server = Server::bind(config.bind, server_config, budget, handlers)
        .map_err(|e| format!("transport bind {}: {e}", config.bind))?;
    let bucket = match (&config.data, store) {
        (Some(data), Some(store)) => Some(open_bucket(
            config,
            (data, store),
            (&server, signed.as_ref().map(|signed| (signed, &client))),
            (&committed, &later),
        )?),
        _ => None,
    };
    let mut follower = Follower::new(
        config.local(server.address()),
        config.coordination,
        calls::resolve(&config.seeds, true),
        applier::StateApplier::new(oss_stock_cluster_state::customs::registry())
            .with_placement(config.placement.clone()),
    );
    follower.set_state_limit(STATE_LIMIT);
    // ALLOC: the seed hosts, at most MAX_SEEDS, once.
    let seeds: Arc<[String]> = config.seeds.clone().into();
    let http_client = Arc::clone(&client);
    let driver = driver::Driver::start(
        follower,
        client,
        seeds,
        (events, inbox),
        Arc::clone(&committed),
    )
    .map_err(|e| format!("the coordination thread: {e}"))?;
    let shared = Arc::clone(&committed);
    let data_plane = data_plane::DataPlane::start(
        config.id.clone(),
        committed,
        (ledger, settled),
        (engine, reporter),
    )
    .map_err(|e| format!("the data plane thread: {e}"))?;
    guard
        .start()
        .map_err(|e| format!("the placement thread: {e}"))?;
    Ok(Running {
        data_plane: Some(data_plane),
        server,
        _signed: signed,
        _bucket: bucket,
        driver,
        committed: shared,
        client: http_client,
        local,
    })
}

/// Opens the bucket of a member serving a storage mode, sets the serverless
/// writers as the data plane's engine, and starts renewing its lease while
/// the member is held: the lease names the stock ephemeral id and the
/// address the transport listens on.
fn open_bucket(
    config: &MemberConfig,
    (data, store): (&Arc<crate::boot::NodeConfig>, Arc<dyn oss_blob::BlobStore>),
    (server, signing): (
        &Server,
        Option<(&data_plane::Signed, &Arc<oss_transport::client::Client>)>,
    ),
    (committed, later): (&Arc<committed::Committed>, &data_plane::Later),
) -> Result<(data_plane::Fence, data_plane::Bucket), String> {
    let advertise = server.address().to_string();
    let bucket = data_plane::Bucket::over(Arc::clone(data), store, (&config.ephemeral, &advertise))
        .map_err(|e| format!("the bucket: {e}"))?;
    let holding = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let gate = shard_actions::cluster_growth::gate(committed);
    let writers = data_plane::Writers::over(&bucket, (Arc::clone(&holding), Some(gate)), signing)
        .map_err(|e| format!("the writers: {e}"))?;
    let mut lease = bucket.lease(writers.releaser(), Arc::clone(&holding));
    if let Some((signed, _)) = signing {
        let committer = writers.ebs().map(|ebs| Arc::clone(&ebs.committer));
        signed.keep(data, (&bucket.registers, &bucket.store), committer)?;
        lease = lease.advertising(Arc::clone(&signed.replica));
    }
    let applied = Arc::clone(committed);
    let applied: data_plane::Applied = Arc::new(move || applied.get());
    data_plane::start_upkeep(
        &bucket,
        writers.budget(),
        (&holding, &applied),
        writers.ebs(),
    );
    let snapshots = &data.snapshots;
    let sources = data_plane::Sources {
        roots: oss_blob::SourceRoots::parse(&snapshots.stock_fs_roots, &snapshots.stock_s3_roots),
        s3: crate::boot::config::snapshots::source_s3(&data.store)
            .map(|s3| (s3, data.base.clone())),
    };
    let restorer = bucket
        .registers
        .snapshot_restorer(Arc::clone(&bucket.store), &data.base);
    let applied = Arc::clone(committed);
    let still_there: data_plane::StillThere = Arc::new(move |uuid: &str| {
        applied.get().is_none_or(|state| {
            state
                .metadata
                .indices
                .iter()
                .any(|(_, index)| index.settings.get("index.uuid") == Some(uuid))
        })
    });
    let heads: Arc<dyn data_plane::DeltaHeads> = Arc::new(data_plane::MemberHeads {
        heads: Arc::clone(&bucket.heads),
        node: bucket.config.node_id.clone(),
        ephemeral: bucket.ephemeral.clone(),
    });
    let applied = Arc::clone(committed);
    let closing = data_plane::Closing::over(writers, Arc::new(move || applied.get()));
    let restoring =
        data_plane::Restoring::new(Arc::new(closing), restorer, sources, (still_there, heads));
    let applied = Arc::clone(committed);
    let applied = Arc::new(move || applied.get());
    let engine = data_plane::reclaiming(Arc::new(restoring), &bucket, &config.id, applied)?;
    later.set(Arc::new(engine));
    let listed = Arc::clone(committed);
    let lease = lease.watching(Box::new(move || {
        listed.get().map_or_else(Vec::new, |state| {
            state
                .nodes
                .nodes
                .iter()
                .map(|(_, n)| n)
                .filter(|n| {
                    n.attributes
                        .iter()
                        .any(|(key, _)| key.starts_with(placement::STORAGE_PREFIX))
                })
                // ALLOC: the members listed, once a tick.
                .map(|n| (n.name.clone(), n.ephemeral_id.clone()))
                .collect()
        })
    }));
    let tick = lease.tick();
    let fence = data_plane::Fence::start(
        config.id.clone(),
        Arc::clone(committed),
        Arc::new(lease),
        tick,
    )
    .map_err(|e| format!("the lease thread: {e}"))?;
    Ok((fence, bucket))
}

impl Profile for Member {
    fn run(&self, settings: &NodeSettings) -> ExitCode {
        let config = match MemberConfig::read(settings) {
            Ok(config) => config,
            Err(why) => {
                oss_obs::error!("stock member refused", why = why.as_str());
                return ExitCode::from(2);
            }
        };
        if let Err(why) = rest::check(settings) {
            oss_obs::error!("stock member refused its http settings", why = why.as_str());
            return ExitCode::from(2);
        }
        let running = match start(&config) {
            Ok(running) => running,
            Err(why) => {
                oss_obs::error!("stock member did not start", why = why.as_str());
                return ExitCode::FAILURE;
            }
        };
        let http = match rest::serve(
            settings,
            running.committed(),
            &config.id,
            Arc::new(rest::OverTransport(running.client())),
            running.records(),
        ) {
            Ok(http) => http,
            // HTTP is an extra on a member: one that cannot listen still
            // follows its cluster, as it did before it served any.
            Err(why) => {
                oss_obs::warn!("stock member serves no http", why = why.as_str());
                None
            }
        };
        if let Some(http) = &http {
            running.serving_http(http.address(), http.max_content_length());
        }
        oss_obs::info!(
            "stock member listening",
            node = config.name.as_str(),
            address = running.address().to_string().as_str(),
            http = http
                .as_ref()
                .map(|h| h.address().to_string())
                .unwrap_or_default()
                .as_str()
        );
        if let Err(why) = wait_for_stop() {
            oss_obs::error!("stock member has no signal handler", why = why.as_str());
            running.stop();
            return ExitCode::FAILURE;
        }
        let (leader, version, uuid) = running.view();
        oss_obs::info!(
            "stock member stopping",
            leader = leader.as_deref().unwrap_or(""),
            applied_version = version.unwrap_or(-1),
            state_uuid = uuid.as_deref().unwrap_or("")
        );
        // The stop is bounded from the signal, as a serverless node's
        // retire is, by the same node setting: closes start until its
        // timeout; the whole stop gets the retire's grace beyond it.
        let timeout = config
            .data
            .as_ref()
            .map_or(DEFAULT_STOP_TIMEOUT_MILLIS, |data| {
                data.retire_timeout_millis
            });
        let started = std::time::Instant::now();
        let by = started
            .checked_add(std::time::Duration::from_millis(timeout))
            .unwrap_or(started);
        let limit =
            std::time::Duration::from_millis(timeout.saturating_add(crate::boot::GRACE_MILLIS));
        let stopped = crate::boot::within(limit, move || {
            // Waiting reads end now, so the HTTP workers can be joined.
            running.begin_stop(by);
            drop(http);
            running.stop();
        });
        if stopped.is_none() {
            oss_obs::error!(
                "stock member stop outlasted its limit; leaving the copies to the lease",
                limit_millis = u64::try_from(limit.as_millis()).unwrap_or(u64::MAX)
            );
            return ExitCode::FAILURE;
        }
        ExitCode::SUCCESS
    }
}

/// How long a member serving no storage mode starts closes after a stop:
/// `serverless.lifecycle.retire_timeout_millis`'s default.
const DEFAULT_STOP_TIMEOUT_MILLIS: u64 = 25_000;

/// Waits for `SIGTERM` or `SIGINT`; without signals, until killed.
///
/// # Errors
///
/// No signal handler could be installed.
#[cfg(unix)]
fn wait_for_stop() -> Result<(), String> {
    use signal_hook::consts::{SIGINT, SIGTERM};
    let mut signals =
        signal_hook::iterator::Signals::new([SIGTERM, SIGINT]).map_err(|e| e.to_string())?;
    let _ = signals.forever().next();
    Ok(())
}

#[cfg(not(unix))]
fn wait_for_stop() -> Result<(), String> {
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
