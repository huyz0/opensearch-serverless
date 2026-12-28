//! A fork carries the source's security as of its cut, and each side then
//! changes its own copy (ADR 0216).
use super::*;
use oss_blob::branch::live::MOVED;

const ROLES: &str = "main/security/roles/_version";
const ROLE_DOC: &str = "main/security/roles/blob-abc";
const USERS_SHARD: &str = "main/shards/security/internalusers/0001/security/internalusers/_version";
const USER_DOC: &str = "main/shards/security/internalusers/0001/security/internalusers/blob-u1";

fn secured() -> (Arc<Emulator>, LiveStore) {
    let (e, s) = catalog();
    create(&s, ROLES, b"roles-1");
    put(&s, ROLE_DOC, b"role body");
    create(&s, USERS_SHARD, b"users-1");
    put(&s, USER_DOC, b"user body");
    (e, s)
}

#[test]
fn forks_carry_security_at_the_cut_and_diverge() {
    let (_, s) = secured();
    assert!(s.security_journaled());
    s.fork("cluster", None, |_| panic!()).unwrap();
    create(&s, "main/indices/logs", b"logs");
    s.fork("dev", Some("logs"), |_| Ok(())).unwrap();
    let source_gen = s
        .read_register(ROLES, &mut [0; 64])
        .unwrap()
        .unwrap()
        .generation;
    assert!(matches!(
        s.swap_register(ROLES, source_gen, b"roles-source").unwrap(),
        SwapOutcome::Applied(_)
    ));
    for name in ["cluster", "dev"] {
        let child = s.mount(name).unwrap();
        assert_eq!(read(&child, &ROLES[5..]), b"roles-1", "{name} sees the cut");
        assert_eq!(read(&child, &USERS_SHARD[5..]), b"users-1", "{name}");
        assert_eq!(
            get_all(&child, &ROLE_DOC[5..], ByteRange::Full).unwrap(),
            b"role body"
        );
        assert_eq!(
            get_all(&child, &USER_DOC[5..], ByteRange::Full).unwrap(),
            b"user body"
        );
    }
    let child = s.mount("cluster").unwrap();
    let g = child
        .read_register(&ROLES[5..], &mut [0; 64])
        .unwrap()
        .unwrap()
        .generation;
    assert!(matches!(
        child.swap_register(&ROLES[5..], g, b"roles-child").unwrap(),
        SwapOutcome::Applied(_)
    ));
    put(&child, "security/roles/blob-new", b"child role");
    assert_eq!(read(&child, &ROLES[5..]), b"roles-child");
    assert_eq!(read(&s, ROLES), b"roles-source", "the source keeps its own");
    assert!(s.head("main/security/roles/blob-new").unwrap().is_none());
    assert_eq!(read(&s.mount("dev").unwrap(), &ROLES[5..]), b"roles-1");
}

/// Strips the journaled-security line, as a source provisioned before
/// ADR 0216 has no such line.
fn legacy(e: &Emulator) {
    let marker = "main/branch-live-v1";
    let mut buf = vec![0; 256 << 10];
    let r = e.read_register(marker, &mut buf).unwrap().unwrap();
    let text = std::str::from_utf8(&buf[..r.len])
        .unwrap()
        .replace("~:security\n", "");
    assert!(matches!(
        e.swap_register(marker, r.generation, text.as_bytes())
            .unwrap(),
        SwapOutcome::Applied(_)
    ));
}

#[test]
fn a_legacy_source_journals_its_security_once_before_forking() {
    let (e, _) = catalog();
    legacy(&e);
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    let stale = LiveStore::open(e.clone(), "main/").unwrap();
    assert!(!s.security_journaled());
    create(&s, ROLES, b"roles-1");
    put(&s, ROLE_DOC, b"role body");
    assert_eq!(read(&*e, ROLES), b"roles-1", "kept in the backing store");
    assert!(matches!(
        s.fork("dev", None, |_| panic!()),
        Err(BlobError::InvalidArgument(_))
    ));
    let before = stale.read_register(ROLES, &mut [0; 128]).unwrap().unwrap();
    assert_eq!(s.journal_security().unwrap(), 2);
    assert!(s.security_journaled());
    assert_eq!(s.journal_security().unwrap(), 0, "once");
    assert_eq!(read(&*e, ROLES), MOVED, "the backing copy is fenced");
    // A node opened before the copy still writes the backing store: its
    // change fails instead of being lost behind the journal.
    assert_ne!(
        stale
            .swap_register(ROLES, before.generation, b"revoked")
            .unwrap(),
        SwapOutcome::Applied(before.generation + 1),
        "a stale writer may only meet the fence"
    );
    assert_eq!(read(&s, ROLES), b"roles-1");
    let reopened = LiveStore::open(e.clone(), "main/").unwrap();
    assert!(reopened.security_journaled());
    assert_eq!(read(&reopened, ROLES), b"roles-1");
    reopened.fork("dev", None, |_| panic!()).unwrap();
    let child = reopened.mount("dev").unwrap();
    assert_eq!(read(&child, &ROLES[5..]), b"roles-1");
    assert_eq!(
        get_all(&child, &ROLE_DOC[5..], ByteRange::Full).unwrap(),
        b"role body"
    );
}

