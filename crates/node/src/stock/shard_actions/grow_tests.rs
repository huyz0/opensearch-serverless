//! A shard bulk whose writes add fields: the writer stops at the first, the
//! fields go to the manager, and the bulk goes on from it (spec AC-18).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use oss_stock_wire::bulk::actions::BULK_SHARD_PRIMARY;
use oss_stock_wire::shard::ShardId;
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkOutcome, BulkRequest, BulkResponse, UNASSIGNED_SEQ_NO};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::Handlers;
use oss_writer::index::{DEFERRED_MARK, GROWTH_MARK};
use oss_writer::mapping::Mapping;

use super::grow::Grow;
use super::mapping_put::GrowError;
use super::tests::{call, index_item, items_of, message, primary_bulk, recorded_primary};
use super::{Copy, Member, SearchAsk, Searched, Shards, add};

/// How a scripted grower answers.
enum Then {
    Hold,
    Fail(GrowError),
    /// Answers held, yet the cluster's mapping still lacks the field.
    HoldNothing,
}

/// A writer gated on the cluster's mapping, as the member's shards are:
/// each source is `{"<field>":...}`, and a field neither this shard nor the
/// cluster maps stops the group.
struct Gated {
    copy: (ShardId, Copy),
    /// Field name to type, as the cluster maps it.
    cluster: Mutex<HashMap<String, &'static str>>,
    taken: Mutex<HashSet<String>>,
    sent: Mutex<Vec<Vec<String>>>,
    asked: Mutex<Vec<(String, String, Vec<String>)>>,
    script: Mutex<Vec<Then>>,
    /// Deferred with no stop before it, as no writer does.
    broken: bool,
    /// Applies the write after a stop, as no writer does.
    leaky: bool,
}

impl Gated {
    fn new(script: Vec<Then>) -> Arc<Self> {
        let (_, shard, allocation, term) = recorded_primary();
        Arc::new(Self {
            copy: (
                shard,
                Copy {
                    allocation_id: allocation,
                    primary: true,
                    primary_term: term,
                },
            ),
            cluster: Mutex::new(HashMap::from([("n".to_owned(), "long")])),
            taken: Mutex::new(HashSet::from(["n".to_owned()])),
            sent: Mutex::default(),
            asked: Mutex::default(),
            script: Mutex::new(script),
            broken: false,
            leaky: false,
        })
    }

    fn sent(&self) -> Vec<Vec<String>> {
        self.sent.lock().unwrap().clone()
    }

    fn asked(&self) -> Vec<(String, String, Vec<String>)> {
        self.asked.lock().unwrap().clone()
    }
}

fn field(source: &str) -> Option<String> {
    let rest = source.strip_prefix("{\"")?;
    Some(rest[..rest.find('"')?].to_owned())
}

fn outcome(id: &str, failure: Option<String>, seq_no: i64) -> BulkOutcome {
    BulkOutcome {
        id: id.to_owned(),
        failure,
        seq_no,
        primary_term: 1,
        version: 1,
        created: true,
        ..BulkOutcome::default()
    }
}

