//! Streaming Bulk socket tests with an upload kept open across each reply.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use oss_blob::{BlobStore, S3Op};
use oss_mem::MemoryBudget;
use serde_json::Value;

use super::{Rig, rig_mode, support};

fn rig(slice_bytes: usize) -> Rig {
    rig_mode(
        slice_bytes,
        &MemoryBudget::new(&support::budget_config()),
        true,
    )
}

fn upload(rig: &Rig, method: &str, path: &str) -> TcpStream {
    let addr = rig.server.local_addr();
    let mut socket = TcpStream::connect(addr).expect("open upload");
    socket.set_nodelay(true).expect("nodelay");
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    write!(
        socket,
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
    )
    .expect("head");
    socket
}

fn send(socket: &mut TcpStream, data: &[u8]) {
    write!(socket, "{:x}\r\n", data.len()).expect("chunk size");
    socket.write_all(data).expect("chunk bytes");
    socket.write_all(b"\r\n").expect("chunk end");
}

fn assert_head(input: &mut BufReader<TcpStream>) {
    let mut line = String::new();
    input
        .read_line(&mut line)
        .expect("status before end of request");
    assert!(line.starts_with("HTTP/1.1 200 "), "{line}");
    loop {
        line.clear();
        assert_ne!(input.read_line(&mut line).expect("header"), 0);
        if line == "\r\n" {
            break;
        }
    }
}

fn frame(input: &mut BufReader<TcpStream>) -> Option<Value> {
    let mut line = String::new();
    assert_ne!(input.read_line(&mut line).expect("chunk size"), 0);
    let size = usize::from_str_radix(line.trim(), 16).expect("hex length");
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes).expect("complete frame");
    let mut end = [0; 2];
    input.read_exact(&mut end).expect("framing");
    assert_eq!(&end, b"\r\n");
    (!bytes.is_empty()).then(|| serde_json::from_slice(&bytes).expect("one Bulk reply per frame"))
}

fn read_closed(input: &mut impl Read, bytes: &mut [u8; 4096]) -> usize {
    let mut used = 0;
    while used < bytes.len() {
        let count = input
            .read(&mut bytes[used..])
            .expect("read the remaining reply");
        if count == 0 {
            return used;
        }
        used = used.saturating_add(count);
    }
    assert_eq!(
        input.read(&mut [0]).expect("check EOF"),
        0,
        "reply exceeds fixture buffer"
    );
    used
}

fn item_ids(value: &Value) -> Vec<&str> {
    assert_eq!(value["errors"], false);
    value["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            assert_eq!(item["index"]["status"], 201);
            item["index"]["_id"].as_str().expect("id")
        })
        .collect()
}

#[test]
fn duplex_bulk_emits_a_counted_batch_before_the_upload_ends() {
    let r = rig(1 << 16);
    let mut client = upload(&r, "PUT", "/_bulk/stream?batch_size=2");
    let mut input = BufReader::new(client.try_clone().expect("read side"));
    send(
        &mut client,
        b"{\"index\":{\"_index\":\"docs\",\"_id\":\"one\"}}\n{\"n\":1}\n",
    );
    send(
        &mut client,
        b"{\"index\":{\"_index\":\"docs\",\"_id\":\"two\"}}\n{\"n\":2}\n",
    );
    assert_head(&mut input);
    let first = frame(&mut input).expect("first batch while the request stays open");
    assert_eq!(item_ids(&first), ["one", "two"]);
    send(
        &mut client,
        b"{\"index\":{\"_index\":\"docs\",\"_id\":\"three\"}}\n{\"n\":3}\n",
    );
    send(&mut client, b"");
    let last = frame(&mut input).expect("last partial batch");
    assert_eq!(item_ids(&last), ["three"]);
    assert!(frame(&mut input).is_none());
}

#[test]
fn duplex_bulk_flushes_on_the_interval_without_the_next_request_chunk() {
    let r = rig(1 << 16);
    let mut client = upload(
        &r,
        "POST",
        "/docs/_bulk/stream?batch_size=2&batch_interval=35ms",
    );
    let mut input = BufReader::new(client.try_clone().expect("read side"));
    send(
        &mut client,
        b"{\"index\":{\"_id\":\"timed-one\"}}\n{\"n\":1}\n",
    );
    assert_head(&mut input);
    let first = frame(&mut input).expect("interval batch");
    assert_eq!(item_ids(&first), ["timed-one"]);
    send(
        &mut client,
        b"{\"index\":{\"_id\":\"timed-two\"}}\n{\"n\":2}\n",
    );
    send(&mut client, b"");
    let last = frame(&mut input).expect("last interval batch");
    assert_eq!(item_ids(&last), ["timed-two"]);
    assert!(frame(&mut input).is_none());
}

#[test]
fn duplex_bulk_rejects_an_oversized_first_batch_without_writing() {
    let r = rig(32);
    let meter = r.store.meter();
    let before = S3Op::ALL.map(|op| meter.count(op));
    let mut client = upload(&r, "POST", "/docs/_bulk/stream");
    send(
        &mut client,
        b"{\"index\":{\"_id\":\"oversized\"}}\n{\"n\":1}\n",
    );
    send(&mut client, b"");
    let mut response = [0; 4096];
    let read = read_closed(&mut client, &mut response);
    let response = std::str::from_utf8(&response[..read]).expect("HTTP bytes");
    assert!(response.starts_with("HTTP/1.1 429 "), "{response}");
    assert!(
        response.contains("streaming bulk batch exceeds its memory grant"),
        "{response}"
    );
    assert_eq!(S3Op::ALL.map(|op| meter.count(op)), before);
    assert_eq!(r.budget.in_use(), (0, 0));
}

#[test]
fn duplex_bulk_leaves_a_reply_incomplete_when_a_later_chunk_is_invalid() {
    let r = rig(1 << 16);
    let mut client = upload(&r, "POST", "/docs/_bulk/stream");
    let mut input = BufReader::new(client.try_clone().expect("read side"));
    send(
        &mut client,
        b"{\"index\":{\"_id\":\"committed\"}}\n{\"n\":1}\n",
    );
    assert_head(&mut input);
    let first = frame(&mut input).expect("first batch");
    assert_eq!(item_ids(&first), ["committed"]);
    let meter = r.store.meter();
    let before = S3Op::ALL.map(|op| meter.count(op));
    send(&mut client, b"not a bulk action\n");
    send(&mut client, b"");
    let mut tail = [0; 4096];
    let read = read_closed(&mut input, &mut tail);
    assert!(
        !tail[..read].ends_with(b"0\r\n\r\n"),
        "the later batch was not acknowledged"
    );
    assert_eq!(S3Op::ALL.map(|op| meter.count(op)), before);
    assert_eq!(r.budget.in_use(), (0, 0));
}
