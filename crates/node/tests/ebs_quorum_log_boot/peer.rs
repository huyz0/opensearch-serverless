//! The writer's transport peer against a booted replica: appends, seals,
//! reads of a sealed epoch and recovered runs, refusals, `Off` and a peer
//! that never answers.

use super::*;
use oss_quorum_log::ReadRange;

/// The writer's transport client for the quorum log, over the signed
/// caller's secrets, to `node` by its id.
fn log_peer(root: &Path, node: &Node) -> oss_node::quorum_peer::TransportLogPeer {
    log_peer_in(root, node, budget())
}

/// As [`log_peer`], its copies reserved from `budget`.
fn log_peer_in(
    root: &Path,
    node: &Node,
    budget: MemoryBudget,
) -> oss_node::quorum_peer::TransportLogPeer {
    let caller = caller(root, true);
    let process = oss_node::quorum_peer::PeerProcess {
        node_id: "n1".to_owned(),
        ephemeral_id: node.ephemeral_id().to_owned(),
        address: node.transport_addr(),
        zone: None,
    };
    oss_node::quorum_peer::TransportLogPeer::new(
        Arc::new(caller.client),
        Arc::new(caller.auth.unwrap()),
        Box::new(move |id: &str| (id == "n1").then(|| process.clone())),
        Duration::from_secs(10),
        budget,
    )
}

#[test]
fn the_writers_transport_peer_appends_and_reads_refusals_off_and_unknown_nodes() {
    use oss_quorum_log::{Refusal, Run};
    use oss_writer::log::quorum::{LogPeer, PeerError};

    let dir = TempDir::new("quorum-boot-peer");
    let (root, copies) = (dir.path().join("store"), dir.path().join("copies"));
    seed(&root, "true");
    let on = node(&root, Some(&copies));
    let id = caller(&root, true).opened(&on);
    let peer = log_peer(&root, &on);
    assert_eq!(peer.incarnation("n1"), Ok(id));
    let run = |incarnation, first, frames: &[&[u8]]| {
        let frames = frames.to_vec();
        peer.append_run(
            "n1",
            &Run {
                writer: "w",
                epoch: 1,
                incarnation,
                start: 0,
                first,
                lac: first.checked_sub(1),
                trim: 0,
                frames: &frames,
            },
        )
    };
    let landed = run(id, 0, &[b"zero", b"one"]).unwrap();
    assert_eq!((landed.through, landed.refusal), (Some(1), None));
    let other = run([9; 16], 2, &[b"two"]).unwrap();
    assert_eq!(other.refusal, Some(Refusal::WrongIncarnation));
    let mismatch = run(id, 1, &[b"ONE"]).unwrap();
    assert_eq!(mismatch.refusal, Some(Refusal::Mismatch));
    assert!(matches!(peer.incarnation("n9"), Err(PeerError::Failed(_))));
    drop(on);

    let dir = TempDir::new("quorum-boot-peer-off");
    let root = dir.path().join("store");
    seed(&root, "false");
    let off = node(&root, Some(&dir.path().join("copies")));
    let peer = log_peer(&root, &off);
    assert_eq!(peer.incarnation("n1"), Err(PeerError::Off));
    let frames: [&[u8]; 1] = [b"x"];
    let ask = Run {
        writer: "w",
        epoch: 1,
        incarnation: [0; 16],
        start: 0,
        first: 0,
        lac: None,
        trim: 0,
        frames: &frames,
    };
    assert_eq!(peer.append_run("n1", &ask), Err(PeerError::Off));
    assert_eq!(peer.seal("n1", "w", 1), Err(PeerError::Off));
    assert_eq!(peer.recover_run("n1", &ask), Err(PeerError::Off));
    let range = ReadRange {
        writer: "w",
        epoch: 1,
        from: 0,
        to: 0,
        max_bytes: 1 << 20,
        headers: false,
    };
    let mut out = Vec::new();
    assert_eq!(peer.read("n1", &range, None, &mut out), Err(PeerError::Off));
}

