//! Request-stage policy changes against the real multi-get handler.

use super::super::*;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_format::{NodeLogEpoch, ShardKey};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_rest::{Router, Server, ServerConfig};
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, ShardAdmission,
};
use oss_writer::mapping::Mapping;
use serde_json::{Value, json};

use crate::assemble::{Config, Running, Writer, assemble};
use crate::security_auth::{AuthGuard, Authenticator};
use crate::security_authz::RouteAuthorizer;
use crate::security_route::SecurityService;
use crate::security_state::Clock;
use crate::writer::Routes;

pub(super) const ADMIN: &str = "admin:Adm1n!Password";
pub(super) const USER: &str = "u:Zz9!longEnough";
pub(super) const API: &str = "/_plugins/_security/api";
type Hook = Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>;

struct Lease;
impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), oss_writer::log::Refusal> {
        Ok(())
    }
}
impl ShardAdmission for Lease {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), oss_writer::log::Refusal> {
        Ok(())
    }
}

fn info(name: &str) -> IndexInfo {
    IndexInfo {
        name: name.to_owned(),
        uuid: format!("{name}-uuid"),
        shards: 1,
        layout: None,
        partition_size: 1,
        routing_shards: 1,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::of_settings(b"{}"),
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

struct Names {
    change: Hook,
    retarget: Arc<AtomicBool>,
}
impl Routes for Names {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        match name {
            "docs" | "vault" => Some(info(name)),
            "view" => {
                let chosen = info(if self.retarget.load(Ordering::SeqCst) {
                    "vault"
                } else {
                    "docs"
                });
                let change = self.change.lock().expect("hook").take();
                if let Some(change) = change {
                    change();
                }
                Some(chosen)
            }
            _ => None,
        }
    }
    fn resolve(
        &self,
        name: &str,
        _: oss_writer::bulk::Purpose,
    ) -> Result<Option<IndexInfo>, oss_rest::Exception> {
        if name == "down" {
            return Err(oss_writer::bulk::lookup_unavailable(name, "store down"));
        }
        Ok(self.index(name))
    }
    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }
    fn forward(&self, _: &str, _: &IndexInfo, _: u32, _: &[Planned<'_>]) -> Vec<ItemResult> {
        Vec::new()
    }
}

fn read_reply(mut stream: TcpStream) -> Vec<u8> {
    // ALLOC: fixture replies are capped at 1 MiB before extending the vector.
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream.read(&mut chunk).expect("reply");
        if n == 0 {
            return raw;
        }
        assert!(
            raw.len().checked_add(n).is_some_and(|len| len <= 1 << 20),
            "fixture reply bound"
        );
        raw.extend_from_slice(&chunk[..n]);
    }
}

pub(super) fn request(
    addr: SocketAddr,
    who: Option<&str>,
    path: &str,
    body: &Value,
    tenant: bool,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.set_nodelay(true).expect("nodelay");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let body = body.to_string();
    let auth = who
        .map(|who| {
            let header = who
                .strip_prefix("raw:")
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "Basic {}",
                        match who {
                            ADMIN => "YWRtaW46QWRtMW4hUGFzc3dvcmQ=",
                            USER => "dTpaejkhbG9uZ0Vub3VnaA==",
                            _ => panic!("unknown fixture identity"),
                        }
                    )
                });
            format!("Authorization: {header}\r\n")
        })
        .unwrap_or_default();
    let selected = if tenant {
        "securitytenant: global\r\n"
    } else {
        ""
    };
    write!(stream, "POST {path} HTTP/1.1\r\nHost: local\r\nConnection: close\r\nContent-Type: application/json\r\n{auth}{selected}Content-Length: {}\r\n\r\n{body}", body.len()).expect("write");
    let raw = read_reply(stream);
    let split = raw
        .windows(4)
        .position(|v| v == b"\r\n\r\n")
        .expect("headers");
    let headers = std::str::from_utf8(&raw[..split]).expect("headers utf8");
    let status = headers
        .split_whitespace()
        .nth(1)
        .expect("status")
        .parse()
        .expect("number");
    let mut data = &raw[split.checked_add(4).expect("offset")..];
    let mut body = Vec::new();
    if headers
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        loop {
            let end = data
                .windows(2)
                .position(|v| v == b"\r\n")
                .expect("chunk header");
            let n = usize::from_str_radix(std::str::from_utf8(&data[..end]).expect("hex"), 16)
                .expect("size");
            data = &data[end.checked_add(2).expect("offset")..];
            if n == 0 {
                break;
            }
            body.extend_from_slice(data.get(..n).expect("chunk"));
            data = data
                .get(n.checked_add(2).expect("offset")..)
                .expect("chunk end");
        }
    } else {
        body.extend_from_slice(data);
    }
    let value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
    (status, value)
}

