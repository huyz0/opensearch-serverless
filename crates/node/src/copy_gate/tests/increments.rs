//! docs/specs/ebs-copy-confirm AC-32: whole lists and increments.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

// docs/specs/ebs-copy-confirm AC-32
#[test]
fn ac32_a_holder_that_confirmed_gets_increments() {
    let link = Scripted::confirming();
    let gate = gate(&link, Mode::Enforce);
    assert_eq!(ask(&gate, 10, &["_0.cfs", "_0.si"]), GateVerdict::Enough);
    assert_eq!(
        ask(&gate, 11, &["_0.cfs", "_0.si", "_1.cfs"]),
        GateVerdict::Enough
    );
    assert_eq!(
        ask(&gate, 12, &["_0.cfs", "_0.si", "_1.cfs"]),
        GateVerdict::Enough
    );
    let sent = link.sent();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[1].1.base, Some((3, 10)));
    assert_eq!(sent[1].1.files.len(), 1, "only the new extent");
    assert!(sent[1].1.files[0].key.ends_with("_1.cfs"));
    assert_eq!(sent[2].1.base, Some((3, 11)));
    assert!(
        sent[2].1.files.is_empty(),
        "nothing new: the set moves keys"
    );
    // The same key again: over itself, so a holder that lost the set says so.
    assert_eq!(
        ask(&gate, 12, &["_0.cfs", "_0.si", "_1.cfs"]),
        GateVerdict::Enough
    );
    let again = link.sent().pop().expect("sent").1;
    assert_eq!(
        (again.generation, again.base, again.files.len()),
        (12, Some((3, 12)), 0)
    );
    // A merge that drops a file: the whole list.
    assert_eq!(ask(&gate, 13, &["_2.cfs"]), GateVerdict::Enough);
    let last = link.sent().pop().expect("sent").1;
    assert_eq!((last.base, last.files.len()), (None, 1));
}

// docs/specs/ebs-copy-confirm AC-32
#[test]
fn ac32_need_whole_and_a_restarted_holder_get_the_whole_list() {
    let link = Scripted::new(Box::new(|lease, request| {
        if request.base.is_some() {
            return Ok(CopyConfirmResponse::Refused(Refusal::NeedWhole));
        }
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        })
    }));
    let (gates, leases) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    assert_eq!(ask(&gate, 11, &["_0.cfs", "_1.cfs"]), GateVerdict::Enough);
    let sent = link.sent();
    assert_eq!(sent.len(), 3, "increment refused, then the whole list");
    assert_eq!((sent[2].1.base, sent[2].1.files.len()), (None, 2));
    // The holder restarts: its lease names a new process.
    let holder = sent[0].0.clone();
    let mut restarted = fleet();
    for l in &mut restarted {
        if l.node_id == holder {
            *l = lease(&holder, "e-new", l.zone().unwrap_or("x"));
        }
    }
    *leases.0.lock().expect("leases") = restarted.into();
    assert_eq!(
        ask(&gate, 12, &["_0.cfs", "_1.cfs", "_2.cfs"]),
        GateVerdict::Enough
    );
    let last = link.sent().pop().expect("sent").1;
    assert_eq!(
        (last.base, last.files.len()),
        (None, 3),
        "whole after a restart"
    );
}

// docs/specs/ebs-copy-confirm AC-32
#[test]
fn ac32_plan_and_the_remembered_bound() {
    let all: Arc<[CopyFile]> = vec![file("a"), file("b")].into();
    let held = Remembered {
        key: (3, 10),
        ephemeral: "e".to_owned(),
        files: vec![file("a")].into(),
    };
    assert_eq!(plan(None, "e", (3, 11), &all), Plan::Whole(all.to_vec()));
    assert_eq!(
        plan(Some(&held), "e2", (3, 11), &all),
        Plan::Whole(all.to_vec())
    );
    assert_eq!(
        plan(Some(&held), "e", (3, 11), &all),
        Plan::Over((3, 10), vec![file("b")])
    );
    assert_eq!(
        plan(Some(&held), "e", (3, 10), &all),
        Plan::Over((3, 10), vec![file("b")])
    );
    assert_eq!(
        plan(Some(&held), "e", (3, 9), &all),
        Plan::Whole(all.to_vec()),
        "older"
    );
    let full = Remembered {
        files: Arc::clone(&all),
        ..held.clone()
    };
    assert_eq!(
        plan(Some(&full), "e", (3, 10), &all),
        Plan::Over((3, 10), Vec::new())
    );
    let link = Scripted::confirming();
    let gate = gate(&link, Mode::Enforce);
    for n in 0..20 {
        gate.remember(&format!("n{n}"), held.clone());
    }
    let most = gate.gates.config().rule.max_asked() * 2;
    let state = gate.state();
    assert_eq!(state.remembered.len(), most);
    assert_eq!(
        state.remembered.last().map(|(n, _)| n.as_str()),
        Some("n19")
    );
}

