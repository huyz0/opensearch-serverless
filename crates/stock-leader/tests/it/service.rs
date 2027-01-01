use oss_stock_cluster_state::ClusterState;
use oss_stock_leader::{
    BatchResult, ManagerService, NextState, Priority, Queued, Step, TaskExecutors, TaskFailure,
};

use crate::support::state;

/// Tasks name what they do: `"refuse"` is refused, `"noop"` changes
/// nothing, `"meta"` changes the metadata, `"route"` the routing, `"short"`
/// gets no outcome; the executor records each batch it ran.
#[derive(Default)]
struct Executors {
    ran: Vec<(&'static str, Vec<&'static str>)>,
}

impl TaskExecutors<&'static str, &'static str> for Executors {
    fn execute(
        &mut self,
        key: &&'static str,
        state: &ClusterState,
        tasks: &[Queued<&'static str>],
    ) -> BatchResult {
        self.ran.push((key, tasks.iter().map(|t| t.task).collect()));
        let mut next = state.clone();
        let (mut routing_changed, mut metadata_changed) = (false, false);
        let mut outcomes = Vec::new();
        for task in tasks {
            match task.task {
                "refuse" => outcomes.push(Err(TaskFailure::Refused("no".to_owned()))),
                "short" => {}
                "meta" => {
                    metadata_changed = true;
                    next.metadata.cluster_uuid = "changed".to_owned();
                    outcomes.push(Ok(()));
                }
                "route" => {
                    routing_changed = true;
                    outcomes.push(Ok(()));
                }
                _ => outcomes.push(Ok(())),
            }
        }
        let changed = routing_changed || metadata_changed;
        BatchResult {
            state: changed.then_some(NextState {
                state: next,
                routing_changed,
                metadata_changed,
            }),
            outcomes,
        }
    }
}

fn service() -> ManagerService<&'static str, &'static str> {
    let mut drawn = 0;
    ManagerService::new(
        10,
        Box::new(move || {
            drawn += 1;
            format!("new-{drawn}")
        }),
    )
}

fn outcomes(
    done: Vec<(Queued<&'static str>, Result<(), TaskFailure>)>,
) -> Vec<(&'static str, Result<(), TaskFailure>)> {
    done.into_iter().map(|(t, r)| (t.task, r)).collect()
}

#[test]
fn a_batch_that_changes_nothing_ends_at_once_with_each_outcome() {
    let mut service = service();
    let mut executors = Executors::default();
    service.became_leader();
    assert!(service.is_leading());
    service
        .submit(
            "k",
            Priority::Normal,
            "s",
            vec!["noop", "refuse", "short"],
            0,
            None,
        )
        .unwrap();
    let Step::Done(done) = service.run_next(&state(5), &mut executors, 0) else {
        panic!("expected done");
    };
    assert_eq!(
        outcomes(done),
        vec![
            ("noop", Ok(())),
            ("refuse", Err(TaskFailure::Refused("no".to_owned()))),
            (
                "short",
                Err(TaskFailure::Refused(
                    "the executor gave no outcome for this task".to_owned()
                ))
            ),
        ]
    );
    assert!(!service.is_publishing());
    assert!(service.pending(0).is_empty());
    assert_eq!(service.run_next(&state(5), &mut executors, 0), Step::Idle);
}

#[test]
fn a_changed_state_is_patched_published_and_its_tasks_wait_for_the_commit() {
    let mut service = service();
    let mut executors = Executors::default();
    service.became_leader();
    service
        .submit("k", Priority::Normal, "s", vec!["meta", "refuse"], 0, None)
        .unwrap();
    service
        .submit("j", Priority::Normal, "s", vec!["noop"], 0, None)
        .unwrap();
    assert_eq!(service.load(7), (2, 7), "two runs, the oldest 7 ms old");
    let Step::Publish {
        state: published,
        refused,
    } = service.run_next(&state(5), &mut executors, 0)
    else {
        panic!("expected a publication");
    };
    // A refused task is told at once, not after the commit.
    let refused: Vec<_> = refused.into_iter().map(|(t, f)| (t.task, f)).collect();
    assert_eq!(
        refused,
        vec![("refuse", TaskFailure::Refused("no".to_owned()))]
    );
    assert_eq!(published.version, 6);
    assert_eq!(published.state_uuid, "new-1");
    assert_eq!(published.metadata.version, 101);
    assert_eq!(published.routing_table.version, 200);
    assert_eq!(published.metadata.cluster_uuid, "changed");
    assert!(service.is_publishing());
    // Nothing else runs while the publication is in flight; it shows as executing.
    assert_eq!(service.run_next(&published, &mut executors, 0), Step::Idle);
    assert!(service.pending(0)[0].executing);
    // A report for another version is ignored.
    assert!(service.published(7, Ok(())).is_none());
    let ended = service.published(6, Ok(())).unwrap();
    assert_eq!(ended.key, "k");
    assert_eq!(outcomes(ended.outcomes), vec![("meta", Ok(()))]);
    assert!(!service.is_publishing());
    assert!(matches!(
        service.run_next(&published, &mut executors, 0),
        Step::Done(_)
    ));
    assert_eq!(
        executors.ran,
        vec![("k", vec!["meta", "refuse"]), ("j", vec!["noop"])]
    );
}

#[test]
fn routing_moves_its_own_version_and_a_failed_publication_fails_the_tasks_it_carried() {
    let mut service = service();
    let mut executors = Executors::default();
    service.became_leader();
    service
        .submit(
            "k",
            Priority::Normal,
            "s",
            vec!["route", "refuse", "noop"],
            0,
            None,
        )
        .unwrap();
    let Step::Publish {
        state: published,
        refused,
    } = service.run_next(&state(5), &mut executors, 0)
    else {
        panic!("expected a publication");
    };
    assert_eq!(refused.len(), 1);
    assert_eq!(
        (
            published.version,
            published.routing_table.version,
            published.metadata.version
        ),
        (6, 201, 100)
    );
    let failed = TaskFailure::FailedToCommit("publication failed".to_owned());
    // Only the tasks the executor took fail on the commit; the refused one was told.
    let ended = service
        .published(6, Err("publication failed".to_owned()))
        .unwrap();
    assert_eq!(
        outcomes(ended.outcomes),
        vec![("route", Err(failed.clone())), ("noop", Err(failed))]
    );
    assert!(service.pending(0).is_empty());
}

#[test]
fn a_node_not_leading_runs_nothing_and_stepping_down_fails_the_queue() {
    let mut service = service();
    let mut executors = Executors::default();
    service
        .submit("k", Priority::Normal, "s", vec!["meta"], 0, None)
        .unwrap();
    let Step::Done(done) = service.run_next(&state(5), &mut executors, 0) else {
        panic!("expected done");
    };
    assert_eq!(
        outcomes(done),
        vec![("meta", Err(TaskFailure::NotClusterManager))]
    );
    assert!(executors.ran.is_empty());

    service.became_leader();
    service
        .submit("k", Priority::Normal, "s", vec!["meta"], 0, None)
        .unwrap();
    service
        .submit("k", Priority::Normal, "s", vec!["noop"], 0, None)
        .unwrap();
    service
        .submit("j", Priority::Low, "s", vec!["route"], 0, None)
        .unwrap();
    let Step::Publish { .. } = service.run_next(&state(5), &mut executors, 0) else {
        panic!("expected a publication");
    };
    let failed: Vec<_> = service
        .stepped_down()
        .into_iter()
        .map(|(t, f)| (t.task, f))
        .collect();
    assert_eq!(failed, vec![("route", TaskFailure::NotClusterManager)]);
    assert!(!service.is_leading());
    // The publication in flight still ends through its report.
    assert_eq!(service.published(6, Ok(())).unwrap().outcomes.len(), 2);
}

#[test]
fn queued_tasks_time_out_with_their_time_out() {
    let mut service = service();
    service.became_leader();
    service
        .submit("k", Priority::Normal, "s", vec!["noop"], 0, Some(30))
        .unwrap();
    service
        .submit("j", Priority::Normal, "s", vec!["noop"], 0, None)
        .unwrap();
    assert_eq!(service.next_deadline_ms(), Some(30));
    assert!(service.expire(29).is_empty());
    let expired: Vec<_> = service
        .expire(500)
        .into_iter()
        .map(|(t, f)| (t.task, f))
        .collect();
    assert_eq!(
        expired,
        vec![("noop", TaskFailure::TimedOut { timeout_ms: 30 })]
    );
    assert_eq!(service.pending(0).len(), 1);
}

#[test]
fn a_full_queue_refuses_through_the_service() {
    let mut service = service();
    service
        .submit("k", Priority::Normal, "s", vec!["noop"; 10], 0, None)
        .unwrap();
    assert!(
        service
            .submit("k", Priority::Normal, "s", vec!["noop"], 0, None)
            .is_err()
    );
}
