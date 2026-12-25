//! A node that joins a stock OpenSearch cluster as a member that holds no
//! data (spec `docs/specs/stock-member`).
//!
//! It binds the transport with the coordination actions as plain stock
//! actions, runs the Zen2 follower of `oss-stock-coordination` on one
//! thread, and applies each published state with `oss-stock-cluster-state`.
//! It starts nothing a serverless node runs: no bucket, no lease, no
//! object-store request.

mod applier;
mod config;
mod driver;
mod errors;
mod handlers;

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
/// Requests the follower's thread may have waiting.
const INBOX: usize = 1024;
/// Members of the stock cluster the server is sized for.
const MAX_MEMBERS: usize = 256;

/// The stock member profile.
pub(crate) struct Member;

/// A running member.
pub(crate) struct Running {
    server: Server,
    driver: driver::Driver,
}

impl Running {
    /// The transport address the member listens on.
    pub(crate) fn address(&self) -> std::net::SocketAddr {
        self.server.address()
    }

    /// The manager followed and the last version applied.
    pub(crate) fn view(&self) -> (Option<String>, Option<i64>) {
        let view = self.driver.view();
        let view = view
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            view.leader.as_ref().map(|l| l.name.clone()),
            view.applied_version,
        )
    }

    /// Stops the follower, then the transport: a Java manager sees the
    /// connection drop and removes the node.
    pub(crate) fn stop(self) {
        self.driver.stop();
        drop(self.server);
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
    let handlers = handlers::handlers(&events);
    // The node's address is known once bound: bind first, then describe.
    let mut server_config =
        ServerConfig::new(config.local(config.bind), &config.cluster, MAX_MEMBERS);
    server_config.max_frame_bytes = TRANSPORT_BYTES / 2;
    let server = Server::bind(config.bind, server_config, budget.clone(), handlers)
        .map_err(|e| format!("transport bind {}: {e}", config.bind))?;
    let local = config.local(server.address());
    let client = Arc::new(Client::new(ClientConfig::default(), budget));
    let mut follower = Follower::new(
        local,
        config.coordination,
        driver::resolve(&config.seeds),
        applier::StateApplier::new(oss_stock_cluster_state::customs::registry()),
    );
    follower.set_state_limit(STATE_LIMIT);
    let driver = driver::Driver::start(follower, client, (events, inbox))
        .map_err(|e| format!("the coordination thread: {e}"))?;
    Ok(Running { server, driver })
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
        let running = match start(&config) {
            Ok(running) => running,
            Err(why) => {
                oss_obs::error!("stock member did not start", why = why.as_str());
                return ExitCode::FAILURE;
            }
        };
        oss_obs::info!(
            "stock member listening",
            node = config.name.as_str(),
            address = running.address().to_string().as_str()
        );
        wait_for_stop();
        let (leader, version) = running.view();
        oss_obs::info!(
            "stock member stopping",
            leader = leader.as_deref().unwrap_or(""),
            applied_version = version.unwrap_or(-1)
        );
        running.stop();
        ExitCode::SUCCESS
    }
}

/// Waits for `SIGTERM` or `SIGINT`; without signals, until killed.
#[cfg(unix)]
fn wait_for_stop() {
    use signal_hook::consts::{SIGINT, SIGTERM};
    match signal_hook::iterator::Signals::new([SIGTERM, SIGINT]) {
        Ok(mut signals) => {
            let _ = signals.forever().next();
        }
        Err(e) => {
            oss_obs::error!("no signal handler", why = e.to_string().as_str());
        }
    }
}

#[cfg(not(unix))]
fn wait_for_stop() {
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