// docs/specs/ebs-copy-confirm AC-32
#[test]
fn ac32_a_holder_that_lost_its_set_at_the_same_key_gets_the_whole_list() {
    // The holder keeps sets by key; the second ask at key 10 finds none.
    let held: Arc<Mutex<Vec<(u64, u64)>>> = Arc::default();
    let sets = Arc::clone(&held);
    let link = Scripted::new(Box::new(move |lease, request| {
        let mut sets = sets.lock().expect("sets");
        if let Some(base) = request.base
            && !sets.contains(&base)
        {
            return Ok(CopyConfirmResponse::Refused(Refusal::NeedWhole));
        }
        sets.push((request.term, request.generation));
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        })
    }));
    let gate = gate(&link, Mode::Enforce);
    assert_eq!(ask(&gate, 10, &["_0.cfs", "_0.si"]), GateVerdict::Enough);
    held.lock().expect("sets").clear();
    assert_eq!(ask(&gate, 10, &["_0.cfs", "_0.si"]), GateVerdict::Enough);
    let sent = link.sent();
    assert_eq!(sent[1].1.base, Some((3, 10)), "asked over itself");
    assert_eq!(
        (sent[2].1.base, sent[2].1.files.len()),
        (None, 2),
        "then whole"
    );
}

// docs/specs/ebs-copy-confirm AC-32
#[test]
fn ac32_a_holder_that_confirmed_only_some_parts_is_not_remembered() {
    let calls = AtomicUsize::new(0);
    let link = Scripted::new(Box::new(move |lease, _| {
        if calls.fetch_add(1, Ordering::SeqCst) == 1 {
            return Ok(CopyConfirmResponse::Refused(Refusal::Busy));
        }
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        })
    }));
    let gate = gate(&link, Mode::Enforce);
    let names: Vec<&'static str> = (0..300)
        .map(|i| &*Box::leak(format!("_{i}.cfs").into_boxed_str()))
        .collect();
    ask(&gate, 10, &names);
    let first = link.sent()[0].0.clone();
    assert!(
        gate.state().remembered.iter().all(|(n, _)| *n != first),
        "a holder whose second part was refused is not remembered"
    );
}

// docs/specs/ebs-copy-confirm AC-31
#[test]
fn ac31_a_rule_the_writer_meets_alone_asks_nobody_and_is_enough() {
    let link = Scripted::confirming();
    let leases = Arc::new(Fixed(Mutex::new(vec![lease("w", "e-w", "a")].into())));
    let gates = CopyGates::with_clock(
        "w",
        "",
        Arc::clone(&leases) as Arc<dyn Leases>,
        Arc::clone(&link) as Arc<dyn ConfirmLink>,
        GateConfig {
            mode: Mode::Enforce,
            rule: CopyRule::new(1, 1).expect("rule"),
            deadline: LONG,
            rate: 0,
            spare: 0,
        },
        Box::new(|| NOW),
    );
    let gate = gates.for_shard("logs", "u1", 0);
    assert!(gate.ready());
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    assert!(link.sent().is_empty(), "nobody asked");
}

// docs/specs/ebs-accept (EA-ii-d review): a holder's pins add an increment
// at the same key to the set kept there.
#[test]
fn a_file_merged_away_between_two_asks_of_one_commit_sends_the_next_whole() {
    let link = Scripted::confirming();
    let gate = gate(&link, Mode::Enforce);
    assert_eq!(ask(&gate, 10, &["_0.cfs", "_0.si"]), GateVerdict::Enough);
    assert_eq!(ask(&gate, 10, &["_1.cfs", "_1.si"]), GateVerdict::Enough);
    let sent = link.sent();
    let (holder, again) = sent.last().expect("sent");
    assert_eq!((again.base, again.files.len()), (Some((3, 10)), 2));
    assert_eq!(
        ask(&gate, 11, &["_1.cfs", "_1.si", "_2.cfs"]),
        GateVerdict::Enough
    );
    let next = link
        .sent()
        .into_iter()
        .rev()
        .find(|(node, _)| node == holder)
        .expect("asked")
        .1;
    assert_eq!((next.base, next.files.len()), (None, 3), "a new set");
}
