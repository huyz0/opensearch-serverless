use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use oss_stock_coordination::wire::RejectionKind;
use oss_stock_manager::Files;

use super::super::config::MemberConfig;
use super::files::DirFiles;
use super::{Eligible, follower};
use crate::boot::persisted::node_settings::{Inputs, NodeSettings};

/// A directory removed when dropped.
pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new(tag: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!("stock-manager-{tag}-{}-{n}", std::process::id())))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn settings(args: &[String]) -> Result<NodeSettings, String> {
    let args: Vec<String> = args.iter().map(|a| format!("-E{a}")).collect();
    NodeSettings::load(&Inputs {
        args: &args,
        env: Vec::new(),
        file: None,
        is_persisted: &|_| false,
        is_node_local: &|_| false,
    })
}

pub(super) fn member(dir: &Scratch) -> MemberConfig {
    let settings = settings(&[
        "cluster.name=prod".into(),
        "discovery.seed_hosts=java-1".into(),
        "serverless.node.stock_cluster_manager=true".into(),
        format!("serverless.node.stock_state_dir={}", dir.0.display()),
    ])
    .unwrap();
    MemberConfig::read(&settings).unwrap()
}

#[test]
fn eligibility_is_off_unless_switched_on_with_a_directory() {
    let read = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        Eligible::read(&settings(&args).unwrap())
    };
    assert_eq!(read(&[]).unwrap(), None);
    assert_eq!(
        read(&["serverless.node.stock_cluster_manager=false"]).unwrap(),
        None
    );
    let refused = read(&["serverless.node.stock_cluster_manager=yes"]).unwrap_err();
    assert_eq!(
        refused,
        "[serverless.node.stock_cluster_manager] is [yes]: it is true or false"
    );
    let refused = read(&["serverless.node.stock_cluster_manager=true"]).unwrap_err();
    assert!(refused.contains("[serverless.node.stock_state_dir]: name one"));
    let on = read(&[
        "serverless.node.stock_cluster_manager=true",
        "serverless.node.stock_state_dir=/var/lib/oss",
    ])
    .unwrap()
    .unwrap();
    assert_eq!(on.dir(), std::path::Path::new("/var/lib/oss"));
}

#[test]
fn files_land_whole_and_reads_are_bounded() {
    let dir = Scratch::new("files");
    let mut files = DirFiles::open(&dir.0.join("nested")).unwrap();
    assert_eq!(files.read("manifest.st", 16).unwrap(), None);
    files.write_durable("manifest.st", b"first").unwrap();
    files.write_durable("manifest.st", b"second").unwrap();
    files.write_durable("index-a-1-1.st", b"a").unwrap();
    assert_eq!(
        files.read("manifest.st", 16).unwrap().as_deref(),
        Some(&b"second"[..])
    );
    // LIST: a local directory, in a test.
    let mut names = files.list().unwrap();
    names.sort();
    assert_eq!(
        names,
        ["index-a-1-1.st", "manifest.st", "node.lock"],
        "no temporary left"
    );
    let over = files.read("manifest.st", 5).unwrap_err();
    assert_eq!(
        over.message,
        "reading manifest.st: 6 bytes, over the limit of 5"
    );
    files.remove("index-a-1-1.st").unwrap();
    files.remove("index-a-1-1.st").unwrap();
    // LIST: a local directory, in a test.
    let mut names = files.list().unwrap();
    names.sort();
    assert_eq!(names, ["manifest.st", "node.lock"]);
}

#[test]
fn file_errors_name_the_file() {
    let dir = Scratch::new("errors");
    let mut files = DirFiles::open(&dir.0).unwrap();
    std::fs::create_dir(dir.0.join("manifest.st")).unwrap();
    std::fs::write(dir.0.join("manifest.st").join("x"), b"x").unwrap();
    let refused = files.write_durable("manifest.st", b"x").unwrap_err();
    assert!(
        refused.message.starts_with("writing manifest.st: "),
        "{}",
        refused.message
    );
    assert!(
        !dir.0.join("manifest.st.tmp").exists(),
        "the temporary is removed"
    );
    assert!(
        files
            .remove("manifest.st")
            .unwrap_err()
            .message
            .starts_with("removing manifest.st: ")
    );
    assert!(
        files
            .read("manifest.st", 8)
            .unwrap_err()
            .message
            .starts_with("reading manifest.st: ")
    );
    std::fs::remove_dir_all(&dir.0).unwrap();
    // LIST: a local directory, in a test.
    assert!(files.list().unwrap_err().message.starts_with("listing "));
    std::fs::write(&dir.0, b"not a directory").unwrap();
    assert!(DirFiles::open(&dir.0.join("below")).is_err());
    std::fs::remove_file(&dir.0).unwrap();
}

#[test]
fn an_eligible_member_keeps_its_id_and_announces_the_role() {
    let dir = Scratch::new("id");
    let first = member(&dir);
    let again = member(&dir);
    assert_eq!(first.id, again.id, "the id is kept with the state");
    assert_eq!(first.id.len(), 22);
    let local = first.local(first.bind);
    assert_eq!(
        local
            .roles
            .iter()
            .map(|r| (r.name.as_str(), r.abbreviation.as_str(), r.can_contain_data))
            .collect::<Vec<_>>(),
        [("cluster_manager", "m", false)]
    );
    assert!(oss_stock_coordination::is_cluster_manager_eligible(&local));
}

