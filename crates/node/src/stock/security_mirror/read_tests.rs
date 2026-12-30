//! The designated member's read of the security documents; compiled only under `#[cfg(test)]`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use serde_json::json;

use super::super::super::data_plane::{INDEX, routing, test_state};
use oss_stock_cluster_state::routing::IndexRoutingTable;

use super::*;

/// A config index whose primary is on `node`, started or not.
fn state_with_config(node: &str, started: bool) -> ClusterState {
    let mut state = test_state(7, node, &[]);
    let mut index = IndexRoutingTable::clone(state.routing_table.indices.get(INDEX).unwrap());
    index.index.name = CONFIG_INDEX.to_owned();
    index.index.uuid = "sec-uuid".to_owned();
    let at = if started {
        STARTED
    } else {
        oss_stock_cluster_state::routing::shard::state::INITIALIZING
    };
    let mut shard = index.shards.get(&0).unwrap().clone();
    shard.shards = vec![routing(node, true, at, "a1")];
    index.shards.insert(0, shard);
    state
        .routing_table
        .indices
        .insert(CONFIG_INDEX.to_owned(), Arc::new(index));
    state
}

fn doc(kind: &str, seq_no: u64) -> Stored {
    let inner = json!({"_meta": {"type": kind, "config_version": 2}, "e": {"users": ["u"]}});
    let encoded = base64::engine::general_purpose::STANDARD.encode(inner.to_string());
    Stored {
        order: MirrorDocOrder {
            primary_term: 1,
            seq_no,
        },
        source: json!({ kind: encoded }).to_string().into_bytes(),
    }
}

/// Answers each round's documents from a script: the seq_no a type's
/// document has in each read; `None` for a type the index lacks.
struct Script {
    rounds: Mutex<VecDeque<u64>>,
    asked: Mutex<Vec<(String, String, String)>>,
}

impl Script {
    fn new(rounds: &[u64]) -> Self {
        Self {
            rounds: Mutex::new(rounds.iter().copied().collect()),
            asked: Mutex::new(Vec::new()),
        }
    }
}

impl Fetch for Script {
    fn get(&self, primary: &DiscoveryNode, uuid: &str, id: &str) -> Result<Option<Stored>, String> {
        self.asked
            .lock()
            .unwrap()
            .push((primary.id.clone(), uuid.to_owned(), id.to_owned()));
        if id == "allowlist" {
            return Ok(None);
        }
        let mut rounds = self.rounds.lock().unwrap();
        let seq_no = *rounds.front().ok_or("no more rounds")?;
        if id == "nodesdn" {
            rounds.pop_front();
        }
        Ok(Some(doc(id, seq_no)))
    }
}

#[test]
fn two_reads_that_agree_make_the_mirror() {
    let state = state_with_config("m1", true);
    let fetch = Script::new(&[3, 3]);
    let read = read(&state, &fetch).expect("read");
    assert_eq!(read.index_uuid, "sec-uuid");
    assert_eq!(read.cluster_uuid, state.metadata.cluster_uuid);
    assert_eq!(read.state.1, 7);
    assert_eq!(
        read.docs[0],
        Some(MirrorDocOrder {
            primary_term: 1,
            seq_no: 3
        })
    );
    assert_eq!(read.docs[7], None, "the allowlist document is absent");
    let body: Value = serde_json::from_slice(&read.body).unwrap();
    assert_eq!(body["rolesmapping"]["e"], json!({"users": ["u"]}));
    assert!(body.get("allowlist").is_none());
    let asked = fetch.asked.lock().unwrap();
    assert_eq!(asked.len(), 16, "two reads of eight");
    assert!(
        asked
            .iter()
            .all(|(node, uuid, _)| node == "m1" && uuid == "sec-uuid")
    );
}

#[test]
fn reads_go_on_until_two_agree_and_give_up_after_five() {
    let state = state_with_config("m1", true);
    let read_ok = read(&state, &Script::new(&[1, 2, 2])).expect("third agrees");
    assert_eq!(read_ok.docs[0].unwrap().seq_no, 2);
    let never = read(&state, &Script::new(&[1, 2, 3, 4, 5]));
    assert!(matches!(never, Err(NotRead::Failed(m)) if m.contains("5 reads")));
}

#[test]
fn no_started_primary_reads_nothing() {
    assert_eq!(
        read(&state_with_config("m1", false), &Script::new(&[1, 1])),
        Err(NotRead::NoIndex)
    );
    assert_eq!(
        read(&test_state(7, "m1", &[]), &Script::new(&[1, 1])),
        Err(NotRead::NoIndex)
    );
}

