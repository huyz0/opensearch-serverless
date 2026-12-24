//! What is not ported is refused by name, never read past.

use oss_stock_wire::bulk::{
    BulkShardRequest, DocWriteRequest, IndexRequest, RefreshPolicy, ReplicationHeader, Script,
    Target,
};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::get::GetRequest;
use oss_stock_wire::{Error, GenericValue};
use oss_transport::stream::{Input, Output, TaskId};

fn thin_header() -> ReplicationHeader {
    ReplicationHeader {
        parent: TaskId::EMPTY,
        target: Target::Thin { index: None },
        wait_for_active_shards: -2,
        timeout: TimeValue::millis(60_000),
        routed_version: 0,
    }
}

fn index_request() -> IndexRequest {
    IndexRequest {
        header: thin_header(),
        refresh: RefreshPolicy::None,
        id: None,
        routing: None,
        source: Vec::new(),
        op_type: 0,
        version: -3,
        version_type: 0,
        pipeline: None,
        final_pipeline: None,
        system_ingest_pipeline: None,
        pipeline_resolved: false,
        is_retry: false,
        auto_generated_timestamp: -1,
        content_type: None,
        if_seq_no: -2,
        if_primary_term: 0,
        require_alias: false,
    }
}

fn encode(f: impl FnOnce(&mut Output<'_>)) -> Vec<u8> {
    let mut buf = Vec::new();
    f(&mut Output::new(&mut buf, 1 << 10));
    buf
}

#[test]
fn an_unknown_write_type_or_enum_constant_is_refused_by_number() {
    assert_eq!(
        DocWriteRequest::read_thin(&mut Input::new(&[3])).unwrap_err(),
        Error::unsupported("a document write request type", "3")
    );
    assert_eq!(
        RefreshPolicy::read(&mut Input::new(&[3])).unwrap_err(),
        Error::unsupported("a refresh policy", "3")
    );
    let index = encode(|out| {
        DocWriteRequest::Index(index_request())
            .write_thin(out)
            .unwrap()
    });
    // The op type follows the header, refresh, id, routing, source and extra flag.
    let header_len = encode(|out| thin_header().write(out).unwrap()).len();
    let op_at = 1 + header_len + 1 + 4;
    for (at, value, what) in [(op_at, 4u8, "an op type"), (op_at + 9, 3, "a version type")] {
        let mut bytes = index.clone();
        bytes[at] = value;
        assert_eq!(
            DocWriteRequest::read_thin(&mut Input::new(&bytes)).unwrap_err(),
            Error::unsupported(what, value.to_string())
        );
    }
    let mut extra = index;
    extra[op_at - 1] = 1;
    assert_eq!(
        DocWriteRequest::read_thin(&mut Input::new(&extra)).unwrap_err(),
        Error::unsupported("an index request", "extra field values")
    );
}

#[test]
fn an_unknown_script_type_is_refused() {
    let script = Script {
        script_type: 1,
        lang: None,
        id_or_code: "s".to_owned(),
        options: GenericValue::Map {
            ordered: false,
            entries: vec![],
        },
        params: GenericValue::Map {
            ordered: false,
            entries: vec![],
        },
    };
    let mut bytes = encode(|out| script.write(out).unwrap());
    assert_eq!(Script::read(&mut Input::new(&bytes)).unwrap(), script);
    bytes[0] = 2;
    assert_eq!(
        Script::read(&mut Input::new(&bytes)).unwrap_err(),
        Error::unsupported("a script type", "2")
    );
}

#[test]
fn a_shard_bulk_with_no_shard_id_is_refused() {
    let header = ReplicationHeader {
        target: Target::Full {
            shard: None,
            index: "logs".to_owned(),
        },
        ..thin_header()
    };
    let mut bytes = encode(|out| header.write(out).unwrap());
    bytes.extend([0, 0]);
    assert_eq!(
        BulkShardRequest::read(&mut Input::new(&bytes)).unwrap_err(),
        Error::unsupported("a bulk shard request", "no shard id")
    );
}

#[test]
fn a_count_past_the_bytes_left_is_refused_before_allocating() {
    // A get with stored fields claiming a million names in no bytes.
    let mut bytes = vec![0, 0, 0, 1, b'x', 0, 0, 0, 1];
    bytes.extend([0xc0, 0x84, 0x3d]);
    assert!(matches!(
        GetRequest::read(&mut Input::new(&bytes)).unwrap_err(),
        Error::Wire(_)
    ));
}