// Management writes use the supported PUT route, on a separate listener so a
// resolution hook never depends on re-entering its own connection worker.
pub(super) fn put(addr: SocketAddr, path: &str, value: &Value) {
    let mut stream = TcpStream::connect(addr).expect("connect management");
    stream.set_nodelay(true).expect("nodelay");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let body = value.to_string();
    let auth = "YWRtaW46QWRtMW4hUGFzc3dvcmQ=";
    write!(stream, "PUT {path} HTTP/1.1\r\nHost: local\r\nConnection: close\r\nContent-Type: application/json\r\nAuthorization: Basic {auth}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).expect("write");
    let reply = String::from_utf8(read_reply(stream)).expect("reply utf8");
    let status: u16 = reply
        .split_whitespace()
        .nth(1)
        .expect("status")
        .parse()
        .expect("number");
    assert!(matches!(status, 200 | 201), "{reply}");
}

pub(super) fn role(names: &[&str], tenant: bool) -> Value {
    let mut role = json!({"index_permissions":[{"index_patterns":names,"allowed_actions":["indices:data/read/mget"]}]});
    if tenant {
        role["tenant_permissions"] =
            json!([{"tenant_patterns":["global_tenant"],"allowed_actions":["kibana_all_read"]}]);
    }
    role
}

pub(super) struct Rig {
    pub(super) budget: MemoryBudget,
    pub(super) data: Running,
    pub(super) management: Server,
    pub(super) secured: Server,
    pub(super) state: Arc<SecurityState>,
    pub(super) store: Arc<Emulator>,
    change: Hook,
    pub(super) retarget: Arc<AtomicBool>,
}

impl Rig {
    pub(super) fn new(names: &[&str], tenant: bool, install: bool) -> Self {
        Self::with_audit(
            names,
            tenant,
            install,
            Audit::for_node(crate::security_setting::AuditSettings::none()).expect("audit"),
        )
    }

    pub(super) fn with_audit(
        names: &[&str],
        tenant: bool,
        install: bool,
        audit: Arc<Audit>,
    ) -> Self {
        let store = Arc::new(Emulator::new(1 << 28, 4));
        let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
        let budget = MemoryBudget::new(
            &BudgetConfig::new(512 << 20)
                .with_pool(Pool::RequestBodies, 64 << 20)
                .expect("bodies")
                .with_pool(Pool::OpenIndexes, 32 << 20)
                .expect("indexes")
                .with_pool(Pool::Transport, 8 << 20)
                .expect("transport")
                .with_pool(Pool::QueryExecution, 64 << 20)
                .expect("queries")
                .with_pool(
                    Pool::Extensions,
                    if cfg!(feature = "extensions") {
                        64 << 20
                    } else {
                        0
                    },
                )
                .expect("extensions"),
        );
        let change = Arc::new(Mutex::new(None));
        let retarget = Arc::new(AtomicBool::new(false));
        let mut config = Config::new("", "mget-rig", [0; 6]);
        config.publish_every = Duration::from_secs(3600);
        let log = NodeLogStore::new(Arc::clone(&blobs), "", "mget-rig").expect("log");
        let writer = Writer {
            committer: Arc::new(NodeLogCommitter::new(
                log,
                7,
                Box::new(Arc::new(Lease)),
                Box::new(Arc::new(Lease)),
                CommitterConfig {
                    window: Duration::ZERO,
                    ..Default::default()
                },
            )),
            routes: Arc::new(Names {
                change: Arc::clone(&change),
                retarget: Arc::clone(&retarget),
            }),
            opener: None,
            names: None,
            incarnation: None,
            buckets: None,
        };
        let node = assemble(&config, Arc::clone(&blobs), &budget, writer).expect("assemble");
        for name in ["docs", "vault"] {
            node.role
                .open_shard(
                    &info(name),
                    0,
                    3,
                    Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"),
                )
                .expect("shard");
        }
        let gets = Arc::new(crate::get_route::GetService::new(Arc::clone(&node.role)));
        let data = node
            .start(
                TcpListener::bind("127.0.0.1:0").expect("listener"),
                ServerConfig::default(),
                &budget,
            )
            .expect("data server");
        put(data.addr(), "/docs/_doc/1", &json!({"n":1}));
        put(data.addr(), "/vault/_doc/1", &json!({"n":999}));
        let clock: Clock = Arc::new(|| 1_800_000_000_000);
        let state = Arc::new(
            SecurityState::new(
                &blobs,
                "",
                1 << 16,
                10_000,
                (
                    "admin".into(),
                    bcrypt::hash("Adm1n!Password", 4).expect("hash"),
                ),
                &budget,
                Arc::clone(&clock),
            )
            .expect("state"),
        );
        let service = Arc::new(
            SecurityService::new(&blobs, "", 1 << 16, 4)
                .expect("service")
                .with_state(Arc::clone(&state)),
        );
        let management_routes = crate::security_route::routes(Router::new(), &service)
            .expect("management")
            .with_guard(Arc::new(AuthGuard(
                Arc::new(Authenticator::new(Arc::clone(&state), Arc::clone(&clock))),
                None,
            )));
        let management = Server::start(
            TcpListener::bind("127.0.0.1:0").expect("listener"),
            ServerConfig::default(),
            management_routes,
            &budget,
        )
        .expect("management server");
        put(
            management.local_addr(),
            &format!("{API}/internalusers/u"),
            &json!({"password":"Zz9!longEnough"}),
        );
        put(
            management.local_addr(),
            &format!("{API}/roles/r"),
            &role(names, tenant),
        );
        put(
            management.local_addr(),
            &format!("{API}/rolesmapping/r"),
            &json!({"users":["u"],"backend_roles":["analyst"]}),
        );
        if install {
            assert!(
                gets.set_mget_authorizer(Arc::new(MultiGetSecurity::new(
                    Arc::clone(&state),
                    audit
                )))
            );
        }
        let tokens: Value =
            serde_json::from_str(include_str!("../../../fixtures/security-jwt/tokens.json"))
                .expect("tokens");
        let settings = crate::security_setting::JwtSettings {
            keys: crate::security_setting::Keys::Fixed(
                crate::security_jwt::Key::secret(tokens["hs_secret"].as_str().expect("secret"))
                    .expect("key"),
            ),
            rules: oss_coordinator::security::Rules {
                roles_key: Some("roles".into()),
                issuer: Some("issuer-a".into()),
                audience: Some("aud-a".into()),
                ..Default::default()
            },
        };
        let wall: crate::security_jwt::WallClock = Arc::new(|| 1_800_000_000);
        let fetch: crate::security_fetch::Fetch = Arc::new(|_| Err("no external provider".into()));
        let auth = Authenticator::new(Arc::clone(&state), clock).with_jwt(
            crate::security_auth::domain(&settings, &fetch, &wall, false),
        );
        let router = crate::get_route::routes(Router::new(), gets)
            .expect("get routes")
            .with_guard(Arc::new(AuthGuard(Arc::new(auth), None)))
            .with_authorizer(Arc::new(RouteAuthorizer::new(Arc::clone(&state))));
        let secured = Server::start(
            TcpListener::bind("127.0.0.1:0").expect("listener"),
            ServerConfig::default(),
            router,
            &budget,
        )
        .expect("secured server");
        state.config().expect("warm policy");
        Self {
            budget,
            data,
            management,
            secured,
            state,
            store,
            change,
            retarget,
        }
    }
    pub(super) fn get(&self, tenant: bool) -> (u16, Value) {
        request(
            self.secured.local_addr(),
            Some(USER),
            "/_mget",
            &json!({"docs":[{"_index":"view","_id":"1"}]}),
            tenant,
        )
    }
    pub(super) fn on_resolution(&self, callback: impl Fn() + Send + Sync + 'static) {
        *self.change.lock().expect("hook") = Some(Box::new(callback));
    }
}