impl Shards for Gated {
    fn copy(&self, shard: &ShardId) -> Option<Copy> {
        (*shard == self.copy.0).then(|| self.copy.1.clone())
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        let ids = request.operations.iter().map(|op| op.id.clone()).collect();
        self.sent.lock().unwrap().push(ids);
        let cluster = self.cluster.lock().unwrap();
        let mut taken = self.taken.lock().unwrap();
        let mut deferring = self.broken;
        let mut outcomes = Vec::new();
        for op in &request.operations {
            if let Some(spoof) = op.source.strip_prefix("{\"conflict\":") {
                // A version conflict's words start with the id, a mark here.
                outcomes.push(BulkOutcome {
                    conflict: true,
                    ..outcome(
                        &op.id,
                        Some(format!("{}: version conflict", spoof.trim_end_matches('}'))),
                        -2,
                    )
                });
                continue;
            }
            if deferring && self.leaky {
                deferring = false;
            } else if deferring {
                outcomes.push(outcome(&op.id, Some(DEFERRED_MARK.to_owned()), -2));
                continue;
            }
            if let Some(f) = field(&op.source).filter(|f| !taken.contains(f)) {
                if cluster.contains_key(&f) {
                    taken.insert(f);
                } else {
                    deferring = true;
                    let update =
                        format!(r#"{GROWTH_MARK}{{"properties":{{"{f}":{{"type":"text"}}}}}}"#);
                    outcomes.push(outcome(&op.id, Some(update), UNASSIGNED_SEQ_NO));
                    continue;
                }
            }
            let seq_no = i64::try_from(outcomes.len()).unwrap();
            outcomes.push(outcome(&op.id, None, seq_no));
        }
        Ok(BulkResponse {
            owner_node_id: "gated".to_owned(),
            outcomes,
            refreshed: request.refresh,
        })
    }

    fn get(&self, _: &GetRequest) -> Result<GetResponse, RemoteException> {
        unreachable!("no get")
    }

    fn search(&self, _: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        unreachable!("no search")
    }
}

impl Grow for Gated {
    fn grow(
        &self,
        index: &str,
        uuid: &str,
        addition: &Mapping,
        _: Instant,
    ) -> Result<(), GrowError> {
        let names: Vec<String> = addition.leaves().into_iter().map(|(n, _)| n).collect();
        self.asked
            .lock()
            .unwrap()
            .push((index.to_owned(), uuid.to_owned(), names.clone()));
        let then = self.script.lock().unwrap().remove(0);
        let mut cluster = self.cluster.lock().unwrap();
        match then {
            Then::Hold => names.into_iter().for_each(|n| {
                cluster.insert(n, "text");
            }),
            Then::HoldNothing => {}
            Then::Fail(e) => return Err(e),
        }
        Ok(())
    }
}

fn handlers(gated: &Arc<Gated>, grow: bool) -> Handlers {
    let mut handlers = Handlers::new();
    let member = Member {
        grow: grow.then(|| Arc::clone(gated) as Arc<dyn Grow>),
        hop: None,
        ..Member::default()
    };
    add(&mut handlers, Arc::clone(gated) as Arc<dyn Shards>, member);
    handlers
}

/// Items `a` to `d`: a mapped field, a new one, a mapped one, a new one.
fn four() -> Vec<oss_stock_wire::bulk::DocWriteRequest> {
    vec![
        index_item("a", r#"{"n":1}"#, 0),
        index_item("b", r#"{"t":"x"}"#, 0),
        index_item("c", r#"{"n":2}"#, 0),
        index_item("d", r#"{"u":"y"}"#, 0),
    ]
}

/// Each item's failure kind and message, `None` for one written.
fn answered(gated: &Arc<Gated>, grow: bool) -> Vec<Option<(Option<ExceptionKind>, String)>> {
    let (body, _) = primary_bulk(four());
    let answer = call(&handlers(gated, grow), BULK_SHARD_PRIMARY, &body).expect("answered");
    items_of(&answer)
        .into_iter()
        .map(|item| {
            item.failure
                .map(|f| (f.cause.exception.kind.clone(), message(&f.cause.exception)))
        })
        .collect()
}

fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

#[test]
fn each_write_with_new_fields_grows_the_mapping_and_the_bulk_goes_on_from_it() {
    let gated = Gated::new(vec![Then::Hold, Then::Hold]);
    let answers = answered(&gated, true);
    assert!(answers.iter().all(Option::is_none), "{answers:?}");
    assert_eq!(
        gated.sent(),
        [
            ids(&["a", "b", "c", "d"]),
            ids(&["b", "c", "d"]),
            ids(&["d"])
        ],
        "resent from each stopped write, in order"
    );
    let (_, shard, ..) = recorded_primary();
    let asked = gated.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!(
        asked[0],
        (
            shard.index.name.clone(),
            shard.index.uuid.clone(),
            ids(&["t"])
        )
    );
    assert_eq!(asked[1].2, ids(&["u"]));
}

#[test]
fn a_bulk_whose_fields_are_mapped_is_sent_once_and_asks_nothing() {
    let gated = Gated::new(Vec::new());
    let (body, _) = primary_bulk(vec![
        index_item("a", r#"{"n":1}"#, 0),
        index_item("c", r#"{"n":2}"#, 0),
    ]);
    let answer = call(&handlers(&gated, true), BULK_SHARD_PRIMARY, &body).expect("answered");
    assert!(items_of(&answer).iter().all(|i| i.failure.is_none()));
    assert_eq!(gated.sent().len(), 1);
    assert!(gated.asked().is_empty());
}

#[test]
fn a_refused_update_fails_its_write_alone_with_the_grower_s_exception() {
    let refusal = RemoteException::status("mapper [t] cannot be changed", "BAD_REQUEST");
    let gated = Gated::new(vec![
        Then::Fail(GrowError::Refused(refusal.clone())),
        Then::Fail(GrowError::NoManager(None)),
    ]);
    let answers = answered(&gated, true);
    assert!(answers[0].is_none() && answers[2].is_none(), "{answers:?}");
    assert_eq!(answers[1].as_ref().unwrap().1, message(&refusal));
    assert_eq!(
        answers[3].as_ref().unwrap().0,
        Some(ExceptionKind::OpenSearch(3)),
        "ClusterManagerNotDiscoveredException"
    );
    assert_eq!(
        gated.sent(),
        [ids(&["a", "b", "c", "d"]), ids(&["c", "d"])],
        "the write after a refused one is sent on"
    );
}

#[test]
fn a_write_stopped_again_after_its_fields_were_held_fails_with_mapper_exception() {
    let gated = Gated::new(vec![Then::HoldNothing, Then::Hold]);
    let answers = answered(&gated, true);
    let (kind, why) = answers[1].clone().expect("failed");
    assert_eq!(kind, Some(ExceptionKind::OpenSearch(37)), "MapperException");
    assert!(why.contains("still lacks"), "{why}");
    assert!(answers[0].is_none() && answers[2].is_none() && answers[3].is_none());
    assert_eq!(gated.asked().len(), 2, "the field is asked for once");
    assert_eq!(
        gated.sent(),
        [
            ids(&["a", "b", "c", "d"]),
            ids(&["b", "c", "d"]),
            ids(&["c", "d"]),
            ids(&["d"])
        ]
    );
}

#[test]
fn a_conflict_on_an_id_that_reads_as_a_mark_is_a_conflict() {
    let gated = Gated::new(Vec::new());
    let spoofs = [
        format!("{{\"conflict\":{DEFERRED_MARK}}}"),
        format!("{{\"conflict\":{GROWTH_MARK}{{}}}}"),
    ];
    let (body, _) = primary_bulk(vec![
        index_item("a", &spoofs[0], 0),
        index_item("b", &spoofs[1], 0),
        index_item("c", r#"{"n":2}"#, 0),
    ]);
    let answer = call(&handlers(&gated, true), BULK_SHARD_PRIMARY, &body).expect("answered");
    let items = items_of(&answer);
    for item in &items[..2] {
        let cause = &item.failure.as_ref().expect("failed").cause.exception;
        assert_eq!(cause.kind, Some(ExceptionKind::OpenSearch(52)), "{cause:?}");
    }
    assert!(items[2].failure.is_none());
    assert_eq!(gated.sent().len(), 1, "nothing sent again");
    assert!(gated.asked().is_empty());
}

#[test]
fn a_write_applied_after_a_stop_refuses_the_request_rather_than_apply_it_twice() {
    let mut gated = Gated::new(vec![Then::Hold]);
    Arc::get_mut(&mut gated).unwrap().leaky = true;
    let (body, _) = primary_bulk(four());
    let refused = call(&handlers(&gated, true), BULK_SHARD_PRIMARY, &body).unwrap_err();
    assert_eq!(refused.kind, Some(ExceptionKind::Jdk(14)));
    assert!(message(&refused).contains("after it"), "{refused:?}");
    assert_eq!(gated.sent().len(), 1, "not sent again");
}

#[test]
fn a_node_with_no_grower_fails_the_write_with_new_fields_and_sends_the_rest() {
    let gated = Gated::new(Vec::new());
    let answers = answered(&gated, false);
    for at in [1, 3] {
        let (kind, why) = answers[at].clone().expect("failed");
        assert_eq!(kind, Some(ExceptionKind::Jdk(14)), "IllegalStateException");
        assert!(why.contains("dynamic mapping update"), "{why}");
    }
    assert!(answers[0].is_none() && answers[2].is_none());
}

#[test]
fn a_write_deferred_with_no_stop_before_it_refuses_the_request() {
    let mut gated = Gated::new(Vec::new());
    Arc::get_mut(&mut gated).unwrap().broken = true;
    let (body, _) = primary_bulk(four());
    let refused = call(&handlers(&gated, true), BULK_SHARD_PRIMARY, &body).unwrap_err();
    assert_eq!(refused.kind, Some(ExceptionKind::Jdk(14)));
    assert!(message(&refused).contains("deferred"), "{refused:?}");
}
