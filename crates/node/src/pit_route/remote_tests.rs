//! What a release, a clear and a listing of other clusters' views keep
//! reserved on the request once their questions are answered.

use std::io::{Read, Write};
use std::sync::Arc;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_rest::{Continued, Exception, Method, Request, Response, RestError, Router};

use super::remote;

const RELEASED: &[u8] = br#"{"pits":[{"successful":true,"pit_id":"x.b"}]}"#;
const CLEARED: &[u8] = br#"{"succeeded":true,"num_freed":1}"#;
const LISTED: &[u8] = br#"{"pits":[{"pit_id":"y.b","keep_alive":5,"index":"globex_x"}]}"#;

/// Cluster `b` holds every tagged view and answers as the slot forward
/// does: the answer's bytes reserved on the asking request.
#[derive(Debug)]
struct OtherIsB {
    /// Every answer is a 200 that does not read.
    garbled: bool,
}

impl oss_rest::ItemPlace for OtherIsB {
    fn place(&self, _name: &str) -> Result<(), (u16, Exception)> {
        Ok(())
    }

    fn continued(&self, _req: &Request<'_>, tag: &str) -> Result<Continued, RestError> {
        Ok(if tag == "b" {
            Continued::Elsewhere
        } else {
            Continued::Gone
        })
    }

    fn others(&self, _req: &Request<'_>) -> Result<Vec<String>, RestError> {
        Ok(vec!["b".to_owned()])
    }

    fn ask(
        &self,
        req: &mut Request<'_>,
        _tag: &str,
        (method, path, _): (Method, &str, &[u8]),
    ) -> Result<oss_rest::Asked, RestError> {
        let answer = match (method, path) {
            _ if self.garbled => b"<html>".as_slice(),
            (Method::Delete, "/_search/point_in_time") => RELEASED,
            (Method::Delete, "/_search/scroll") => CLEARED,
            _ => LISTED,
        };
        req.body().reserve(answer.len())?;
        Ok((200, answer.to_vec()))
    }
}

fn handle(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let before = req.body().reserved();
    let (released, asked) = remote::released_there(req, "b", &["x.b".to_owned()])?;
    let after_release = req.body().reserved();
    let ids = ["s1".to_owned()];
    let (freed, answered) = crate::route_util::continuation::cleared(
        req,
        (&ids, vec!["AAAAAAAAAAAAAAAAAAAAAA.b".to_owned()]),
        |_, _| Ok(0),
    )?;
    let after_clear = req.body().reserved();
    let listed = remote::all_there::<remote::Listed>(req, Method::Get);
    let kept = req.body().reserved().saturating_sub(after_clear);
    let listed = match listed {
        Ok(listed) => listed,
        Err(e) => vec![vec![remote::Listed {
            pit_id: format!("({})", e.status()),
            keep_alive: 0,
            index: String::new(),
        }]],
    };
    let text = format!(
        "{released:?} {asked} {} {freed} {answered} {} {} {}",
        after_release.saturating_sub(before),
        after_clear.saturating_sub(before),
        listed
            .iter()
            .flatten()
            .map(|e| e.pit_id.as_str())
            .collect::<String>(),
        kept >= LISTED.len().saturating_add(size_of::<remote::Listed>()),
    );
    resp.send(200, "text/plain; charset=UTF-8", text.as_bytes())
}

/// What `/_t` answers over cluster `b` placed as `place` answers.
fn served(place: OtherIsB) -> String {
    let budget = MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::RequestBodies, 8 << 20)
            .expect("bodies"),
    );
    let router = Router::new()
        .route(Method::Get, "/_t", &[], handle)
        .expect("route")
        .with_item_place(Arc::new(place));
    let server = oss_rest::Server::start(
        std::net::TcpListener::bind("127.0.0.1:0").expect("listener"),
        oss_rest::ServerConfig {
            workers: 1,
            body_buffers: 1,
            max_connections: 2,
            ..Default::default()
        },
        router,
        &budget,
    )
    .expect("server");
    let mut stream = std::net::TcpStream::connect(server.local_addr()).expect("connect");
    stream
        .write_all(b"GET /_t HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n")
        .expect("send");
    let mut read = [0u8; 4096];
    let mut len = 0usize;
    while let Some(free) = read.get_mut(len..).filter(|free| !free.is_empty()) {
        match stream.read(free) {
            Ok(0) | Err(_) => break,
            Ok(n) => len = len.saturating_add(n),
        }
    }
    let answer = String::from_utf8_lossy(&read[..len]);
    let body = answer.split("\r\n\r\n").nth(1).unwrap_or("");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    body.to_owned()
}

#[test]
fn a_question_to_another_cluster_keeps_only_what_it_holds() {
    // The release and the clear give back their questions and answers;
    // the listing keeps its answer and its entries reserved.
    let body = served(OtherIsB { garbled: false });
    assert!(body.ends_with("[true] true 0 1 true 0 y.b true"), "{body}");
    // An answer that does not read is no answer: nothing released or freed,
    // a listing refused, and still nothing kept.
    let body = served(OtherIsB { garbled: true });
    assert!(
        body.ends_with("[false] false 0 0 false 0 (502) false"),
        "{body}"
    );
}
