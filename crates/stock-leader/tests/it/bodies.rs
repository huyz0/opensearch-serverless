use std::sync::Arc;

use oss_stock_cluster_state::custom::CustomRegistry;
use oss_stock_cluster_state::{ClusterState, ClusterStateDiff, WireCtx};
use oss_stock_coordination::wire::{Publication as Payload, read_state_payload};
use oss_stock_leader::{Bodies, Form, ValidationBody};
use oss_transport::stream::TaskId;
use oss_transport::version::WireVersion;

use crate::rounds::{manager, with_nodes};

const LIMIT: usize = 1 << 20;

fn payload(body: &[u8]) -> Payload {
    let (parent, payload) = read_state_payload(body, LIMIT).unwrap();
    assert_eq!(parent, TaskId::EMPTY);
    Payload::from_payload(payload).unwrap()
}

fn states() -> (ClusterState, ClusterState) {
    let previous = with_nodes(8, &[manager("a"), manager("b")]);
    let mut state = with_nodes(9, &[manager("a"), manager("b"), manager("c")]);
    state.state_uuid = "uuid-next".to_owned();
    (previous, state)
}

#[test]
fn the_whole_state_is_written_once_and_reads_back() {
    let registry = CustomRegistry::empty();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let (previous, state) = states();
    let mut bodies = Bodies::new(LIMIT);
    let body = bodies.body(Form::Full, &state, &previous, &ctx).unwrap();
    let read = payload(&body);
    assert!(read.is_full());
    assert_eq!(ClusterState::from_bytes(read.state(), &ctx).unwrap(), state);
    let again = bodies.body(Form::Full, &state, &previous, &ctx).unwrap();
    assert!(Arc::ptr_eq(&body, &again));
}

#[test]
fn the_diff_is_written_once_and_makes_the_state_of_the_previous_one() {
    let registry = CustomRegistry::empty();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let (previous, state) = states();
    let mut bodies = Bodies::new(LIMIT);
    let body = bodies.body(Form::Diff, &state, &previous, &ctx).unwrap();
    let read = payload(&body);
    assert!(!read.is_full());
    let diff = ClusterStateDiff::from_bytes(read.state(), &ctx).unwrap();
    assert_eq!(diff.apply(&previous, &ctx).unwrap(), state);
    let again = bodies.body(Form::Diff, &state, &previous, &ctx).unwrap();
    assert!(Arc::ptr_eq(&body, &again));
    // The whole state is a body of its own.
    let full = bodies.body(Form::Full, &state, &previous, &ctx).unwrap();
    assert!(!Arc::ptr_eq(&body, &full));
}

#[test]
fn a_body_past_the_limit_is_refused() {
    let registry = CustomRegistry::empty();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let (previous, state) = states();
    let mut bodies = Bodies::new(16);
    assert!(bodies.body(Form::Full, &state, &previous, &ctx).is_err());
    assert!(bodies.body(Form::Diff, &state, &previous, &ctx).is_err());
}

#[test]
fn the_validation_body_is_the_state_alone_once_per_state() {
    let registry = CustomRegistry::empty();
    let ctx = WireCtx::new(WireVersion::SHELL, &registry).unwrap();
    let (previous, state) = states();
    let mut validation = ValidationBody::new(LIMIT);
    let body = validation.body(&state, &ctx).unwrap();
    let (parent, plain) = read_state_payload(&body, LIMIT).unwrap();
    assert_eq!(parent, TaskId::EMPTY);
    // No whole-state flag: the state's bytes from the first one.
    assert_eq!(ClusterState::from_bytes(&plain, &ctx).unwrap(), state);
    assert!(Arc::ptr_eq(&body, &validation.body(&state, &ctx).unwrap()));
    // Another state, or the same version with another UUID, is made anew.
    let other = validation.body(&previous, &ctx).unwrap();
    assert!(!Arc::ptr_eq(&body, &other));
    let mut renamed = previous.clone();
    renamed.state_uuid = "uuid-other".to_owned();
    let again = validation.body(&renamed, &ctx).unwrap();
    assert!(!Arc::ptr_eq(&other, &again));
    assert!(ValidationBody::new(16).body(&state, &ctx).is_err());
}
