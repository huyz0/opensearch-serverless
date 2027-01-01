use oss_stock_leader::{Priority, SubmitError, TaskId, TaskQueue};

fn ids(tasks: &[oss_stock_leader::Queued<&'static str>]) -> Vec<&'static str> {
    tasks.iter().map(|t| t.task).collect()
}

#[test]
fn runs_come_up_by_priority_then_submission_and_take_every_task_of_their_key() {
    let mut queue: TaskQueue<&str, &str> = TaskQueue::new(100);
    queue
        .submit(
            "mapping",
            Priority::Normal,
            "put-mapping [a]",
            vec!["a"],
            0,
            None,
        )
        .unwrap();
    queue
        .submit(
            "shard-started",
            Priority::Urgent,
            "shard-started",
            vec!["s1"],
            1,
            None,
        )
        .unwrap();
    queue
        .submit(
            "mapping",
            Priority::High,
            "put-mapping [b]",
            vec!["b", "c"],
            2,
            None,
        )
        .unwrap();
    queue
        .submit(
            "shard-started",
            Priority::Urgent,
            "shard-started",
            vec!["s2"],
            3,
            None,
        )
        .unwrap();
    assert_eq!(queue.len(), 5);
    assert!(!queue.is_empty());

    // The urgent run takes both shard-started tasks, its own and the later one.
    let batch = queue.next_batch(0).unwrap();
    assert_eq!(
        (batch.key, batch.source.as_str()),
        ("shard-started", "shard-started")
    );
    assert_eq!(ids(&batch.tasks), vec!["s1", "s2"]);
    queue.finished();
    // The high run of `mapping` takes the earlier normal task too, in submission order.
    let batch = queue.next_batch(0).unwrap();
    assert_eq!(batch.source, "put-mapping [b]");
    assert_eq!(ids(&batch.tasks), vec!["a", "b", "c"]);
    assert_eq!(batch.tasks[0].priority, Priority::Normal);
    queue.finished();
    // The runs left behind hold nothing and are skipped.
    assert!(queue.next_batch(0).is_none());
    assert!(queue.is_empty());
}

#[test]
fn a_submission_gets_ids_in_order_and_an_empty_one_is_refused() {
    let mut queue: TaskQueue<&str, &str> = TaskQueue::new(10);
    let first = queue
        .submit("k", Priority::Low, "s", vec!["x", "y"], 0, None)
        .unwrap();
    let second = queue
        .submit("k", Priority::Low, "s", vec!["z"], 0, None)
        .unwrap();
    assert_eq!(first, vec![TaskId(0), TaskId(1)]);
    assert_eq!(second, vec![TaskId(2)]);
    assert_eq!(
        queue.submit("k", Priority::Low, "s", vec![], 0, None),
        Err(SubmitError::Empty)
    );
    assert_eq!(queue.len(), 3);
}

#[test]
fn the_queue_refuses_a_submission_past_its_bound_whole() {
    let mut queue: TaskQueue<&str, &str> = TaskQueue::new(3);
    queue
        .submit("k", Priority::Normal, "s", vec!["a", "b"], 0, None)
        .unwrap();
    let refused = queue.submit("k", Priority::Normal, "s", vec!["c", "d"], 0, None);
    assert_eq!(
        refused,
        Err(SubmitError::Full {
            queued: 2,
            limit: 3
        })
    );
    assert_eq!(
        refused.unwrap_err().to_string(),
        "the cluster manager's task queue holds 2 tasks, at its limit of 3"
    );
    assert_eq!(queue.len(), 2);
    queue
        .submit("k", Priority::Normal, "s", vec!["c"], 0, None)
        .unwrap();
    assert_eq!(queue.len(), 3);
    // A batch handed out frees its room.
    let _ = queue.next_batch(0).unwrap();
    queue
        .submit("k", Priority::Normal, "s", vec!["d", "e", "f"], 0, None)
        .unwrap();
    assert_eq!(
        SubmitError::Empty.to_string(),
        "a submission must hold a task"
    );
}

#[test]
fn a_submission_expires_with_its_tasks_and_leaves_the_rest_of_its_key() {
    let mut queue: TaskQueue<&str, &str> = TaskQueue::new(10);
    queue
        .submit("k", Priority::Normal, "first", vec!["a"], 0, Some(100))
        .unwrap();
    queue
        .submit(
            "k",
            Priority::Normal,
            "second",
            vec!["b", "c"],
            50,
            Some(100),
        )
        .unwrap();
    queue
        .submit("k", Priority::Normal, "third", vec!["d"], 60, None)
        .unwrap();
    queue
        .submit("other", Priority::Normal, "other", vec!["o"], 0, Some(10))
        .unwrap();
    assert!(queue.expire(9).is_empty());
    let expired = queue.expire(100);
    assert_eq!(ids(&expired), vec!["a", "o"]);
    assert_eq!(queue.runs(), 2);
    assert_eq!(expired[0].timeout_ms, Some(100));
    assert_eq!(queue.len(), 3);
    let expired = queue.expire(150);
    assert_eq!(ids(&expired), vec!["b", "c"]);
    assert!(queue.expire(u64::MAX).is_empty());
    let batch = queue.next_batch(0).unwrap();
    assert_eq!(
        (batch.source.as_str(), ids(&batch.tasks)),
        ("third", vec!["d"])
    );
}

#[test]
fn a_task_taken_by_a_batch_never_expires() {
    let mut queue: TaskQueue<&str, &str> = TaskQueue::new(10);
    queue
        .submit("k", Priority::Normal, "first", vec!["a"], 0, None)
        .unwrap();
    queue
        .submit("k", Priority::Normal, "second", vec!["b"], 0, Some(5))
        .unwrap();
    let batch = queue.next_batch(0).unwrap();
    assert_eq!(ids(&batch.tasks), vec!["a", "b"]);
    assert!(queue.expire(10).is_empty());
}

#[test]
fn draining_removes_every_task_in_submission_order() {
    let mut queue: TaskQueue<&str, &str> = TaskQueue::new(10);
    queue
        .submit("x", Priority::Low, "s", vec!["a"], 0, None)
        .unwrap();
    queue
        .submit("y", Priority::Urgent, "s", vec!["b"], 0, None)
        .unwrap();
    queue
        .submit("x", Priority::High, "s", vec!["c"], 0, None)
        .unwrap();
    assert_eq!(ids(&queue.drain()), vec!["a", "b", "c"]);
    assert!(queue.is_empty());
    assert!(queue.next_batch(0).is_none());
    assert!(queue.pending(0).is_empty());
}

#[test]
fn pending_lists_the_executing_batch_then_runs_by_priority() {
    let mut queue: TaskQueue<&str, &str> = TaskQueue::new(10);
    queue
        .submit(
            "x",
            Priority::Normal,
            "create-index [a]",
            vec!["a"],
            10,
            None,
        )
        .unwrap();
    queue
        .submit("y", Priority::Urgent, "shard-failed", vec!["f"], 20, None)
        .unwrap();
    queue
        .submit(
            "x",
            Priority::Normal,
            "create-index [b]",
            vec!["b"],
            30,
            None,
        )
        .unwrap();
    queue
        .submit("z", Priority::Languid, "reroute", vec!["r"], 40, None)
        .unwrap();
    let rows = queue.pending(100);
    let shown: Vec<_> = rows
        .iter()
        .map(|r| {
            (
                r.insert_order,
                r.priority,
                r.source.as_str(),
                r.age_ms,
                r.executing,
                r.execution_ms,
            )
        })
        .collect();
    assert_eq!(
        shown,
        vec![
            (2, Priority::Urgent, "shard-failed", 80, false, 0),
            (1, Priority::Normal, "create-index [a]", 90, false, 0),
            (3, Priority::Normal, "create-index [b]", 70, false, 0),
            (4, Priority::Languid, "reroute", 60, false, 0),
        ]
    );
    let _ = queue.next_batch(100).unwrap();
    let rows = queue.pending(130);
    assert_eq!(
        (
            rows[0].insert_order,
            rows[0].source.as_str(),
            rows[0].executing,
            rows[0].execution_ms
        ),
        (2, "shard-failed", true, 30)
    );
    assert_eq!(rows.len(), 4);
    assert_eq!(
        queue.load(130),
        (4, 120),
        "the oldest still waiting, create-index [a] at 10"
    );
    queue.finished();
    // `x` runs next and takes both of its runs; neither is listed after.
    let _ = queue.next_batch(150).unwrap();
    let rows = queue.pending(200);
    let shown: Vec<_> = rows
        .iter()
        .map(|r| (r.insert_order, r.source.as_str(), r.executing))
        .collect();
    assert_eq!(
        shown,
        vec![(1, "create-index [a]", true), (4, "reroute", false)]
    );
    assert_eq!(
        queue.load(200),
        (2, 160),
        "the executing batch counts, not its wait"
    );
    queue.finished();
    assert_eq!(queue.pending(200).len(), 1);
    let _ = queue.next_batch(200).unwrap();
    queue.finished();
    assert_eq!(queue.load(200), (0, 0));
}

#[test]
fn runs_taken_with_their_key_leave_no_trace_behind() {
    let mut queue: TaskQueue<&str, &str> = TaskQueue::new(10);
    for round in 0..1000 {
        queue
            .submit("k", Priority::Languid, "low", vec!["l"], round, Some(5))
            .unwrap();
        queue
            .submit("k", Priority::Urgent, "high", vec!["h"], round, None)
            .unwrap();
        let batch = queue.next_batch(round).unwrap();
        assert_eq!(ids(&batch.tasks), vec!["l", "h"]);
        queue.finished();
        assert_eq!((queue.runs(), queue.len()), (0, 0));
        assert_eq!(queue.next_deadline_ms(), None);
    }
}

#[test]
fn the_next_deadline_is_the_earliest_queued_time_out() {
    let mut queue: TaskQueue<&str, &str> = TaskQueue::new(10);
    assert_eq!(queue.next_deadline_ms(), None);
    queue
        .submit("a", Priority::Normal, "s", vec!["a"], 10, Some(100))
        .unwrap();
    queue
        .submit("b", Priority::Normal, "s", vec!["b"], 20, Some(50))
        .unwrap();
    queue
        .submit("c", Priority::Normal, "s", vec!["c"], 0, None)
        .unwrap();
    assert_eq!(queue.next_deadline_ms(), Some(70));
    assert_eq!(ids(&queue.expire(70)), vec!["b"]);
    assert_eq!(queue.next_deadline_ms(), Some(110));
    assert_eq!(queue.runs(), 2);
}

#[test]
fn priorities_have_the_java_names_and_bytes() {
    let all = [
        (Priority::Immediate, "IMMEDIATE", 0),
        (Priority::Urgent, "URGENT", 1),
        (Priority::High, "HIGH", 2),
        (Priority::Normal, "NORMAL", 3),
        (Priority::Low, "LOW", 4),
        (Priority::Languid, "LANGUID", 5),
    ];
    for (priority, name, byte) in all {
        assert_eq!((priority.name(), priority.byte()), (name, byte));
    }
    assert!(Priority::Immediate < Priority::Urgent && Priority::Low < Priority::Languid);
}
