use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_stock_cluster_state::{ClusterState, CustomRegistry, SettingValue, WireCtx};
use oss_stock_wire::index_settings::{UpdateSettingsRequest, actions};
use oss_stock_wire::shard::{Index, ShardId};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::Input;
use oss_transport::version::WireVersion;

use super::super::super::committed::Committed;
use super::super::super::data_plane::{Assigned, Reporter};
use super::super::super::data_plane::{Engine, NoBucket};
use super::super::super::shard_actions::Copy;
use super::super::Placement;
use super::{ASK_AGAIN, Asked, Guard, Guarded, STOCK_COPY, WAIT_EXCLUDED};

const EXCLUDE_HYBRID: &str = "index.routing.allocation.exclude.oss_storage_hybrid";

/// A recorded 3.10.0 state of the three-node set.
#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
fn recorded() -> ClusterState {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../stock-cluster-state/tests/fixtures/3.10.0/three-nodes/state-20.bin");
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let customs: CustomRegistry = oss_stock_cluster_state::customs::registry();
    ClusterState::from_bytes(&bytes, &WireCtx::new(WireVersion::SHELL, &customs).unwrap()).unwrap()
}

/// The recorded state with `settings` on its first index; its name and UUID.
fn with_first_index(settings: &[(&str, &str)]) -> (ClusterState, String, String) {
    let mut state = recorded();
    let name = state.metadata.indices.keys().next().unwrap().clone();
    let mut index = state.metadata.indices.get(&name).unwrap().clone();
    for (key, value) in settings {
        index
            .settings
            .0
            .insert((*key).to_owned(), SettingValue::String((*value).to_owned()));
    }
    let uuid = index.settings.get("index.uuid").unwrap().to_owned();
    state.metadata.indices.insert(name.clone(), index);
    (state, name, uuid)
}