#[test]
fn the_follower_restores_the_durable_term_and_state() {
    let dir = Scratch::new("restore");
    let config = member(&dir);
    let eligible = config.manager.clone().unwrap();
    {
        let mut voter = eligible.open("prod", || unreachable!()).unwrap();
        voter.store_term(7).unwrap();
        let mut state = oss_stock_manager::disk::empty_state("prod");
        state.version = 12;
        state.metadata.coordination.term = 6;
        state.metadata.cluster_uuid = "c-1".into();
        voter.store_state(&state).unwrap();
        voter.store_commit().unwrap();
    }
    let f = follower(&config, config.local(config.bind), Vec::new()).unwrap();
    assert_eq!(f.current_term(), 7);
    let accepted = f.accepted();
    assert_eq!(
        (
            accepted.term,
            accepted.version,
            accepted.cluster_uuid.as_str(),
            accepted.cluster_uuid_committed
        ),
        (6, 12, "c-1", true),
        "the commit committed the cluster UUID"
    );
}

#[test]
fn a_state_of_another_node_or_unreadable_is_refused() {
    let dir = Scratch::new("other");
    let mut config = member(&dir);
    config.id = "someone-else".into();
    let refused = follower(&config, config.local(config.bind), Vec::new())
        .map(|_| ())
        .unwrap_err();
    assert!(refused.contains("names node ["), "{refused}");
    std::fs::write(dir.0.join("manifest.st"), b"garbage").unwrap();
    let refused = follower(&config, config.local(config.bind), Vec::new())
        .map(|_| ())
        .unwrap_err();
    assert!(
        refused.starts_with("the cluster-manager state in "),
        "{refused}"
    );
}

#[test]
fn a_failed_write_is_refused_as_an_illegal_state() {
    let dir = Scratch::new("fail");
    let config = member(&dir);
    let mut voter = config
        .manager
        .unwrap()
        .open("prod", || unreachable!())
        .unwrap();
    std::fs::remove_file(dir.0.join("manifest.st")).unwrap();
    std::fs::create_dir(dir.0.join("manifest.st")).unwrap();
    std::fs::write(dir.0.join("manifest.st").join("x"), b"x").unwrap();
    let refused = voter.store_term(3).unwrap_err();
    assert_eq!(refused.kind, RejectionKind::IllegalState);
    assert!(
        refused.message.contains("manifest.st"),
        "{}",
        refused.message
    );
}

#[test]
fn the_applier_stores_through_its_voter() {
    use oss_stock_coordination::Applier;
    use oss_stock_coordination::wire::Publication;

    let dir = Scratch::new("applier");
    let config = member(&dir);
    let eligible = config.manager.clone().unwrap();
    let voter = eligible.open("prod", || unreachable!()).unwrap();
    let mut applier =
        super::super::applier::StateApplier::new(oss_stock_cluster_state::customs::registry())
            .with_voter(voter);
    applier.store_pending().unwrap();
    applier.store_term(4).unwrap();
    let mut state = oss_stock_manager::disk::empty_state("prod");
    state.version = 3;
    state.metadata.coordination.term = 4;
    state.metadata.cluster_uuid = "c-2".into();
    let customs = oss_stock_cluster_state::customs::registry();
    let ctx =
        oss_stock_cluster_state::WireCtx::new(oss_transport::version::WireVersion::SHELL, &customs)
            .unwrap();
    let mut bytes = Vec::new();
    state
        .write(
            &mut oss_transport::stream::Output::new(&mut bytes, 1 << 20),
            &ctx,
        )
        .unwrap();
    applier.read(&Publication::full(&bytes)).unwrap();
    applier.store_pending().unwrap();
    applier.accept();
    applier.store_commit(4, 3).unwrap();
    drop(applier);
    let voter = eligible.open("prod", || unreachable!()).unwrap();
    assert_eq!(voter.term(), 4);
    let accepted = voter.accepted();
    assert_eq!(
        (
            accepted.term,
            accepted.version,
            accepted.cluster_uuid.as_str()
        ),
        (4, 3, "c-2")
    );
    assert!(accepted.cluster_uuid_committed);
}

#[test]
fn a_member_that_does_not_vote_stores_nothing() {
    use oss_stock_coordination::Applier;
    let mut applier =
        super::super::applier::StateApplier::new(oss_stock_cluster_state::customs::registry());
    applier.store_term(9).unwrap();
    applier.store_pending().unwrap();
    applier.store_commit(9, 1).unwrap();
}

#[test]
fn one_process_holds_a_state_directory() {
    let dir = Scratch::new("lock");
    let held = DirFiles::open(&dir.0).unwrap();
    let refused = DirFiles::open(&dir.0).unwrap_err();
    assert!(
        refused.ends_with("is held by another process: one node keeps one state"),
        "{refused}"
    );
    drop(held);
    DirFiles::open(&dir.0).unwrap();
}

#[test]
fn only_an_eligible_member_takes_joins_and_shard_reports() {
    let (events, _inbox) = std::sync::mpsc::sync_channel(1);
    let eligible = super::super::handlers::handlers(&events, 1024, true);
    let other = super::super::handlers::handlers(&events, 1024, false);
    for action in [
        oss_stock_coordination::actions::JOIN,
        oss_stock_wire::cluster_shard::actions::STARTED,
        oss_stock_wire::cluster_shard::actions::FAILURE,
        oss_stock_wire::mapping::actions::AUTO_PUT,
        oss_stock_wire::cluster_tasks::actions::PENDING,
        oss_stock_wire::index_delete::ACTION,
    ] {
        assert!(eligible.contains_key(action), "{action}");
        assert!(!other.contains_key(action), "{action}");
    }
    assert_eq!(eligible.len(), other.len() + 5);
}
