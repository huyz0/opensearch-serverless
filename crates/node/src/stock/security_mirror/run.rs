//! The designated member's mirror loop: one pass on the security plugin's
//! reload broadcast and one every [`HEARTBEAT_SECONDS`], each a read of the
//! stock cluster over transport and, when it is newer or the same, a publish
//! (ADR 0218, section 10). The designate is the lowest node id among the
//! members announcing [`MIRROR_ATTRIBUTE`], so a member of an older build is
//! never designated. A stock cluster with no config index makes no request.

use std::net::SocketAddr;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use oss_format::MirrorDocOrder;
use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::get::{GetRequest, GetResult, SingleShardHeader};
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::client::{Call, Client, PeerId};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::{Input, Output, TaskId};

use super::publish::{HEARTBEAT_SECONDS, Published, Publisher};
use super::read::{CONFIG_INDEX, Fetch, MAX_DOC_BYTES, NotRead, Stored, read};

/// The node attribute a member able to write the mirror announces.
pub(crate) const MIRROR_ATTRIBUTE: &str = "oss_security_mirror";
/// The thread-context header under which the security plugin answers reads
/// of its config index.
const CONF_REQUEST: &str = "_opendistro_security_conf_request";
/// How long one document read may take.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Wakes the mirror loop, once it runs; a nudge while a pass is waiting
/// already is dropped.
#[derive(Default)]
pub(crate) struct Nudge(OnceLock<SyncSender<()>>);

impl Nudge {
    /// Asks for a pass now.
    pub(crate) fn nudge(&self) {
        if let Some(wake) = self.0.get() {
            // Full means a pass is due already.
            let _ = wake.try_send(());
        }
    }
}

/// Whether member `local` writes the mirror from `state`.
pub(crate) fn designated(state: &ClusterState, local: &str) -> bool {
    state
        .nodes
        .nodes
        .iter()
        .map(|(_, n)| n)
        .filter(|n| {
            n.attributes
                .iter()
                .any(|(key, value)| key == MIRROR_ATTRIBUTE && value == "true")
        })
        .map(|n| n.id.as_str())
        .min()
        == Some(local)
}

/// One member's mirror writer.
pub(crate) struct Mirror {
    /// This member's node id.
    pub(crate) local: String,
    /// The state the member last applied.
    pub(crate) applied: Arc<dyn Fn() -> Option<Arc<ClusterState>> + Send + Sync>,
    /// Reads documents from the stock cluster.
    pub(crate) fetch: Box<dyn Fetch>,
    /// Publishes under the stock base.
    pub(crate) publisher: Publisher,
}

impl Mirror {
    /// One pass: nothing unless designated and the state holds the config
    /// index.
    pub(crate) fn pass(&self, nonce: &str) -> Option<Result<Published, String>> {
        let state = (self.applied)()?;
        if !designated(&state, &self.local) {
            return None;
        }
        let began = now_millis();
        match read(&state, self.fetch.as_ref()) {
            Err(NotRead::NoIndex) => None,
            Err(NotRead::Failed(why)) => Some(Err(why)),
            Ok(read) => Some(self.publisher.publish(&read, began, now_millis(), nonce)),
        }
    }

    /// Runs passes on its own thread until the process ends, woken by
    /// `nudge` and every heartbeat.
    ///
    /// # Errors
    ///
    /// The thread could not start.
    pub(crate) fn start(self, nudge: &Nudge) -> Result<(), String> {
        let (wake, woken) = sync_channel(1);
        if nudge.0.set(wake).is_err() {
            return Err("the security mirror is started already".to_owned());
        }
        std::thread::Builder::new()
            .name("stock-security-mirror".to_owned())
            .spawn(move || self.run(&woken))
            .map(|_| ())
            .map_err(|e| format!("the security mirror thread: {e}"))
    }

    fn run(&self, woken: &Receiver<()>) {
        let every = Duration::from_secs(u64::from(HEARTBEAT_SECONDS));
        let mut passes = 0u64;
        let mut next = Instant::now();
        loop {
            match woken.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            next = Instant::now()
                .checked_add(every)
                .unwrap_or_else(Instant::now);
            passes = passes.wrapping_add(1);
            // ALLOC: one short nonce a pass.
            let nonce = format!("{:x}.{:x}.{passes:x}", std::process::id(), now_millis());
            let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.pass(&nonce)));
            let Ok(pass) = pass else {
                oss_obs::warn!("a security mirror pass panicked");
                continue;
            };
            match pass {
                None | Some(Ok(Published::Heartbeat)) => {}
                Some(Ok(outcome)) => oss_obs::info!(
                    "the security mirror pass ended",
                    outcome = format!("{outcome:?}").as_str()
                ),
                Some(Err(why)) => oss_obs::warn!(
                    "the security mirror was not published",
                    reason = why.as_str()
                ),
            }
        }
    }
}

/// Milliseconds since the epoch on this member's clock.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Reads documents over the member's transport client, as the security
/// plugin lets a node of its cluster read its config index.
pub(crate) struct OverTransport(pub(crate) Arc<Client>);

impl Fetch for OverTransport {
    fn get(&self, primary: &DiscoveryNode, uuid: &str, id: &str) -> Result<Option<Stored>, String> {
        let port =
            u16::try_from(primary.address.port).map_err(|_| "a port out of range".to_owned())?;
        let peer = PeerId {
            address: SocketAddr::new(primary.address.ip, port),
            // ALLOC: one ephemeral id a read.
            ephemeral_id: Some(primary.ephemeral_id.clone()),
            zone: None,
        };
        let request = GetRequest {
            header: SingleShardHeader {
                parent: TaskId::EMPTY,
                shard: Some(ShardId {
                    // ALLOC: the index name and uuid, a read.
                    index: Index {
                        name: CONFIG_INDEX.to_owned(),
                        uuid: uuid.to_owned(),
                    },
                    id: 0,
                }),
                index: Some(CONFIG_INDEX.to_owned()),
            },
            // ALLOC: the document id, a read.
            id: id.to_owned(),
            routing: None,
            preference: Some("_local".to_owned()),
            refresh: false,
            stored_fields: None,
            realtime: true,
            version_type: 0,
            version: -3,
            fetch_source: None,
        };
        // ALLOC: one small request a read.
        let mut body = Vec::new();
        request
            .write(&mut Output::new(&mut body, 1 << 12))
            .map_err(|e| e.to_string())?;
        let headers = [(CONF_REQUEST.to_owned(), "true".to_owned())];
        let call = Call {
            action: "indices:data/read/get[s]",
            headers: &headers,
            compress: false,
            deadline: Instant::now()
                .checked_add(READ_TIMEOUT)
                .unwrap_or_else(Instant::now),
        };
        let answer = self
            .0
            .call(&peer, call, |out| out.bytes(&body))
            .map_err(|e| format!("reading {id}: {e:?}"))?;
        if answer.message().len() > MAX_DOC_BYTES.saturating_add(1 << 12) {
            return Err(format!("the {id} document is over {MAX_DOC_BYTES} bytes"));
        }
        let result =
            GetResult::read(&mut Input::new(answer.message())).map_err(|e| e.to_string())?;
        let Some(found) = result.found else {
            return Ok(None);
        };
        Ok(Some(Stored {
            order: MirrorDocOrder {
                primary_term: u64::try_from(result.primary_term)
                    .map_err(|_| "a negative primary term")?,
                seq_no: u64::try_from(result.seq_no).map_err(|_| "a negative sequence number")?,
            },
            source: found.source,
        }))
    }
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