/// Records each send, refusing while told to.
#[derive(Default)]
struct Manager {
    refuse: Mutex<Option<String>>,
    sent: Mutex<Vec<(String, &'static str, Vec<u8>)>>,
}

impl Reporter for Manager {
    fn send(
        &self,
        to: &DiscoveryNode,
        action: &'static str,
        body: &[u8],
        _: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        if let Some(why) = self.refuse.lock().unwrap().clone() {
            return Err(why);
        }
        self.sent
            .lock()
            .unwrap()
            .push((to.id.clone(), action, body.to_vec()));
        Ok(())
    }
}

fn guard(manager: &Arc<Manager>) -> (Arc<Guard>, Arc<Committed>) {
    let committed = Arc::new(Committed::default());
    let placement = Placement::parse("hybrid", "").unwrap();
    let reporter: Arc<dyn Reporter> = Arc::clone(manager) as Arc<dyn Reporter>;
    (
        Guard::new(placement, Arc::clone(&committed), reporter),
        committed,
    )
}

fn assigned(name: &str, uuid: &str) -> Assigned {
    Assigned {
        shard: ShardId {
            index: Index {
                name: name.to_owned(),
                uuid: uuid.to_owned(),
            },
            id: 0,
        },
        copy: Copy {
            allocation_id: "a1".to_owned(),
            primary: false,
            primary_term: 1,
        },
        initializing: true,
        relocation_target: false,
        recovery: "peer recovery",
    }
}

#[test]
fn an_unguarded_index_is_asked_for_once_then_again_after_a_while() {
    let manager = Arc::new(Manager::default());
    let (guard, _) = guard(&manager);
    let (state, name, _) = with_first_index(&[("index.auto_expand_replicas", "0-all")]);
    let now = Instant::now();
    guard.ask(&state, now);
    let sent = std::mem::take(&mut *manager.sent.lock().unwrap());
    assert_eq!(sent.len(), 1);
    let (to, action, body) = &sent[0];
    assert_eq!(
        Some(to),
        state.nodes.cluster_manager.as_ref(),
        "to the manager"
    );
    assert_eq!(*action, actions::UPDATE);
    let request = UpdateSettingsRequest::read(&mut Input::new(body)).unwrap();
    assert_eq!(request.indices, [name]);
    assert_eq!(
        request.settings,
        [(EXCLUDE_HYBRID.to_owned(), "true".to_owned())]
    );
    assert!(
        !request.preserve_existing,
        "an exclude set to false is overwritten"
    );
    guard.ask(&state, now + Duration::from_secs(1));
    assert!(manager.sent.lock().unwrap().is_empty(), "not again at once");
    guard.ask(&state, now + ASK_AGAIN);
    assert_eq!(manager.sent.lock().unwrap().len(), 1, "again once due");
}

#[test]
fn guarded_marked_and_bounded_indices_are_not_asked_for() {
    let manager = Arc::new(Manager::default());
    let (guard, _) = guard(&manager);
    for settings in [
        &[
            ("index.auto_expand_replicas", "0-all"),
            (EXCLUDE_HYBRID, "true"),
        ][..],
        &[
            ("index.auto_expand_replicas", "0-all"),
            (
                "index.routing.allocation.require.oss_storage_hybrid",
                "true",
            ),
        ],
        &[("index.auto_expand_replicas", "0-1")],
    ] {
        guard.ask(&with_first_index(settings).0, Instant::now());
    }
    assert!(manager.sent.lock().unwrap().is_empty());
}

#[test]
fn a_member_serving_no_mode_asks_nothing() {
    let manager = Arc::new(Manager::default());
    let committed = Arc::new(Committed::default());
    let reporter: Arc<dyn Reporter> = Arc::clone(&manager) as Arc<dyn Reporter>;
    let guard = Guard::new(Placement::default(), committed, reporter);
    guard.ask(
        &with_first_index(&[("index.auto_expand_replicas", "0-all")]).0,
        Instant::now(),
    );
    assert!(manager.sent.lock().unwrap().is_empty());
}

#[test]
fn a_copy_of_a_marked_index_opens() {
    let manager = Arc::new(Manager::default());
    let (guard, _) = guard(&manager);
    let (state, name, uuid) = with_first_index(&[
        ("index.auto_expand_replicas", "0-all"),
        (
            "index.routing.allocation.require.oss_storage_hybrid",
            "true",
        ),
    ]);
    assert_eq!(
        guard.refusal(&state, &assigned(&name, &uuid), WAIT_EXCLUDED),
        None
    );
}

#[test]
fn a_stock_copy_awareness_should_have_kept_off_is_refused_naming_the_command() {
    let manager = Arc::new(Manager::default());
    let (guard, _) = guard(&manager);
    let (state, name, uuid) = with_first_index(&[]);
    let why = guard
        .refusal(&state, &assigned(&name, &uuid), WAIT_EXCLUDED)
        .unwrap();
    assert!(
        why.starts_with(STOCK_COPY) && why.contains("awareness") && why.contains("install.py"),
        "{why}"
    );
}

#[test]
fn a_stock_copy_fails_once_the_applied_state_shows_the_exclude() {
    let manager = Arc::new(Manager::default());
    let (guard, committed) = guard(&manager);
    let (state, name, uuid) = with_first_index(&[("index.auto_expand_replicas", "0-all")]);
    let (mut excluded, _, _) = with_first_index(&[
        ("index.auto_expand_replicas", "0-all"),
        (EXCLUDE_HYBRID, "true"),
    ]);
    excluded.version += 1;
    let later = Arc::new(excluded);
    let slot = Arc::clone(&committed);
    // Timed from before the spawn: the applying thread's sleep starts after
    // it, so the wait can end no sooner than 200 ms from here.
    let started = Instant::now();
    let apply = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        slot.applied(later);
    });
    let why = guard
        .refusal(&state, &assigned(&name, &uuid), WAIT_EXCLUDED)
        .unwrap();
    apply.join().unwrap();
    assert!(why.contains("now excludes"), "{why}");
    assert!(
        started.elapsed() >= Duration::from_millis(200),
        "waited for it"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "not the whole wait"
    );
}

/// A refusal answered by the manager, as the reporter words it.
const FORBIDDEN: &str = "Remote(RemoteException { class: \"cluster_block_exception\", message: \"index [x] blocked by: [FORBIDDEN/8/index write (api)]\" })";

fn refusals(guard: &Guard, uuid: &str) -> Option<Asked> {
    guard.asked().by_uuid.get(uuid).cloned()
}

