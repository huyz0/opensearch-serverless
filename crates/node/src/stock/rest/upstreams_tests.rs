use std::net::{IpAddr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_stock_wire::generic::GenericValue;
use oss_stock_wire::nodes::{Build, HttpInfo, PeerInfo, PluginInfo, PluginsAndModules};
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::version::WireVersion;

use super::super::super::committed::Committed;
use super::super::health::compute::tests::recorded;
use super::{AskInfo, Known, SECURITY_PLUGIN, Said, Upstreams, known, watch};

fn plugin(name: &str) -> PluginInfo {
    PluginInfo {
        name: name.to_owned(),
        description: String::new(),
        version: "3.10.0.0".to_owned(),
        opensearch_versions: GenericValue::List(vec![GenericValue::SemverRange("3.10.0".into())]),
        java_version: "21".to_owned(),
        classname: "x".to_owned(),
        folder: name.to_owned(),
        extended: Vec::new(),
        native_controller: false,
        optional_extended: Vec::new(),
    }
}

fn info(node: &DiscoveryNode, http: Option<(IpAddr, i32, i64)>, plugins: &[&str]) -> PeerInfo {
    PeerInfo {
        node: node.clone(),
        version: WireVersion::SHELL,
        build: Build {
            distribution: "opensearch".to_owned(),
            kind: "tar".to_owned(),
            hash: String::new(),
            date: String::new(),
            snapshot: false,
            version: "3.10.0".to_owned(),
        },
        http: http.map(|(ip, port, max)| {
            let address = TransportAddress {
                ip,
                host: ip.to_string(),
                port,
            };
            HttpInfo {
                bound: vec![address.clone()],
                publish: address,
                max_content_length: max,
            }
        }),
        plugins: Some(PluginsAndModules {
            plugins: plugins.iter().map(|p| plugin(p)).collect(),
            modules: vec![plugin(SECURITY_PLUGIN)],
        }),
    }
}

/// Answers by node name; a name it has no answer for fails. Counts asks;
/// while `held`, an ask waits.
#[derive(Default)]
struct Scripted {
    answers: Mutex<Vec<(String, PeerInfo)>>,
    asked: AtomicUsize,
    held: AtomicBool,
}

impl AskInfo for Scripted {
    fn ask(&self, node: &DiscoveryNode, give_up: &dyn Fn() -> bool) -> Result<PeerInfo, String> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        while self.held.load(Ordering::SeqCst) && !give_up() {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.answers
            .lock()
            .expect("answers")
            .iter()
            .find(|(name, _)| *name == node.name)
            .map(|(_, info)| info.clone())
            .ok_or_else(|| "no answer".to_owned())
    }
}

fn nodes() -> Vec<DiscoveryNode> {
    recorded(16)
        .nodes
        .nodes
        .iter()
        .map(|(_, n)| n.clone())
        .collect()
}

const LOCAL: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

#[test]
fn the_java_nodes_say_where_they_serve_http() {
    let nodes = nodes();
    assert!(nodes.len() >= 3, "{}", nodes.len());
    // The second as if the member reached its nodes over HTTPS.
    let said = [
        Some(Said::of(
            &info(&nodes[0], Some((LOCAL, 19200, 100 << 20)), &[]),
            false,
        )),
        Some(Said::of(
            &info(
                &nodes[1],
                Some((IpAddr::V6(Ipv6Addr::LOCALHOST), 19201, 10 << 20)),
                &[],
            ),
            true,
        )),
        // A node without HTTP.
        Some(Said::of(&info(&nodes[2], None, &[]), false)),
    ];
    assert_eq!(
        known(said.iter().map(Option::as_ref), false),
        Known {
            bases: vec![
                "http://127.0.0.1:19200".to_owned(),
                "https://[::1]:19201".to_owned()
            ],
            max_body: 10 << 20,
            // The security plugin as a module does not count.
            security: false,
            checked: true,
            by_node: [
                (nodes[0].id.clone(), "http://127.0.0.1:19200".to_owned()),
                (nodes[1].id.clone(), "https://[::1]:19201".to_owned()),
            ]
            .into(),
        }
    );
}

#[test]
fn a_rust_node_is_never_an_upstream() {
    let mut rust = info(&nodes()[0], Some((LOCAL, 19210, 100)), &[]);
    rust.build.hash = format!("{}0.1.0", crate::read_forward::BUILD_PREFIX);
    let said = Said::of(&rust, false);
    let known = known(std::iter::once(Some(&said)), false);
    assert!(known.bases.is_empty(), "{known:?}");
}

#[test]
fn a_node_that_has_not_answered_leaves_the_security_plugin_unknown() {
    let nodes = nodes();
    let answered = Said::of(&info(&nodes[0], Some((LOCAL, 19200, 0)), &[]), false);
    let known_now = known([Some(&answered), None].into_iter(), false);
    assert!(!known_now.security);
    assert!(
        !known_now.checked,
        "absence is not known while a node is silent"
    );
    assert_eq!(known_now.max_body, 0, "a zero bound is not taken");
    // Once seen, the plugin stays: nodes that stop answering never unset it.
    assert!(known([None].into_iter(), true).security);
    let secured = Said::of(
        &info(&nodes[1], None, &["opensearch-knn", SECURITY_PLUGIN]),
        false,
    );
    let known_now = known([Some(&answered), Some(&secured)].into_iter(), false);
    assert!(known_now.security && known_now.checked);
}

fn wait_for(upstreams: &Upstreams, want: impl Fn(&Known) -> bool) -> Arc<Known> {
    let until = super::super::deadline(Duration::from_secs(30));
    loop {
        if let Some(known) = upstreams.known().filter(|k| want(k)) {
            return known;
        }
        assert!(Instant::now() < until, "{:?}", upstreams.known());
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_until(done: impl Fn() -> bool) {
    let until = super::super::deadline(Duration::from_secs(30));
    while !done() {
        assert!(Instant::now() < until, "never happened");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn watching(
    me: &str,
    ask: &Arc<Scripted>,
) -> (Arc<Committed>, Arc<Upstreams>, std::thread::JoinHandle<()>) {
    let committed = Arc::new(Committed::default());
    let upstreams = Arc::new(Upstreams::default());
    let handle = watch(
        Arc::clone(&committed),
        me.to_owned(),
        Arc::clone(ask) as Arc<dyn AskInfo>,
        Arc::clone(&upstreams),
    )
    .expect("watcher");
    (committed, upstreams, handle)
}

#[test]
fn a_node_that_joins_leaves_what_is_known_unchecked_until_it_answers() {
    let state = recorded(16);
    let nodes = nodes();
    let me = nodes[2].id.clone();
    let others = nodes.len().saturating_sub(1);
    let mut without = state.clone();
    without.nodes.nodes.remove(&nodes[0].id);
    let ask = Arc::new(Scripted::default());
    *ask.answers.lock().expect("answers") = nodes
        .iter()
        .map(|n| (n.name.clone(), info(n, Some((LOCAL, 19200, 100)), &[])))
        .collect();
    let (committed, upstreams, handle) = watching(&me, &ask);

    // The first nodes are asked at once: all are asked while every ask waits.
    ask.held.store(true, Ordering::SeqCst);
    super::super::view::publish(&committed, without);
    wait_until(|| ask.asked.load(Ordering::SeqCst) == others.saturating_sub(1));
    ask.held.store(false, Ordering::SeqCst);
    let known = wait_for(&upstreams, |k| k.checked);
    assert_eq!(known.bases.len(), others.saturating_sub(1));

    // A node joins: while its ask waits, local reads are no longer checked.
    ask.held.store(true, Ordering::SeqCst);
    super::super::view::publish(&committed, state);
    let known = wait_for(&upstreams, |k| !k.checked);
    assert_eq!(known.bases.len(), others.saturating_sub(1));
    ask.held.store(false, Ordering::SeqCst);
    let known = wait_for(&upstreams, |k| k.checked);
    assert_eq!(known.bases.len(), others);

    committed.close();
    handle.join().expect("watcher ends when the slot closes");
}

#[test]
fn a_member_alone_knows_there_is_nothing_to_ask() {
    let mut state = recorded(16);
    let nodes = nodes();
    let me = nodes[2].id.clone();
    for node in nodes.iter().filter(|n| n.id != me) {
        state.nodes.nodes.remove(&node.id);
    }
    let ask = Arc::new(Scripted::default());
    let (committed, upstreams, handle) = watching(&me, &ask);
    super::super::view::publish(&committed, state);
    let known = wait_for(&upstreams, |_| true);
    assert!(known.checked && known.bases.is_empty());
    assert_eq!(ask.asked.load(Ordering::SeqCst), 0);
    committed.close();
    handle.join().expect("watcher ends when the slot closes");
}

#[test]
fn the_watcher_asks_each_node_once_and_again_only_one_that_did_not_answer() {
    let state = recorded(16);
    let nodes = nodes();
    let me = nodes[2].id.clone();
    let others = nodes.len().saturating_sub(1);
    let ask = Arc::new(Scripted::default());
    // Every other node answers but one.
    *ask.answers.lock().expect("answers") = nodes
        .iter()
        .skip(1)
        .map(|n| (n.name.clone(), info(n, Some((LOCAL, 19200, 100)), &[])))
        .collect();
    let committed = Arc::new(Committed::default());
    let upstreams = Arc::new(Upstreams::default());
    let handle = watch(
        Arc::clone(&committed),
        me,
        Arc::clone(&ask) as Arc<dyn AskInfo>,
        Arc::clone(&upstreams),
    )
    .expect("watcher");
    assert!(upstreams.known().is_none());
    super::super::view::publish(&committed, state.clone());
    wait_until(|| ask.asked.load(Ordering::SeqCst) == others);
    let first = wait_for(&upstreams, |k| k.bases.len() == others.saturating_sub(1));
    assert!(!first.checked);

    // New states with the same nodes ask nothing before the retry is due.
    for _ in 0..20 {
        committed.following(None);
        committed.following(state.nodes.cluster_manager.clone());
    }
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(ask.asked.load(Ordering::SeqCst), others);

    // The silent node answers; only it is asked again.
    *ask.answers.lock().expect("answers") = nodes
        .iter()
        .map(|n| (n.name.clone(), info(n, Some((LOCAL, 19200, 100)), &[])))
        .collect();
    let known = wait_for(&upstreams, |k| k.checked);
    assert_eq!(known.bases.len(), others);
    assert_eq!(ask.asked.load(Ordering::SeqCst), others.saturating_add(1));

    committed.close();
    handle.join().expect("watcher ends when the slot closes");
}
