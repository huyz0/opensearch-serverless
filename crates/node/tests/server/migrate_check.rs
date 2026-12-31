//! docs/specs/index-migration: the count a run checks inside its fence
//! before the cutover, on one writer: equal counts cut over; an extra
//! target document or a lost one fails the run with nothing cut over; a
//! count that cannot be made tries the fence again and then fails; and the
//! answers a target shard's holder gives another node.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use oss_node::writer::migrate::count::{Check, CountHandler, MatchCounter};
use oss_node::writer::migrate::run::Ran;
use oss_node::writer::migrate::sink::{RoleSink, Sink};
use oss_transport::actions::migrate::{CountRequest, CountResponse};
use oss_transport::actions::tail::ShardRef;
use oss_writer::bulk::{IdGenerator, Kind as OpKind, Op};

use super::migrate_guard::{A, B, bulk, info, op_in, role, tenant_a};
use super::migrate_run::{Hooks, kinds, load, plan};

fn far() -> Instant {
    Instant::now()
        .checked_add(Duration::from_secs(30))
        .expect("a deadline")
}

/// The count of the documents of tenant a, over the sources' mapping.
pub(super) fn tenant_a_count() -> oss_reader::subset_count::MatchCount {
    let mapping =
        oss_reader::mapping::Mapping::from_json(r#"{"properties":{"tenant":{"type":"keyword"}}}"#)
            .expect("mapping");
    oss_reader::subset_count::MatchCount::new(r#"{"term":{"tenant":"a"}}"#, mapping).expect("query")
}

#[test]
fn a_checked_subset_run_counts_both_sides_equal_and_cuts_over() {
    let role = role();
    load(&role);
    let src = info("src3");
    let dst = info("dst");
    let subset = tenant_a();
    let kinds = kinds();
    let count = tenant_a_count();
    let counter = |r: &oss_writer::index::DirectoryReader| count.count(r);
    let mut plan = plan(&src, Some(&subset), &kinds, Duration::from_secs(30));
    plan.check = Some(Check {
        generation: None,
        target: &dst,
        matching: Some(&counter as &MatchCounter<'_>),
    });
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let ran = role.migrate_run(&plan, &mut sink, &hooks).expect("runs");
    assert!(matches!(ran, Ran::CutOver { copied: 30, .. }), "{ran:?}");
    assert_eq!(hooks.cutovers.get(), 1);
    assert_eq!(role.migrate_count_target(&dst, far(), true), Ok(15));
}

#[test]
fn a_target_holding_more_than_the_source_moved_fails_the_check_and_cuts_nothing_over() {
    let role = role();
    load(&role);
    // A document the source never held, written to the target directly.
    assert_eq!(
        bulk(&role, &[op_in("dst", OpKind::Index, "stray", A)]),
        [201]
    );
    let src = info("src3");
    let dst = info("dst");
    let subset = tenant_a();
    let kinds = kinds();
    let count = tenant_a_count();
    let counter = |r: &oss_writer::index::DirectoryReader| count.count(r);
    let mut plan = plan(&src, Some(&subset), &kinds, Duration::from_secs(30));
    plan.check = Some(Check {
        generation: None,
        target: &dst,
        matching: Some(&counter as &MatchCounter<'_>),
    });
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let err = role
        .migrate_run(&plan, &mut sink, &hooks)
        .expect_err("refused");
    assert!(
        err.contains("has 15 documents") && err.contains("holds 16"),
        "{err}"
    );
    assert_eq!(hooks.cutovers.get(), 0, "nothing cut over");
    assert!(
        !role.migration_holds("src3-uuid"),
        "the source is not guarded"
    );
}

#[test]
fn a_checked_whole_run_counts_every_live_document() {
    let role = role();
    load(&role);
    // A deleted source document is not moved, and not counted.
    assert_eq!(
        bulk(&role, &[op_in("src3", OpKind::Delete, "d1", B)]),
        [200]
    );
    let src = info("src3");
    let dst = info("dst");
    let kinds = HashMap::new();
    let mut plan = plan(&src, None, &kinds, Duration::from_secs(30));
    plan.check = Some(Check {
        generation: None,
        target: &dst,
        matching: None,
    });
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let ran = role.migrate_run(&plan, &mut sink, &hooks).expect("runs");
    assert!(matches!(ran, Ran::CutOver { .. }), "{ran:?}");
    assert_eq!(role.migrate_count_target(&dst, far(), true), Ok(29));
}

/// A sink that drops the operation on `id`, as a lost write would.
struct Losing<'a> {
    inner: RoleSink<'a>,
    id: &'a str,
}

impl Sink for Losing<'_> {
    fn write(&mut self, ops: &[Op]) -> Result<(), String> {
        let kept: Vec<Op> = ops
            .iter()
            .filter(|o| o.action.id.as_deref() != Some(self.id))
            .cloned()
            .collect();
        self.inner.write(&kept)
    }

    fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.inner.set_deadline(deadline);
    }
}

#[test]
fn a_document_lost_on_its_way_to_the_target_fails_the_check() {
    let role = role();
    load(&role);
    let src = info("src3");
    let dst = info("dst");
    let subset = tenant_a();
    let kinds = kinds();
    let count = tenant_a_count();
    let counter = |r: &oss_writer::index::DirectoryReader| count.count(r);
    let mut plan = plan(&src, Some(&subset), &kinds, Duration::from_secs(30));
    plan.check = Some(Check {
        generation: None,
        target: &dst,
        matching: Some(&counter as &MatchCounter<'_>),
    });
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = Losing {
        inner: RoleSink::new(&role, &mut ids),
        id: "d4",
    };
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let err = role
        .migrate_run(&plan, &mut sink, &hooks)
        .expect_err("refused");
    assert!(
        err.contains("has 15 documents") && err.contains("holds 14"),
        "{err}"
    );
    assert_eq!(hooks.cutovers.get(), 0);
}

#[test]
fn a_count_that_cannot_be_made_tries_the_fence_again_then_fails_naming_why() {
    let role = role();
    load(&role);
    let src = info("src3");
    // A target this node does not know: no shard of it can be counted.
    let mut gone = info("dst");
    gone.uuid = "gone-uuid".to_owned();
    gone.name = "gone".to_owned();
    let kinds = HashMap::new();
    let mut plan = plan(&src, None, &kinds, Duration::from_secs(30));
    plan.check = Some(Check {
        generation: None,
        target: &gone,
        matching: None,
    });
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    let ok = || Ok(());
    let hooks = Hooks::new(&ok);
    let err = role
        .migrate_run(&plan, &mut sink, &hooks)
        .expect_err("refused");
    assert!(
        err.contains("the last of 2 tries") && err.contains("gone"),
        "{err}"
    );
    assert_eq!(hooks.cutovers.get(), 0);
}

#[test]
fn a_holder_counts_its_shard_and_refuses_what_it_cannot_count() {
    let role = std::sync::Arc::new(role());
    load(&role);
    let handler = CountHandler::new(std::sync::Arc::clone(&role));
    let ask = |name: &str, uuid: &str, shard: i32, open: bool| {
        handler.answer(&CountRequest {
            parent: oss_transport::stream::TaskId::default(),
            shard: ShardRef {
                index_name: name.to_owned(),
                index_uuid: uuid.to_owned(),
                shard,
            },
            open,
        })
    };
    let mut total = 0;
    for shard in 0..3 {
        match ask("src3", "src3-uuid", shard, true) {
            CountResponse::Counted(n) => total += n,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(total, 30);
    let refused = |r: CountResponse, want: &str| match r {
        CountResponse::Refused(why) => assert!(why.contains(want), "{why}"),
        other => panic!("{other:?}"),
    };
    refused(ask("src3", "src3-uuid", -1, true), "negative");
    refused(
        ask("src3", "other-uuid", 0, true),
        "no index [src3] of uuid [other-uuid]",
    );
    refused(ask("nope", "nope-uuid", 0, true), "no index [nope]");
    // `dst` is held here, empty: counted with or without `open`.
    assert_eq!(ask("dst", "dst-uuid", 0, false), CountResponse::Counted(0));
    assert_eq!(ask("dst", "dst-uuid", 0, true), CountResponse::Counted(0));
}

#[test]
fn a_holder_answers_a_count_over_the_wire_and_refuses_one_it_cannot_read() {
    use oss_transport::frame::VariableHeader;
    use oss_transport::server::{Handler, Request};
    use oss_transport::stream::{Input, Output};
    use oss_transport::version::WireVersion;

    let handler = CountHandler::new(role());
    let variable = VariableHeader::default();
    let ask = |message: &[u8]| {
        let request = Request {
            action: "internal:migrate/count",
            variable: &variable,
            message,
            version: WireVersion::SHELL,
        };
        let mut sink = Vec::new();
        handler
            .handle(&request, &mut Output::new(&mut sink, 1 << 16))
            .map(|()| sink)
    };
    let mut message = Vec::new();
    CountRequest {
        parent: oss_transport::stream::TaskId::default(),
        shard: ShardRef {
            index_name: "dst".to_owned(),
            index_uuid: "dst-uuid".to_owned(),
            shard: 0,
        },
        open: false,
    }
    .write(&mut Output::new(&mut message, 1 << 16))
    .expect("writes");
    let answer = ask(&message).expect("answered");
    let read = CountResponse::read(&mut Input::new(&answer)).expect("reads");
    assert_eq!(read, CountResponse::Counted(0));
    // Cut short: not a request.
    let refused = ask(&message[..message.len() - 1]).expect_err("refused");
    assert!(
        format!("{refused:?}").contains("bad count request"),
        "{refused:?}"
    );
}