#[test]
fn a_stock_copy_fails_at_once_when_the_update_was_refused() {
    let manager = Arc::new(Manager::default());
    let (guard, _) = guard(&manager);
    *manager.refuse.lock().unwrap() = Some(FORBIDDEN.to_owned());
    let (state, name, uuid) = with_first_index(&[("index.auto_expand_replicas", "0-all")]);
    let now = Instant::now();
    guard.ask(&state, now);
    assert!(
        matches!(
            refusals(&guard, &uuid),
            Some(Asked::Failed {
                refusals: 1,
                failures: 1,
                ..
            })
        ),
        "one refusal is not final"
    );
    guard.ask(&state, now + Duration::from_millis(500));
    assert!(
        matches!(
            refusals(&guard, &uuid),
            Some(Asked::Failed { failures: 1, .. })
        ),
        "not due"
    );
    guard.ask(&state, now + Duration::from_secs(1));
    guard.ask(&state, now + Duration::from_secs(2));
    assert!(
        matches!(
            refusals(&guard, &uuid),
            Some(Asked::Failed { failures: 2, .. })
        ),
        "the second retry waits two seconds"
    );
    guard.ask(&state, now + Duration::from_secs(3));
    assert!(matches!(refusals(&guard, &uuid), Some(Asked::Refused(..))));
    let started = Instant::now();
    let why = guard
        .refusal(&state, &assigned(&name, &uuid), WAIT_EXCLUDED)
        .unwrap();
    assert!(
        why.contains("refused") && why.contains("FORBIDDEN"),
        "{why}"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    *manager.refuse.lock().unwrap() = None;
    guard.ask(&state, now + Duration::from_secs(4));
    assert!(manager.sent.lock().unwrap().is_empty(), "refused waits");
    guard.ask(&state, now + Duration::from_secs(3) + ASK_AGAIN);
    assert_eq!(
        manager.sent.lock().unwrap().len(),
        1,
        "asked again once due"
    );
    assert!(matches!(refusals(&guard, &uuid), Some(Asked::Sent(_))));
}

#[test]
fn failures_on_the_way_never_count_as_refused_and_back_off() {
    for why in [
        "Io(ConnectionReset)",
        "Timeout",
        "Remote(RemoteException { class: \"index_not_found_exception\", message: \"no such index [x]\" })",
        "Remote(RemoteException { class: \"not_cluster_manager_exception\" })",
    ] {
        let manager = Arc::new(Manager::default());
        let (guard, _) = guard(&manager);
        *manager.refuse.lock().unwrap() = Some(why.to_owned());
        let (state, _, uuid) = with_first_index(&[("index.auto_expand_replicas", "0-all")]);
        let mut at = Instant::now();
        let mut gaps = Vec::new();
        for _ in 0..8 {
            let before = refusals(&guard, &uuid);
            let mut next = at;
            loop {
                guard.ask(&state, next);
                if !matches!(
                    (&before, refusals(&guard, &uuid)),
                    (Some(Asked::Failed { failures: a, .. }), Some(Asked::Failed { failures: b, .. })) if *a == b
                ) {
                    break;
                }
                next += Duration::from_millis(500);
            }
            gaps.push(next.saturating_duration_since(at).as_secs());
            at = next;
        }
        assert!(
            matches!(
                refusals(&guard, &uuid),
                Some(Asked::Failed {
                    refusals: 0,
                    failures: 8,
                    ..
                })
            ),
            "{why}"
        );
        assert_eq!(gaps, [0, 1, 2, 4, 8, 16, 30, 30], "{why}");
    }
}

#[test]
fn a_new_manager_is_asked_afresh_and_guarded_indices_are_forgotten() {
    let manager = Arc::new(Manager::default());
    let (guard, _) = guard(&manager);
    *manager.refuse.lock().unwrap() = Some(FORBIDDEN.to_owned());
    let (state, _, uuid) = with_first_index(&[("index.auto_expand_replicas", "0-all")]);
    let now = Instant::now();
    guard.ask(&state, now);
    assert!(refusals(&guard, &uuid).is_some());
    let mut moved = state.clone();
    let other = moved
        .nodes
        .nodes
        .keys()
        .find(|id| Some(*id) != state.nodes.cluster_manager.as_ref())
        .unwrap()
        .clone();
    moved.nodes.cluster_manager = Some(other.clone());
    *manager.refuse.lock().unwrap() = None;
    guard.ask(&moved, now);
    let sent = std::mem::take(&mut *manager.sent.lock().unwrap());
    assert_eq!(sent.len(), 1, "not waiting out the old manager's retry");
    assert_eq!(sent[0].0, other);
    let (excluded, _, _) = with_first_index(&[
        ("index.auto_expand_replicas", "0-all"),
        (EXCLUDE_HYBRID, "true"),
    ]);
    let mut excluded = excluded;
    excluded.nodes.cluster_manager = Some(other);
    guard.ask(&excluded, now);
    assert!(guard.asked().by_uuid.is_empty(), "forgotten once guarded");
}

#[test]
fn a_stock_copy_waits_out_its_bound_and_stops_when_the_member_does() {
    let manager = Arc::new(Manager::default());
    let (guard, committed) = guard(&manager);
    let (state, name, uuid) = with_first_index(&[("index.auto_expand_replicas", "0-all")]);
    let started = Instant::now();
    let why = guard
        .refusal(&state, &assigned(&name, &uuid), Duration::from_millis(200))
        .unwrap();
    assert!(why.contains("did not exclude"), "{why}");
    assert!(started.elapsed() >= Duration::from_millis(200));
    let slot = Arc::clone(&committed);
    let close = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        slot.close();
    });
    let started = Instant::now();
    let why = guard
        .refusal(&state, &assigned(&name, &uuid), WAIT_EXCLUDED)
        .unwrap();
    close.join().unwrap();
    assert!(why.contains("did not exclude"), "{why}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "not the whole wait"
    );
}

