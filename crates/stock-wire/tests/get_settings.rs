//! `indices:monitor/settings/get` as stock 3.10.0's own classes write it
//! (`fixtures/get-settings.txt`, from `GetSettingsRecordings.java`).

use oss_stock_wire::Error;
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::index_settings::get::{GetSettingsRequest, write_response};
use oss_stock_wire::search::context::IndicesOptions;
use oss_transport::stream::{Input, Output, TaskId};

fn row(kind: &str, desc: &str) -> Vec<u8> {
    let text = include_str!("fixtures/get-settings.txt");
    let hex = text
        .lines()
        .find_map(|line| {
            let mut parts = line.split('\t');
            (parts.next() == Some(kind) && parts.next() == Some(desc)).then(|| parts.next())
        })
        .flatten()
        .unwrap_or_else(|| panic!("no {kind} {desc} row"));
    hex.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn read_back(desc: &str) -> GetSettingsRequest {
    let bytes = row("request", desc);
    let request = GetSettingsRequest::read(&mut Input::new(&bytes)).unwrap();
    let mut out = Vec::new();
    request.write(&mut Output::new(&mut out, 1 << 16)).unwrap();
    assert_eq!(out, bytes, "{desc} writes back byte for byte");
    request
}

const THIRTY_SECONDS: TimeValue = TimeValue {
    duration: 30,
    unit: 3,
};

#[test]
fn the_default_request_reads_and_writes_back() {
    let request = read_back("plain");
    assert_eq!(
        request,
        GetSettingsRequest {
            parent: TaskId::EMPTY,
            cluster_manager_timeout: THIRTY_SECONDS,
            local: false,
            indices: vec![],
            // `fromOptions(false, true, true, true)`: allow no indices,
            // expand to open and closed.
            options: IndicesOptions {
                options: 0b100,
                expand_wildcards: 0b11,
            },
            names: vec![],
            human_readable: false,
            include_defaults: false,
        }
    );
}

#[test]
fn a_filtered_request_reads_its_indices_names_and_parent() {
    let request = read_back("cat_indices");
    assert_eq!(request.indices, ["logs*", "-logs-old"]);
    assert_eq!(request.names, ["index.search.throttled"]);
    assert_eq!(request.parent.task.map(|(_, id)| id), Some(42));
    // `fromOptions(false, true, true, true, true)`: hidden too.
    assert_eq!(
        request.options,
        IndicesOptions {
            options: 0b100,
            expand_wildcards: 0b111,
        }
    );
    let flags = read_back("human_defaults_local");
    assert!(flags.local && flags.human_readable && flags.include_defaults);
    assert_eq!(flags.names, ["index.number_of_*", "index.uuid"]);
    assert_eq!(
        flags.options.options, 0b1_0100,
        "allow no indices, forbid closed"
    );
    assert_eq!(flags.options.expand_wildcards, 0b1, "open only");
}

#[test]
fn a_truncated_or_padded_request_is_refused() {
    let bytes = row("request", "cat_indices");
    let short = &bytes[..bytes.len() - 1];
    assert!(GetSettingsRequest::read(&mut Input::new(short)).is_err());
    let mut long = bytes.clone();
    long.push(0);
    assert!(GetSettingsRequest::read(&mut Input::new(&long)).is_err());
}

/// One setting's value, as the test writes it.
enum Value {
    One(&'static str),
    List(&'static [&'static str]),
    Null,
}

fn settings(values: &[(&'static str, Value)], out: &mut Output<'_>) -> Result<(), Error> {
    out.count(values.len())?;
    for (key, value) in values {
        out.string(key)?;
        match value {
            Value::One(v) => {
                out.byte(0)?;
                out.string(v)?;
            }
            Value::List(items) => {
                out.byte(7)?;
                out.count(items.len())?;
                for item in *items {
                    out.byte(0)?;
                    out.string(item)?;
                }
            }
            Value::Null => out.byte(0xff)?,
        }
    }
    Ok(())
}

fn response(indices: &[(&str, Vec<(&'static str, Value)>)]) -> Vec<u8> {
    let mut out = Vec::new();
    write_response(
        &mut Output::new(&mut out, 1 << 16),
        indices,
        |values, out| settings(values, out),
    )
    .unwrap();
    out
}

#[test]
fn responses_are_written_as_the_java_writes_them() {
    assert_eq!(response(&[]), row("response", "empty"));
    let two = response(&[
        (
            "logs",
            vec![
                ("index.blocks.write", Value::Null),
                ("index.number_of_replicas", Value::One("1")),
                ("index.number_of_shards", Value::One("2")),
                ("index.provided_name", Value::One("logs")),
                (
                    "index.routing.allocation.include._name",
                    Value::List(&["a", "b"]),
                ),
            ],
        ),
        ("über", vec![]),
    ]);
    assert_eq!(two, row("response", "two"));
}

#[test]
fn a_response_past_the_limit_or_a_failing_writer_is_an_error() {
    let mut out = Vec::new();
    let big = [("logs", ())];
    let full = write_response(&mut Output::new(&mut out, 3), &big, |_, _| Ok(()));
    assert!(full.is_err(), "the name passes the limit");
    let mut out = Vec::new();
    let failed = write_response(&mut Output::new(&mut out, 1 << 10), &big, |_, _| {
        Err(Error::malformed("settings", "refused"))
    });
    assert!(failed.is_err(), "the writer's error is returned");
}