#[test]
fn an_interrupted_copy_converges_and_odd_keys_are_refused() {
    let (e, _) = catalog();
    legacy(&e);
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    create(&s, ROLES, b"roles-1");
    e.fail_next(S3Op::Put, 1);
    assert!(s.journal_security().is_err());
    assert!(!s.security_journaled());
    assert_eq!(s.journal_security().unwrap(), 1);
    assert_eq!(read(&s, ROLES), b"roles-1");

    // Interrupted after one register moved: the rerun skips it and copies
    // what changed since.
    let (e, _) = catalog();
    legacy(&e);
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    create(&s, ROLES, b"roles-1");
    let later = "main/security/tenants/_version";
    create(&s, later, b"tenants-1");
    put(&s, "main/security/roles/zz-stray", b"x");
    assert!(s.journal_security().is_err());
    assert_eq!(read(&*e, ROLES), MOVED);
    assert_eq!(read(&*e, later), b"tenants-1", "not reached");
    let g = e
        .read_register(later, &mut [0; 64])
        .unwrap()
        .unwrap()
        .generation;
    e.swap_register(later, g, b"tenants-2").unwrap();
    e.delete("main/security/roles/zz-stray").unwrap();
    s.journal_security().unwrap();
    assert_eq!(read(&s, ROLES), b"roles-1");
    assert_eq!(read(&s, later), b"tenants-2");

    let (e, _) = catalog();
    legacy(&e);
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    put(&s, "main/security/roles/stray", b"x");
    assert!(s.journal_security().is_err());
    assert!(!s.security_journaled());
}

#[test]
fn a_rerun_after_restart_sweeps_what_a_stale_node_created() {
    let (e, _) = catalog();
    legacy(&e);
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    create(&s, ROLES, b"roles-1");
    s.journal_security().unwrap();
    // A node not yet restarted makes a new set in the backing store.
    let tenants = "main/security/tenants/_version";
    let doc = "main/security/tenants/blob-t1";
    e.create_register(tenants, b"tenants-1").unwrap();
    e.put(doc, &mut SliceSource::new(b"tenant body"), &mut [0; 64])
        .unwrap();
    assert!(s.head(doc).unwrap().is_none(), "not in the journal yet");
    assert_eq!(s.journal_security().unwrap(), 2);
    assert_eq!(read(&s, tenants), b"tenants-1");
    assert_eq!(get_all(&s, doc, ByteRange::Full).unwrap(), b"tenant body");
    assert_eq!(read(&*e, tenants), MOVED);
    // The journal is the source's copy now: a later stale register is only
    // fenced, never written over the journal's.
    let g = e
        .read_register(tenants, &mut [0; 64])
        .unwrap()
        .unwrap()
        .generation;
    e.swap_register(tenants, g, b"tenants-stale").unwrap();
    assert_eq!(s.journal_security().unwrap(), 1);
    assert_eq!(read(&s, tenants), b"tenants-1");
    assert_eq!(read(&*e, tenants), MOVED);
}

#[test]
fn a_branch_forked_before_security_was_journaled_is_refused() {
    let (e, s) = catalog();
    s.fork("old", None, |_| panic!()).unwrap();
    legacy(&e);
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    assert!(matches!(s.mount("old"), Err(BlobError::InvalidArgument(_))));
    assert!(matches!(
        s.journal_security(),
        Err(BlobError::InvalidArgument(_))
    ));
    s.retire("old").unwrap();
    s.journal_security().unwrap();
    s.fork("new", None, |_| panic!()).unwrap();
    s.mount("new").unwrap();
}
