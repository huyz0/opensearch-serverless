//! The holder's word that a head was handed here: the shard opens from
//! its standby with no head or register read, and a word that cannot be
//! this process's opens and reads nothing.

use super::*;

/// node-2 prepared at the head's term, and the head handed to it: the head
/// as node-1 wrote it, and the register's generation.
fn handed_on_word(c: &Cluster, two: &Node) -> (Vec<u8>, u64) {
    let (term, generation) = (head(c).0.term, register(c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    (hand(c, term).to_bytes().expect("bytes"), generation)
}

fn reads(c: &Cluster, before: &[u64]) -> u64 {
    [S3Op::Get, S3Op::GetRange, S3Op::Head]
        .iter()
        .map(|op| spent(c, before, *op))
        .sum()
}

#[test]
fn a_shard_handed_here_opens_on_the_holders_word_with_no_head_or_register_read() {
    let pool = budget();
    let (c, _one, two, info) = rig(Some(&pool));
    let (word, generation) = handed_on_word(&c, &two);
    let before = counts(&c);
    assert!(
        two.role
            .take_handed(("a", "ua"), 0, &word, Some(generation))
    );
    assert_eq!(two.role.transfer_opens(), (1, 0), "from the standby");
    // The index's descriptor, read by the rig's uncached routes to name the
    // index, and by the open: neither the head nor the register.
    assert_eq!(reads(&c, &before), 2, "the descriptor alone");
    assert_eq!(spent(&c, &before, S3Op::Put), 0, "no swap");
    assert!(found(&two, &info, "1"));
    // A second word finds the shard held, and reads nothing.
    let before = counts(&c);
    assert!(
        two.role
            .take_handed(("a", "ua"), 0, &word, Some(generation))
    );
    assert_eq!(counts(&c), before);
}

#[test]
fn a_word_naming_another_generation_than_the_standby_reads_the_register() {
    for told in [None, Some(1)] {
        let pool = budget();
        let (c, _one, two, info) = rig(Some(&pool));
        let (word, generation) = handed_on_word(&c, &two);
        let told = told.map(|d| generation + d);
        let before = counts(&c);
        assert!(two.role.take_handed(("a", "ua"), 0, &word, told));
        assert_eq!(
            reads(&c, &before),
            3,
            "the descriptor twice and the register"
        );
        assert!(found(&two, &info, "1"));
    }
}

#[test]
fn a_word_for_a_shard_not_prepared_here_or_a_head_not_naming_this_process_opens_nothing() {
    let pool = budget();
    let (c, _one, two, _) = rig(Some(&pool));
    let (term, generation) = (head(&c).0.term, register(&c).1);
    let mut theirs = head(&c).0;
    theirs.term = term + 1;
    let word = theirs.to_bytes().expect("bytes");
    let before = counts(&c);
    assert!(
        !two.role
            .take_handed(("a", "ua"), 0, &word, Some(generation))
    );
    assert_eq!(counts(&c), before, "not prepared: nothing read");
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    let mine = |edit: &dyn Fn(&mut ShardHead)| {
        let mut h = theirs.clone();
        h.owner_node_id = Some("node-2".into());
        h.owner_ephemeral_id = Some("e2".into());
        edit(&mut h);
        h.to_bytes().expect("bytes")
    };
    for word in [
        word,
        mine(&|h| h.term = term + 2),
        mine(&|h| h.owner_ephemeral_id = Some("e9".into())),
        mine(&|h| h.index_uuid = Some("ub".into())),
        mine(&|h| h.writers = vec!["node-1".into()]),
        b"not a head".to_vec(),
    ] {
        let before = counts(&c);
        assert!(
            !two.role
                .take_handed(("a", "ua"), 0, &word, Some(generation))
        );
        assert_eq!(counts(&c), before, "nothing read");
        assert!(!two.role.held("ua", 0));
    }
    assert!(two.role.prepared("ua", 0).is_some(), "the prepare stays");
}

#[test]
fn a_word_that_finds_the_shard_being_opened_is_answered_at_once_and_not_waited_for() {
    use oss_blob::emulator::hold::Release;
    let pool = budget();
    let (c, _one, two, _) = rig(Some(&pool));
    let (word, generation) = handed_on_word(&c, &two);
    // The first word's open holds at its descriptor read, under the shard's
    // open lock (its first read, naming the index, goes through).
    let holds = c.store.hold_next(S3Op::Get, 2);
    std::thread::scope(|s| {
        let first = s.spawn(|| {
            two.role
                .take_handed(("a", "ua"), 0, &word, Some(generation))
        });
        assert!(holds[0].wait_arrived(std::time::Duration::from_secs(10)));
        holds[0].release(Release::Land);
        assert!(holds[1].wait_arrived(std::time::Duration::from_secs(10)));
        let started = std::time::Instant::now();
        assert!(
            !two.role
                .take_handed(("a", "ua"), 0, &word, Some(generation)),
            "the open under way is not waited for"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        holds[1].release(Release::Land);
        assert!(first.join().expect("joins"), "the first word opens it");
    });
    assert!(two.role.held("ua", 0));
}

#[test]
fn a_word_naming_the_standbys_generation_after_the_register_moved_opens_but_never_overwrites_it() {
    let pool = budget();
    let (c, one, two, info) = rig(Some(&pool));
    let (term, generation) = (head(&c).0.term, register(&c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    // The register moves past the standby, and the word still names it.
    assert!(matches!(
        write_in(&one.role, "a", "late"),
        ItemResult::Written { .. }
    ));
    one.role.refresh(&info, 0).expect("publishes");
    let word = hand(&c, term).to_bytes().expect("bytes");
    let moved = register(&c);
    assert!(
        two.role
            .take_handed(("a", "ua"), 0, &word, Some(generation))
    );
    assert!(matches!(
        write_in(&two.role, "a", "3"),
        ItemResult::Written { .. }
    ));
    assert!(two.role.refresh(&info, 0).is_err(), "the adoption is lost");
    assert_eq!(register(&c), moved, "the register is left as it was");
}

#[test]
fn a_word_for_a_shard_with_no_standby_opens_nothing_and_its_first_open_restores_it() {
    let (c, _one, two, info) = rig(None);
    let (word, generation) = handed_on_word(&c, &two);
    let before = counts(&c);
    assert!(
        !two.role
            .take_handed(("a", "ua"), 0, &word, Some(generation))
    );
    assert_eq!(counts(&c), before, "nothing read");
    two.role.hold(&info, 0).expect("opens");
    assert_eq!(two.role.transfer_opens(), (0, 1), "from the whole commit");
    assert!(found(&two, &info, "1"));
}
