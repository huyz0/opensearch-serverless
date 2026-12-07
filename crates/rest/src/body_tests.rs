//! Tests; compiled only under `#[cfg(test)]` from the parent module.

#[cfg(test)]
use std::sync::Arc;
use std::time::Duration;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};

use super::*;
use crate::inbound::Inbound;

fn budget(bytes: usize) -> MemoryBudget {
    let c = BudgetConfig::new(bytes)
        .with_pool(Pool::RequestBodies, bytes)
        .expect("fits");
    MemoryBudget::new(&c)
}

fn collect(body: &mut Body<'_>) -> Result<Vec<u8>, RestError> {
    let mut all = Vec::new();
    while let Some(chunk) = body.next_chunk()? {
        assert!(chunk.len() <= 8, "a chunk is at most one buffer");
        all.extend_from_slice(chunk);
    }
    Ok(all)
}

fn run(raw: &[u8], framing: Framing, max: u64) -> Result<Vec<u8>, RestError> {
    let b = budget(1 << 16);
    let bufs = Arc::new(BodyBuffers::new(&b, 8, 1).expect("fits"));
    let mut inb = Inbound::new(raw, [0u8; 64]);
    let buffer = bufs.checkout(Duration::ZERO).ok();
    let mut body = Body::new(&mut inb, framing, buffer, max, 64, &b);
    collect(&mut body)
}

#[test]
fn a_length_body_streams_in_buffer_sized_chunks() {
    let got = run(b"hello world, streamed", Framing::Length(21), 100).expect("reads");
    assert_eq!(got, b"hello world, streamed");
}

#[test]
fn bytes_past_the_length_are_left_for_the_next_request() {
    let b = budget(1 << 16);
    let bufs = Arc::new(BodyBuffers::new(&b, 8, 1).expect("fits"));
    let mut inb = Inbound::new(&b"abcNEXT"[..], [0u8; 64]);
    inb.fill().expect("fills");
    let buffer = bufs.checkout(Duration::ZERO).ok();
    let mut body = Body::new(&mut inb, Framing::Length(3), buffer, 100, 64, &b);
    assert_eq!(body.declared_length(), Some(3));
    assert!(format!("{body:?}").starts_with("Body {"));
    assert_eq!(collect(&mut body).expect("reads"), b"abc");
    assert!(body.is_done());
    assert_eq!(body.bytes_read(), 3);
    drop(body);
    assert_eq!(inb.buffered(), b"NEXT");
}

#[test]
fn a_chunk_is_never_larger_than_the_buffer_says() {
    let b = budget(1 << 16);
    let bufs = Arc::new(BodyBuffers::new(&b, 8, 1).expect("fits"));
    let mut inb = Inbound::new(&b"0123456789abcdef"[..], [0u8; 64]);
    let buffer = bufs.checkout(Duration::ZERO).ok();
    let mut body = Body::new(&mut inb, Framing::Length(16), buffer, 100, 64, &b);
    assert_eq!(body.max_chunk(), 8);
    while let Some(chunk) = body.next_chunk().expect("reads") {
        assert!(chunk.len() <= 8);
    }
    let mut none = Inbound::new(&b""[..], [0u8; 64]);
    assert_eq!(
        Body::new(&mut none, Framing::Empty, None, 0, 64, &b).max_chunk(),
        0
    );
}

#[test]
fn a_short_body_is_an_error_that_closes() {
    let e = run(b"abc", Framing::Length(5), 100).expect_err("short");
    assert!(e.closes_connection());
}

#[test]
fn a_chunked_body_decodes_with_extensions_and_trailers() {
    let raw = b"5;ext=1\r\nhello\r\n7\r\n, world\r\nA\n0123456789\n0\r\nX-T: 1\r\n\r\n";
    let got = run(raw, Framing::Chunked(Chunk::Size), 100).expect("reads");
    assert_eq!(got, b"hello, world0123456789");
}

#[test]
fn the_chunked_limit_holds_at_max_and_refuses_one_more() {
    let raw = b"5\r\nhello\r\n5\r\nworld\r\n0\r\n\r\n";
    assert_eq!(
        run(raw, Framing::Chunked(Chunk::Size), 10).expect("exactly the limit"),
        b"helloworld"
    );
    let e = run(raw, Framing::Chunked(Chunk::Size), 9).expect_err("one past");
    assert_eq!(e.status(), 413);
    assert!(e.closes_connection());
}