#[test]
fn a_refusal_answered_while_a_copy_waits_is_seen() {
    let manager = Arc::new(Manager::default());
    let (guard, _) = guard(&manager);
    let (state, name, uuid) = with_first_index(&[("index.auto_expand_replicas", "0-all")]);
    let asker = Arc::clone(&guard);
    let refusing = state.clone();
    let mark = uuid.clone();
    let refuse = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        asker
            .asked()
            .by_uuid
            .insert(mark, Asked::Refused(FORBIDDEN.to_owned(), Instant::now()));
        drop(refusing);
    });
    let started = Instant::now();
    let why = guard
        .refusal(&state, &assigned(&name, &uuid), WAIT_EXCLUDED)
        .unwrap();
    refuse.join().unwrap();
    assert!(why.contains("refused"), "{why}");
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_deleted_index_fails_its_copy_saying_so() {
    let manager = Arc::new(Manager::default());
    let (guard, committed) = guard(&manager);
    let (state, name, uuid) = with_first_index(&[("index.auto_expand_replicas", "0-all")]);
    let mut gone = state.clone();
    gone.metadata.indices.remove(&name);
    gone.version += 1;
    committed.applied(Arc::new(gone));
    let why = guard
        .refusal(&state, &assigned(&name, &uuid), WAIT_EXCLUDED)
        .unwrap();
    assert!(why.contains("was deleted"), "{why}");
}

#[test]
fn the_thread_asks_only_the_manager_it_follows_and_stops_with_the_member() {
    let manager = Arc::new(Manager::default());
    let (guard, committed) = guard(&manager);
    let (state, _, _) = with_first_index(&[("index.auto_expand_replicas", "0-all")]);
    let leader = state.nodes.cluster_manager.clone().unwrap();
    let thread = guard.start().unwrap().expect("a member serving a mode");
    committed.following(Some("someone-else".to_owned()));
    committed.applied(Arc::new(state));
    std::thread::sleep(Duration::from_millis(300));
    assert!(manager.sent.lock().unwrap().is_empty(), "not followed");
    committed.following(Some(leader));
    let deadline = Instant::now() + Duration::from_secs(5);
    while manager.sent.lock().unwrap().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(manager.sent.lock().unwrap().len(), 1);
    committed.close();
    thread.join().unwrap();
    let idle = Guard::new(
        Placement::default(),
        Arc::new(Committed::default()),
        Arc::clone(&manager) as Arc<dyn Reporter>,
    );
    assert!(idle.start().unwrap().is_none(), "no mode, no thread");
}

#[test]
fn the_guarded_engine_passes_marked_copies_to_its_engine() {
    let manager = Arc::new(Manager::default());
    let (guard, _) = guard(&manager);
    let engine = Guarded {
        guard,
        inner: Arc::new(NoBucket),
    };
    let (marked, name, uuid) = with_first_index(&[
        ("index.auto_expand_replicas", "0-all"),
        (
            "index.routing.allocation.require.oss_storage_hybrid",
            "true",
        ),
    ]);
    let copy = assigned(&name, &uuid);
    let why = engine.open(&marked, &copy).unwrap_err();
    assert!(!why.starts_with(STOCK_COPY), "the inner engine's: {why}");
    assert!(engine.promote(&marked, &copy).is_err());
    engine.close(&copy.shard);
    let (stock, _, _) = with_first_index(&[]);
    assert!(
        engine
            .open(&stock, &copy)
            .unwrap_err()
            .starts_with(STOCK_COPY)
    );
}
