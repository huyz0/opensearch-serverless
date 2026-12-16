//! Changes to a held membership view drive ordinary bulk placement.
use super::*;
use oss_blob::{
    BlobStore, Emulator, SwapOutcome,
    branch::live::{LiveStore, partition},
};

#[derive(Clone)]
struct Changing(Arc<Mutex<Arc<[NodeLease]>>>);
impl Leases for Changing {
    fn current(&self) -> Arc<[NodeLease]> {
        self.0.lock().unwrap().clone()
    }
}
impl Changing {
    fn install(&self, ids: &[&str]) {
        let mut view: Vec<_> = ids.iter().map(|name| lease(name, ROLE_INGEST)).collect();
        view.push(lease("reader", ROLE_SEARCH));
        let mut revoked = lease("expired", ROLE_INGEST);
        revoked.revoked = true;
        view.push(revoked);
        *self.0.lock().unwrap() = view.into();
    }
}

fn new_routes(view: &Changing) -> impl Routes {
    ClusterRoutes::new(
        Indexes,
        view.clone(),
        Sender(fake(Answer::Outcomes(vec![]))),
        "router",
    )
    .with_publication_partitions(true)
}

fn assignment(routes: &impl Routes, index: &IndexInfo, shard: u32) -> String {
    let Owner::Node(id) = routes.owner(index, shard) else {
        panic!("router is not an ingest node")
    };
    id
}

#[test]
fn branch_dynamic_membership_moves_only_the_joiners_partitions_and_fences_stale_writes() {
    let view = Changing(Arc::new(Mutex::new(Arc::from([]))));
    let routes = new_routes(&view);
    let index = info();
    let e = Arc::new(Emulator::new(64 << 20, 7));
    LiveStore::initialize_serverless(&*e, "main/").unwrap();
    let open = || LiveStore::open(e.clone(), "main/").unwrap();
    let original = open();
    assert!(original.partitioned());
    view.install(&["east"]);
    let before = e.meter().total();
    for shard in 0..64 {
        assert_eq!(assignment(&routes, &index, shard), "east");
    }
    view.install(&["east", "west"]);
    let owners: Vec<_> = (0..64).map(|n| assignment(&routes, &index, n)).collect();
    let peer = new_routes(&view);
    for (n, id) in owners.iter().enumerate() {
        assert_eq!(assignment(&peer, &index, n as u32), *id);
        assert_eq!(assignment(&routes, &index, n as u32 + 64), *id);
        assert!(id == "east" || id == "west");
    }
    view.install(&["north", "west", "east"]);
    let mut moved = 0;
    for n in 0..64 {
        let id = assignment(&routes, &index, n);
        if id != owners[n as usize] {
            assert_eq!(id, "north");
            moved += 1;
        }
    }
    assert!(moved > 0 && moved < 64);
    view.install(&["west", "east"]);
    assert_eq!(
        e.meter().total(),
        before,
        "membership changes do no store work"
    );
    let a = owners.iter().position(|s| s == "east").unwrap() as u32;
    let b = owners.iter().position(|s| s == "west").unwrap() as u32;
    assert_ne!(partition("logs", a), partition("logs", b));
    let west = open();
    let ka = format!("main/segments/logs#u#{a}/manifest");
    let kb = format!("main/segments/logs#u#{b}/manifest");
    let before = e.meter().total();
    let mut gens = [0u64; 2];
    for _ in 0..64 {
        for (i, (s, k)) in [(&original, &ka), (&west, &kb)].into_iter().enumerate() {
            let SwapOutcome::Applied(g) = s.swap_register(k, gens[i], b"committed").unwrap() else {
                panic!()
            };
            gens[i] = g;
        }
    }
    assert_eq!(e.meter().total() - before, 128);
    original.fork("both", None, |_| panic!()).unwrap();
    view.install(&["west"]);
    assert_eq!(assignment(&routes, &index, a), "west");
    let mut buf = [0; 64];
    let old = west.read_register(&ka, &mut buf).unwrap().unwrap();
    assert_eq!(old.generation, gens[0]);
    let before = e.meter().total();
    for _ in 0..32 {
        let SwapOutcome::Applied(next) = west.swap_register(&ka, gens[0], b"new").unwrap() else {
            panic!()
        };
        gens[0] = next;
    }
    assert_eq!(e.meter().total() - before, 32);
    assert!(matches!(
        original
            .swap_register(&ka, old.generation, b"stale")
            .unwrap(),
        SwapOutcome::Conflict(_)
    ));
    let child = open().mount("both").unwrap();
    let read = child.read_register(&ka[5..], &mut buf).unwrap().unwrap();
    assert_eq!(&buf[..read.len], b"committed");
}
#[test]
fn branch_wide_routes_to_thousands_of_writers() {
    use oss_blob::branch::live::Partitions;
    let view = Changing(Arc::new(Mutex::new(Arc::from([]))));
    let ids: Vec<_> = (0..2048).map(|i| format!("writer-{i}")).collect();
    view.install(&ids.iter().map(String::as_str).collect::<Vec<_>>());
    let router = ClusterRoutes::new(
        Indexes,
        view.clone(),
        Sender(fake(Answer::Outcomes(vec![]))),
        "router",
    )
    .with_journals(Some(Partitions::Wide));
    let index = info();
    let mut distinct = std::collections::HashSet::new();
    for shard in 0..4096 {
        let id = assignment(&router, &index, shard);
        assert_eq!(assignment(&router, &index, shard + 4096), id);
        assert_eq!(
            router.placement_key(&index.name, shard).shard,
            i32::from(Partitions::Wide.partition(&index.name, shard))
        );
        distinct.insert(id);
    }
    println!(
        "{} distinct owners across 2048 ingest leases",
        distinct.len()
    );
    assert!(distinct.len() > 1500);
    view.install(&["remaining"]);
    assert_eq!(assignment(&router, &index, 0), "remaining");
}