struct Bad(Vec<u8>);

impl Fetch for Bad {
    fn get(&self, _: &DiscoveryNode, _: &str, id: &str) -> Result<Option<Stored>, String> {
        if id == "roles" {
            return Ok(Some(Stored {
                order: MirrorDocOrder {
                    primary_term: 1,
                    seq_no: 1,
                },
                source: self.0.clone(),
            }));
        }
        Ok(None)
    }
}

#[test]
fn a_document_that_refuses_or_is_too_large_fails_the_read() {
    let state = state_with_config("m1", true);
    let refused = read(&state, &Bad(b"{}".to_vec()));
    assert!(matches!(refused, Err(NotRead::Failed(m)) if m.starts_with("roles:")));
    let large = read(&state, &Bad(vec![b' '; MAX_DOC_BYTES + 1]));
    assert!(matches!(large, Err(NotRead::Failed(m)) if m.contains("over")));
}

fn stock_doc(kind: &str, entries: serde_json::Value) -> Stored {
    let mut inner = entries;
    inner["_meta"] = json!({"type": kind, "config_version": 2});
    let encoded = base64::engine::general_purpose::STANDARD.encode(inner.to_string());
    Stored {
        order: MirrorDocOrder {
            primary_term: 1,
            seq_no: 1,
        },
        source: json!({ kind: encoded }).to_string().into_bytes(),
    }
}

/// The writer's body, made from documents as the stock plugin stores them
/// (its shipped `config.yml`), is one a route node evaluates.
#[cfg(feature = "coordinator")]
#[test]
fn a_body_from_the_shipped_config_is_one_a_route_node_evaluates() {
    use crate::security_state::mirror::{Local, translate};
    use oss_coordinator::security::Who;
    let off = |order: u32, kind: &str| {
        json!({"http_enabled": false, "transport_enabled": false, "order": order,
               "http_authenticator": {"type": kind, "challenge": false, "config": {"user_header": "x-proxy-user"}},
               "authentication_backend": {"type": "noop"}})
    };
    let config = json!({"config": {"dynamic": {
        "http": {"anonymous_auth_enabled": false, "xff": {"enabled": false}},
        "authc": {
            "basic_internal_auth_domain": {"description": "basic", "http_enabled": true, "transport_enabled": true, "order": 4,
                "http_authenticator": {"type": "basic", "challenge": true}, "authentication_backend": {"type": "intern"}},
            "proxy_auth_domain": off(3, "proxy"),
            "jwt_auth_domain": off(0, "jwt"),
            "clientcert_auth_domain": off(2, "clientcert"),
            "ldap": {"http_enabled": false, "transport_enabled": false, "order": 5,
                "http_authenticator": {"type": "basic", "challenge": false},
                "authentication_backend": {"type": "ldap", "config": {"hosts": ["localhost:8389"]}}}
        },
        "authz": {"roles_from_myldap": {"http_enabled": false, "transport_enabled": false,
            "authorization_backend": {"type": "ldap", "config": {}}}}
    }}});
    let docs = [
        Some(stock_doc("config", config)),
        Some(stock_doc(
            "internalusers",
            json!({"ann": {"hash": "$2y$12$abc", "backend_roles": ["dev"], "reserved": false}}),
        )),
        Some(stock_doc(
            "roles",
            json!({
                "reader": {"index_permissions": [{"index_patterns": ["logs-*"], "allowed_actions": ["read"]}]},
                "secret": {"index_permissions": [{"index_patterns": ["*"], "allowed_actions": ["read"], "dls": "{\"term\":{\"a\":1}}"}]}
            }),
        )),
        Some(stock_doc(
            "rolesmapping",
            json!({
                "reader": {"backend_roles": ["dev"], "hosts": ["*"]},
                "secret": {"users": ["bob"]}
            }),
        )),
        None,
        None,
        None,
        None,
    ];
    let read = finish(&state_with_config("n1", true), "sec-uuid", docs).unwrap();
    let body: serde_json::Value = serde_json::from_slice(&read.body).unwrap();
    let local = Local {
        admin: ("admin", "$2y$12$x"),
        admin_roles: None,
    };
    let config = translate(&body, &local).unwrap();
    assert_eq!(
        config.roles_of(Who::stored("ann")),
        vec!["reader".to_owned()]
    );
    assert!(config.roles_of(Who::stored("bob")).is_empty());
    assert!(
        config
            .stored()
            .allows(oss_coordinator::security::DomainKind::Basic, Some("ann"))
    );
    assert!(
        !config
            .stored()
            .allows(oss_coordinator::security::DomainKind::Jwt, Some("ann"))
    );
}
