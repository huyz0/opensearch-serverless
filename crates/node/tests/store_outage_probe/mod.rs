//! The probe of docs/specs/zone-loss-takeover Z32: a signed copy
//! confirmation each holder refuses before any copy, which tells whether it
//! holds its own lease good.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_cluster::lease::SystemClock;
use oss_cluster::transport_secret::TransportSecretStore;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::boot::Node;
use oss_transport::actions::copy_confirm::{
    COPY_CONFIRM_ACTION, CopyConfirmRequest, CopyConfirmResponse, Refusal,
};
use oss_transport::auth::{AuthConfig, Authenticator, MAC_HEADER, SecretSource, Secrets, identity};
use oss_transport::client::{Call, Client, ClientConfig, PeerId};
use oss_transport::stream::{Input, Output, TaskId};

/// A term no writer reaches, for a base no holder keeps.
const NO_TERM: u64 = 1 << 62;

/// The transport secret read once.
struct Fixed(Arc<Secrets>);

impl SecretSource for Fixed {
    fn secrets(&self) -> Option<Arc<Secrets>> {
        Some(Arc::clone(&self.0))
    }

    fn refresh(&self) {}
}

/// Now, in epoch milliseconds.
pub fn now_millis() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after the epoch")
            .as_millis(),
    )
    .expect("fits")
}

/// What a holder answered the probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Refused `stale` or `need_whole`: it holds its own lease good.
    Good,
    /// Refused `not_valid`: its self-fence stopped it.
    Fenced,
    /// Anything else, a failed call included.
    Other,
}

/// The first answers other than `stale`, `need_whole` and `not_valid`,
/// eight at most, for the printout.
pub static OTHERS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn note_other(node: &Node, what: String) {
    let mut seen = OTHERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let what = format!("{}: {what}", node.transport_identity());
    if seen.len() < 8 && !seen.contains(&what) {
        seen.push(what);
    }
}

/// Signed copy-confirmation asks to the holders.
pub struct Prober {
    client: Client,
    auth: Authenticator,
    uuid: String,
}

impl Prober {
    /// A prober reading the transport secret from the store, as a node does.
    pub fn new(store: (String, &str, &str, &str, &str), uuid: String) -> Self {
        let (endpoint, bucket, region, access, secret) = store;
        let store = oss_blob::S3Store::new(oss_blob::S3Config::new(
            &endpoint,
            bucket,
            region,
            oss_blob::Credentials::new(access, secret),
        ))
        .expect("a store");
        let secrets = TransportSecretStore::new(Arc::new(store), "", Arc::new(SystemClock))
            .expect("register")
            .read()
            .expect("secrets");
        let auth = Authenticator::new(
            AuthConfig {
                identity: identity("prober", "e1"),
                window_millis: 60_000,
                replay_capacity: 65_536,
            },
            Arc::new(Fixed(Arc::new(secrets))),
            Arc::new(now_millis),
        );
        let budget = MemoryBudget::new(
            &BudgetConfig::new(16 << 20)
                .with_pool(Pool::Transport, 16 << 20)
                .expect("fits"),
        );
        Self {
            client: Client::new(ClientConfig::default(), budget),
            auth,
            uuid,
        }
    }

    /// Asks `node` to confirm generation 0 of shard 0 over a base no
    /// writer's term reaches, and with no index name: refused before any
    /// copy, `stale` while it keeps a later set, `need_whole` otherwise,
    /// adding no pin, record line or name. It counts among the holder's
    /// answers in its stats.
    pub fn ask(&self, node: &Node) -> Answer {
        let request = CopyConfirmRequest {
            parent: TaskId::EMPTY,
            index_uuid: self.uuid.clone(),
            index_name: None,
            shard: 0,
            term: 1,
            generation: 0,
            base: Some((NO_TERM, 0)),
            files: Vec::new(),
            release: false,
            deadline_millis: Some(1_000),
            bulk: false,
            sources: Vec::new(),
            claim: false,
        };
        let mut message = Vec::new();
        request
            .write(&mut Output::new(&mut message, 1 << 20))
            .expect("fits");
        let Some(mac) = self.auth.sign(
            COPY_CONFIRM_ACTION,
            &message,
            &node.transport_identity(),
            &[],
        ) else {
            note_other(node, "no secret to sign with".to_owned());
            return Answer::Other;
        };
        let headers = [(MAC_HEADER.to_owned(), mac)];
        let peer = PeerId {
            address: node.transport_addr(),
            ephemeral_id: Some(node.ephemeral_id().to_owned()),
            zone: None,
        };
        let call = Call {
            action: COPY_CONFIRM_ACTION,
            headers: &headers,
            compress: false,
            deadline: Instant::now() + Duration::from_secs(2),
        };
        let answer = match self.client.call(&peer, call, |out| out.bytes(&message)) {
            Ok(answer) => answer,
            Err(e) => {
                note_other(node, format!("{e:?}"));
                return Answer::Other;
            }
        };
        match CopyConfirmResponse::read(&mut Input::new(answer.message())) {
            Ok(CopyConfirmResponse::Refused(Refusal::Stale | Refusal::NeedWhole)) => Answer::Good,
            Ok(CopyConfirmResponse::Refused(Refusal::NotValid)) => Answer::Fenced,
            other => {
                note_other(node, format!("{other:?}"));
                Answer::Other
            }
        }
    }
}