#[test]
fn malformed_chunks_are_refused() {
    for raw in [
        &b"zz\r\nhello\r\n0\r\n\r\n"[..],
        b"\r\nhello",
        b"5\r\nhelloXX0\r\n\r\n",
        b"11111111111111111\r\n",
        b"5\r\nhel",
        b"5\r\nhello\r\n0\r\nX: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n\r\n",
    ] {
        let e = run(raw, Framing::Chunked(Chunk::Size), 1 << 20).expect_err("malformed");
        assert!(e.closes_connection(), "{raw:?}");
    }
    let long = [b'1'; MAX_CHUNK_LINE + 8];
    let mut inb = Inbound::new(&long[..], [0u8; 2048]);
    let b = budget(1 << 16);
    let mut body = Body::new(&mut inb, Framing::Chunked(Chunk::Size), None, 100, 64, &b);
    assert!(body.next_chunk().is_err());
}

#[test]
fn an_empty_body_has_no_chunks() {
    assert_eq!(run(b"", Framing::Empty, 0).expect("empty"), b"");
    assert_eq!(run(b"", Framing::Length(0), 0).expect("empty"), b"");
    let b = budget(64);
    let mut src = Inbound::new(&b""[..], [0u8; 4]);
    let body = Body::new(&mut src, Framing::Chunked(Chunk::Size), None, 0, 64, &b);
    assert_eq!(body.declared_length(), None);
    let mut src = Inbound::new(&b"x"[..], [0u8; 4]);
    let mut body = Body::new(&mut src, Framing::Length(1), None, 1, 64, &b);
    assert!(body.next_chunk().is_err(), "a body needs a buffer");
}

#[test]
fn reservations_grow_to_the_pool_and_refuse_one_more_byte() {
    let b = budget(100);
    let mut src = Inbound::new(&b""[..], [0u8; 4]);
    let mut body = Body::new(&mut src, Framing::Empty, None, 0, 64, &b);
    body.reserve(60).expect("fits");
    body.reserve(40).expect("exactly the pool");
    assert_eq!(body.reserved(), 100);
    let e = body.reserve(1).expect_err("one past");
    assert_eq!(e.status(), 429);
    assert_eq!(
        e.as_exception().map(|x| x.kind()),
        Some("circuit_breaking_exception")
    );
    drop(body);
    assert_eq!(
        b.in_use(Pool::RequestBodies),
        0,
        "released with the request"
    );
}

#[test]
fn a_release_gives_bytes_back_to_the_pool_and_never_more_than_held() {
    let b = budget(100);
    let mut src = Inbound::new(&b""[..], [0u8; 4]);
    let mut body = Body::new(&mut src, Framing::Empty, None, 0, 64, &b);
    body.release(5);
    assert_eq!(body.reserved(), 0, "nothing held, nothing to give back");
    body.reserve(100).expect("fits");
    body.release(30);
    assert_eq!(body.reserved(), 70);
    assert_eq!(b.in_use(Pool::RequestBodies), 70);
    body.reserve(30).expect("the released bytes are free again");
    body.release(1000);
    assert_eq!(body.reserved(), 0);
    assert_eq!(b.in_use(Pool::RequestBodies), 0);
}

#[test]
fn checkout_takes_count_buffers_and_refuses_one_more() {
    let b = budget(1 << 16);
    let bufs = Arc::new(BodyBuffers::new(&b, 1024, 2).expect("fits"));
    let one = bufs.checkout(Duration::ZERO).expect("first");
    let two = bufs.checkout(Duration::ZERO).expect("second");
    assert_eq!(bufs.available(), 0);
    let e = bufs
        .checkout(Duration::from_millis(20))
        .expect_err("one past, after the wait");
    assert_eq!(e.pool, Pool::RequestBodies);
    drop(one);
    assert_eq!(bufs.available(), 1);
    drop(two);
    assert!(
        BodyBuffers::new(&b, 1 << 15, 3).is_err(),
        "more than the pool holds"
    );
}

#[test]
fn a_waiting_checkout_gets_the_next_buffer_returned() {
    let b = budget(1 << 16);
    let bufs = Arc::new(BodyBuffers::new(&b, 1024, 1).expect("fits"));
    let held = bufs.checkout(Duration::ZERO).expect("first");
    let waiter = {
        let bufs = Arc::clone(&bufs);
        std::thread::spawn(move || bufs.checkout(Duration::from_secs(10)).map(|_| ()))
    };
    std::thread::sleep(Duration::from_millis(30));
    drop(held);
    assert!(
        waiter.join().expect("joins").is_ok(),
        "woken by the returned buffer"
    );
}