#[test]
fn the_writers_transport_peer_seals_reads_and_recovers_a_sealed_epoch() {
    use oss_quorum_log::{ReadEnd, Refusal, Run};
    use oss_writer::log::quorum::LogPeer;

    let dir = TempDir::new("quorum-boot-seal");
    let (root, copies) = (dir.path().join("store"), dir.path().join("copies"));
    seed(&root, "true");
    let on = node(&root, Some(&copies));
    let id = caller(&root, true).opened(&on);
    let peer = log_peer(&root, &on);
    fn ask<'a>(id: [u8; 16], epoch: u64, first: u64, frames: &'a [&'a [u8]]) -> Run<'a> {
        Run {
            writer: "w",
            epoch,
            incarnation: id,
            start: 0,
            first,
            lac: first.checked_sub(1),
            trim: 0,
            frames,
        }
    }
    let run = |epoch, first, frames| ask(id, epoch, first, frames);
    let landed = peer
        .append_run("n1", &run(1, 0, &[b"zero", b"one"]))
        .unwrap();
    assert_eq!(landed.refusal, None);
    let landed = peer.append_run("n1", &run(1, 2, &[b"two"])).unwrap();
    assert_eq!((landed.through, landed.refusal), (Some(2), None));

    let range = |epoch, from, to, max_bytes| ReadRange {
        writer: "w",
        epoch,
        from,
        to,
        max_bytes,
        headers: false,
    };
    let mut out = Vec::new();
    assert_eq!(
        peer.read("n1", &range(1, 0, 2, 1 << 20), None, &mut out),
        Ok(Err(Refusal::NotSealed)),
        "an open epoch is never read"
    );

    let sealed = peer.seal("n1", "w", 1).unwrap().unwrap();
    assert_eq!(
        (sealed.last, sealed.lac, sealed.start, sealed.trim),
        (Some(2), Some(1), Some(0), 0)
    );
    assert_eq!(sealed.incarnation, id);
    let fenced = peer.append_run("n1", &run(1, 3, &[b"late"])).unwrap();
    assert!(
        matches!(fenced.refusal, Some(Refusal::Fenced { .. })),
        "{fenced:?}"
    );

    let mut out = vec![b'#'];
    let all = peer
        .read("n1", &range(1, 0, 2, usize::MAX), Some(id), &mut out)
        .unwrap()
        .unwrap();
    assert_eq!(all.end, ReadEnd::Done);
    assert_eq!(out, b"zeroonetwo", "the buffer is cleared first");
    let got: Vec<(u64, &[u8])> = all
        .entries
        .iter()
        .map(|(o, r)| (*o, &out[r.clone()]))
        .collect();
    assert_eq!(
        got,
        [(0, &b"zero"[..]), (1, &b"one"[..]), (2, &b"two"[..])],
        "each entry at its range"
    );
    let mut out = Vec::new();
    let past = peer
        .read("n1", &range(1, 1, 5, 1 << 20), None, &mut out)
        .unwrap()
        .unwrap();
    let got: Vec<(u64, &[u8])> = past
        .entries
        .iter()
        .map(|(o, r)| (*o, &out[r.clone()]))
        .collect();
    assert_eq!(got, [(1, &b"one"[..]), (2, &b"two"[..])]);
    assert_eq!(past.end, ReadEnd::Lacks(3));
    let mut out = Vec::new();
    let short = peer
        .read("n1", &range(1, 0, 2, 1), None, &mut out)
        .unwrap()
        .unwrap();
    assert_eq!((short.entries.len(), short.end), (1, ReadEnd::More(1)));
    assert_eq!(
        peer.read("n1", &range(1, 0, 2, 1 << 20), Some([7; 16]), &mut out),
        Ok(Err(Refusal::WrongIncarnation))
    );

    let recovered = peer.recover_run("n1", &run(1, 3, &[b"three"])).unwrap();
    assert_eq!((recovered.through, recovered.refusal), (Some(3), None));
    let changed = peer.recover_run("n1", &run(1, 2, &[b"TWO"])).unwrap();
    assert_eq!(changed.refusal, Some(Refusal::Mismatch));
    let mut out = Vec::new();
    let all = peer
        .read("n1", &range(1, 0, 3, 1 << 20), None, &mut out)
        .unwrap()
        .unwrap();
    assert_eq!((all.entries.len(), all.end), (4, ReadEnd::Done));
    assert_eq!(&out[all.entries[3].1.clone()], b"three");
    let long = "w".repeat(300);
    assert_eq!(peer.seal("n1", &long, 1), Ok(Err(Refusal::Invalid)));
    let named = ReadRange {
        writer: &long,
        ..range(1, 0, 3, 1 << 20)
    };
    assert_eq!(
        peer.read("n1", &named, None, &mut out),
        Ok(Err(Refusal::Invalid)),
        "refused before anything is sent"
    );
    let tight = log_peer_in(
        &root,
        &on,
        MemoryBudget::new(
            &BudgetConfig::new(64 << 20)
                .with_pool(Pool::Transport, 8)
                .unwrap(),
        ),
    );
    let mut out = Vec::new();
    assert!(
        matches!(
            tight.read("n1", &range(1, 0, 3, 1 << 20), None, &mut out),
            Err(oss_writer::log::quorum::PeerError::Failed(_))
        ),
        "entries past the transport pool are not copied"
    );
    let open = peer.recover_run("n1", &run(2, 0, &[b"x"])).unwrap();
    assert_eq!(open.refusal, Some(Refusal::NotSealed));
    assert_eq!(peer.seal("n1", "w", 1).unwrap().unwrap().last, Some(3));
}

#[test]
fn a_peer_that_never_answers_fails_the_run_within_the_timeout() {
    use oss_quorum_log::Run;
    use oss_writer::log::quorum::{LogPeer, PeerError};

    let dir = TempDir::new("quorum-boot-silent");
    let root = dir.path().join("store");
    seed(&root, "true");
    // Accepts the connection and never says a word.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = silent.local_addr().unwrap();
    let held = std::thread::spawn(move || {
        let conn = silent.accept();
        std::thread::sleep(Duration::from_secs(3));
        drop(conn);
    });
    let caller = caller(&root, true);
    let process = oss_node::quorum_peer::PeerProcess {
        node_id: "n1".to_owned(),
        ephemeral_id: "e1".to_owned(),
        address,
        zone: None,
    };
    let peer = oss_node::quorum_peer::TransportLogPeer::new(
        Arc::new(caller.client),
        Arc::new(caller.auth.unwrap()),
        Box::new(move |_: &str| Some(process.clone())),
        Duration::from_millis(300),
        budget(),
    );
    let frames: [&[u8]; 1] = [b"x"];
    let started = Instant::now();
    let answer = peer.append_run(
        "n1",
        &Run {
            writer: "w",
            epoch: 1,
            incarnation: [0; 16],
            start: 0,
            first: 0,
            lac: None,
            trim: 0,
            frames: &frames,
        },
    );
    assert!(matches!(answer, Err(PeerError::Failed(_))), "{answer:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "waited {:?}",
        started.elapsed()
    );
    held.join().unwrap();
}

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::Transport, 64 << 20)
            .unwrap(),
    )
}
