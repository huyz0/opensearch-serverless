//! The copy gate and adopted commits: a short keeps an adoption, a stale
//! answer loses one; and a commit with no writer asks no one.

use super::*;

#[test]
fn a_short_commit_keeps_a_handed_over_adoption() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    first(&store, &dir, &mut s);
    let (generation, bytes) = register(&store);
    let gate = Scripted::new(&[GateVerdict::Short]);
    let mut p = publisher(&store, &gate);
    p.adopt_handed(&bytes, generation).expect("adopts");
    let b = commit(&mut s, "b");
    let short = p.publish(&dir, &b, 4, "node-2", -1, 2);
    assert!(matches!(short, Err(PublishError::CopiesShort)), "{short:?}");
    assert!(!p.adoption_lost(), "a slow holder is not a lost adoption");
    p.publish(&dir, &b, 4, "node-2", -1, 3)
        .expect("published over the handed commit");
    assert!(register(&store).0 > generation);
}

#[test]
fn a_short_commit_keeps_a_commit_adopted_from_the_log() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    first(&store, &dir, &mut s);
    let (generation, bytes) = register(&store);
    let gate = Scripted::new(&[GateVerdict::Short]);
    let mut p = publisher(&store, &gate);
    p.adopt_commit(&bytes, generation, BootInstant::now())
        .expect("adopts");
    let b = commit(&mut s, "b");
    let short = p.publish(&dir, &b, 4, "node-2", -1, 2);
    assert!(matches!(short, Err(PublishError::CopiesShort)), "{short:?}");
    assert!(p.has_adopted(), "the adoption is not spent");
    assert_eq!(p.last_generation(), Some(generation));
    p.publish(&dir, &b, 4, "node-2", -1, 3).expect("published");
    assert_eq!(gate.asked()[1].1, generation);
}

#[test]
fn a_stale_answer_over_a_commit_adopted_from_the_log_loses_the_adoption() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    first(&store, &dir, &mut s);
    let (generation, bytes) = register(&store);
    let gate = Scripted::new(&[GateVerdict::Stale]);
    let mut p = publisher(&store, &gate);
    p.adopt_commit(&bytes, generation, BootInstant::now())
        .expect("adopts");
    let b = commit(&mut s, "b");
    let lost = p.publish(&dir, &b, 4, "node-2", -1, 2);
    assert!(matches!(lost, Err(PublishError::AdoptionLost)), "{lost:?}");
    assert!(!p.has_adopted());
    assert_eq!(register(&store), (generation, bytes));
}

#[test]
fn a_commit_with_no_writer_asks_no_one() {
    let dir = ByteBuffersDirectory::new();
    let mut s = shard(&dir);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let gate = Scripted::new(&[GateVerdict::Short]);
    *gate.ready.lock().expect("ready") = false;
    let mut p = publisher(&store, &gate);
    let a = commit(&mut s, "a");
    p.publish_unowned(&dir, &a, 1, 1).expect("published");
    assert!(gate.asked().is_empty());
}