#[test]
fn a_coded_body_reserves_its_output_buffer_and_is_refused_when_the_pool_is_short() {
    use std::io::Write;
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(b"hello").expect("writes");
    let raw = e.finish().expect("finishes");
    // The pool holds the one 8-byte buffer and nothing more.
    let b = budget(8);
    let bufs = Arc::new(BodyBuffers::new(&b, 8, 1).expect("fits"));
    let mut inb = Inbound::new(&raw[..], [0u8; 64]);
    let buffer = bufs.checkout(Duration::ZERO).ok();
    let framing = Framing::Length(raw.len() as u64);
    let mut body = Body::new(&mut inb, framing, buffer, 100, 64, &b)
        .with_encoding(crate::body_encoding::Encoding::Gzip);
    assert_eq!(body.declared_length(), None);
    let e = body
        .next_chunk()
        .expect_err("no room for the output buffer");
    assert_eq!(e.status(), 429);
    // With room, the same body reads and the reservation is held until the request ends.
    let b = budget(1 << 20);
    let bufs = Arc::new(BodyBuffers::new(&b, 8, 1).expect("fits"));
    let mut inb = Inbound::new(&raw[..], [0u8; 64]);
    let buffer = bufs.checkout(Duration::ZERO).ok();
    let mut body = Body::new(&mut inb, framing, buffer, 100, 64, &b)
        .with_encoding(crate::body_encoding::Encoding::Gzip);
    assert!(!body.is_done());
    assert_eq!(collect(&mut body).expect("reads"), b"hello");
    assert!(body.is_done());
}

#[test]
fn bulk_transport_pieces_keep_their_boundaries_inside_a_fixed_buffer() {
    let b = budget(1 << 16);
    let bufs = Arc::new(BodyBuffers::new(&b, 4, 1).expect("fits"));
    let bytes = b"7\r\nabcdefg\r\n2\r\nhi\r\n0\r\nX: 1\r\n\r\nNEXT";
    let mut inbound = Inbound::new(&bytes[..], [0u8; 64]);
    let buffer = bufs.checkout(Duration::ZERO).ok();
    let mut body = Body::new(
        &mut inbound,
        Framing::Chunked(Chunk::Size),
        buffer,
        100,
        64,
        &b,
    );

    for part in [
        TransportPiece::Data(b"abcd", false),
        TransportPiece::Data(b"efg", true),
        TransportPiece::Data(b"hi", true),
        TransportPiece::End,
    ] {
        assert_eq!(body.next_transport_piece(None).expect("piece"), part);
    }
    assert!(body.is_done());
    drop(body);
    assert_eq!(inbound.buffered(), b"NEXT");
}

#[test]
fn a_bulk_batch_deadline_preserves_a_chunk_boundary_and_trailer_progress() {
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;

    use crate::timed::Timed;

    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).expect("client");
    let (socket, _) = listener.accept().expect("server");
    let timed = Timed::new(&socket, Duration::from_secs(2), 1 << 10);
    let mut inbound = Inbound::new(&timed, [0u8; 64]).with_batch_timer(
        |timed, deadline| timed.set_batch_deadline(deadline),
        |timed| timed.batch_elapsed(),
    );
    let b = budget(1 << 16);
    let bufs = Arc::new(BodyBuffers::new(&b, 8, 1).expect("fits"));
    let buffer = bufs.checkout(Duration::ZERO).ok();
    let mut body = Body::new(
        &mut inbound,
        Framing::Chunked(Chunk::Size),
        buffer,
        100,
        64,
        &b,
    );
    let deadline = || Instant::now().checked_add(Duration::from_millis(40));
    client.write_all(b"3\r\nabc").expect("first bytes");
    assert_eq!(
        body.next_transport_piece(deadline()).expect("batch timer"),
        TransportPiece::BatchElapsed
    );
    client
        .write_all(b"\r\n0\r\nLast: true\r\n")
        .expect("piece ending and first trailer");
    assert_eq!(
        body.next_transport_piece(None).expect("retained boundary"),
        TransportPiece::Data(b"abc", true)
    );
    assert_eq!(
        body.next_transport_piece(deadline())
            .expect("trailer timer"),
        TransportPiece::BatchElapsed
    );
    client.write_all(b"\r\n").expect("final newline");
    assert_eq!(
        body.next_transport_piece(None).expect("upload ends"),
        TransportPiece::End
    );
}
