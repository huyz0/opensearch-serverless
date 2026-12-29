//! The ip2geo manifest and download: what is fetched, from where, and
//! verified how.

#![cfg(all(feature = "reader", feature = "writer"))]

use std::io::{Read, Write};
use std::net::TcpListener;

use oss_node::ip2geo::{Manifest, SourceError, download, fetch_manifest};
use oss_node::ml_route::{Limits, Outbound, Policy};
use oss_node::notifications_route::{EgressPolicy, system_lookup};

const FILE: &[u8] = b"cidr,city\n1.0.0.0/24,Brisbane\n";

/// A reply of the test server: status line, extra headers, the body, and the
/// length it declares (none for no `Content-Length`).
struct Reply {
    status: &'static str,
    headers: String,
    body: Vec<u8>,
    declared: Option<usize>,
}

fn ok(body: &[u8]) -> Reply {
    Reply {
        status: "200 OK",
        headers: String::new(),
        body: body.to_vec(),
        declared: Some(body.len()),
    }
}

/// Serves the routes `make` builds from the port, by path, on a local port.
fn serve(make: impl FnOnce(u16) -> Vec<(&'static str, Reply)>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("binds");
    let port = listener.local_addr().unwrap().port();
    let routes = make(port);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let mut head = [0u8; 4096];
            let n = stream.read(&mut head).unwrap_or(0);
            let text = String::from_utf8_lossy(&head[..n]).into_owned();
            let path = text.split_whitespace().nth(1).unwrap_or("/").to_owned();
            let reply = routes.iter().find(|(p, _)| *p == path).map(|(_, r)| r);
            let (status, headers, body, declared) = match reply {
                Some(r) => (r.status, r.headers.as_str(), r.body.as_slice(), r.declared),
                None => ("404 Not Found", "", &b""[..], Some(0)),
            };
            let length = declared.map_or(String::new(), |n| format!("Content-Length: {n}\r\n"));
            let head = format!("HTTP/1.1 {status}\r\n{headers}{length}Connection: close\r\n\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    port
}

fn outbound(port: u16, allow_private: bool) -> Outbound {
    let policy = Policy {
        egress: EgressPolicy {
            allow_private,
            ports: vec![port],
            deny_hosts: Vec::new(),
        },
        allow_http: true,
    };
    Outbound::new(system_lookup(), policy, Limits::default())
}

fn sha(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn manifest_json(port: u16, file_sha: &str) -> String {
    format!(
        r#"{{"url":"http://127.0.0.1:{port}/file.zip","db_name":"x","sha256_hash":"{file_sha}","valid_for_in_days":30,"updated_at_in_epoch_milli":1700000000000,"provider":"p"}}"#
    )
}

fn hosts() -> Vec<String> {
    vec!["127.0.0.1".to_owned()]
}

fn read_all(mut file: impl Read) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        match file.read(&mut buf)? {
            0 => return Ok(out),
            n => out.extend_from_slice(&buf[..n]),
        }
    }
}

fn url(port: u16, path: &str) -> String {
    format!("http://127.0.0.1:{port}{path}")
}

#[test]
fn a_manifest_and_its_file_are_fetched_and_verified() {
    let port = serve(|p| {
        vec![
            (
                "/manifest.json",
                ok(manifest_json(p, &sha(FILE)).as_bytes()),
            ),
            ("/file.zip", ok(FILE)),
        ]
    });
    let client = outbound(port, true);
    let manifest =
        fetch_manifest(&client, &hosts(), &url(port, "/manifest.json")).expect("manifest");
    assert_eq!(manifest.valid_for_days, 30);
    assert_eq!(manifest.updated_at_millis, 1_700_000_000_000);
    assert_eq!(manifest.version(), format!("v{}", &sha(FILE)[..16]));
    let file = download(&client, &hosts(), 1 << 20, &manifest).expect("download");
    assert_eq!(file.len(), FILE.len() as u64);
    assert!(!file.is_empty());
    assert_eq!(read_all(file).expect("read"), FILE);
}

#[test]
fn a_file_that_does_not_match_its_hash_or_its_length_fails_at_its_end() {
    let port = serve(|p| {
        vec![
            (
                "/manifest.json",
                ok(manifest_json(p, &sha(b"other")).as_bytes()),
            ),
            ("/file.zip", ok(FILE)),
            (
                "/short.zip",
                Reply {
                    declared: Some(FILE.len() + 10),
                    ..ok(FILE)
                },
            ),
        ]
    });
    let client = outbound(port, true);
    let manifest = fetch_manifest(&client, &hosts(), &url(port, "/manifest.json")).unwrap();
    let file = download(&client, &hosts(), 1 << 20, &manifest).unwrap();
    let e = read_all(file).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(e.to_string(), "the file does not match its manifest's hash");
    let short = Manifest {
        url: url(port, "/short.zip"),
        ..manifest
    };
    let file = download(&client, &hosts(), 1 << 20, &short).unwrap();
    assert!(
        read_all(file).is_err(),
        "a file shorter than declared is an error"
    );
}

#[test]
fn a_host_off_the_list_a_big_file_and_a_bad_answer_are_refused() {
    let port = serve(|p| {
        vec![
            (
                "/manifest.json",
                ok(manifest_json(p, &sha(FILE)).as_bytes()),
            ),
            ("/file.zip", ok(FILE)),
            (
                "/moved",
                Reply {
                    status: "302 Found",
                    headers: "Location: http://127.0.0.1/elsewhere\r\n".into(),
                    body: Vec::new(),
                    declared: Some(0),
                },
            ),
            (
                "/unsized.zip",
                Reply {
                    declared: None,
                    ..ok(FILE)
                },
            ),
        ]
    });
    let client = outbound(port, true);
    let other = vec!["example.org".to_owned()];
    let e = fetch_manifest(&client, &other, &url(port, "/manifest.json")).unwrap_err();
    assert_eq!(e, SourceError::Host("127.0.0.1".into()));
    assert_eq!(
        e.to_string(),
        "host [127.0.0.1] is not allowed for a datasource"
    );
    let manifest = fetch_manifest(&client, &hosts(), &url(port, "/manifest.json")).unwrap();
    let e = download(&client, &other, 1 << 20, &manifest).err().unwrap();
    assert!(matches!(e, SourceError::Host(_)));
    let e = download(&client, &hosts(), FILE.len() as u64 - 1, &manifest)
        .err()
        .unwrap();
    assert_eq!(
        e,
        SourceError::TooLarge {
            len: FILE.len() as u64,
            max: FILE.len() as u64 - 1
        }
    );
    assert!(download(&client, &hosts(), FILE.len() as u64, &manifest).is_ok());
    for path in ["/moved", "/missing"] {
        let e = fetch_manifest(&client, &hosts(), &url(port, path)).unwrap_err();
        assert!(matches!(e, SourceError::Remote { .. }), "{path}: {e}");
    }
    let unsized_file = Manifest {
        url: url(port, "/unsized.zip"),
        ..manifest
    };
    let e = download(&client, &hosts(), 1 << 20, &unsized_file)
        .err()
        .unwrap();
    assert!(matches!(e, SourceError::Remote { .. }), "{e}");
}

#[test]
fn a_private_address_is_refused_unless_the_operator_allows_it() {
    let port = serve(|p| {
        vec![(
            "/manifest.json",
            ok(manifest_json(p, &sha(FILE)).as_bytes()),
        )]
    });
    let client = outbound(port, false);
    let e = fetch_manifest(&client, &hosts(), &url(port, "/manifest.json")).unwrap_err();
    assert!(matches!(e, SourceError::Remote { status: 400, .. }), "{e}");
}

#[test]
fn a_manifest_must_hold_every_field_the_plugin_writes() {
    let good = manifest_json(1, &sha(FILE));
    assert!(Manifest::parse(&good).is_ok());
    let upper = good.replace(&sha(FILE), &sha(FILE).to_uppercase());
    assert_eq!(
        Manifest::parse(&upper).unwrap().sha256,
        sha(FILE),
        "hex is lower-cased"
    );
    let cases = [
        ("not json".to_owned(), "it is not JSON"),
        (good.replace("\"url\"", "\"u\""), "[url] is required"),
        (
            good.replace("http://127.0.0.1:1/file.zip", ""),
            "[url] is required",
        ),
        (
            good.replace(&sha(FILE), "abc"),
            "[sha256_hash] must be 64 hex digits",
        ),
        (
            good.replace(&sha(FILE), &"g".repeat(64)),
            "[sha256_hash] must be 64 hex digits",
        ),
        (
            good.replace("\"valid_for_in_days\":30", "\"valid_for_in_days\":0"),
            "[valid_for_in_days] must be 1 to 3650",
        ),
        (
            good.replace("\"valid_for_in_days\":30", "\"valid_for_in_days\":3651"),
            "[valid_for_in_days] must be 1 to 3650",
        ),
        (
            good.replace("1700000000000", "-1"),
            "[updated_at_in_epoch_milli] is required",
        ),
    ];
    for (text, why) in cases {
        let e = Manifest::parse(&text).unwrap_err();
        assert_eq!(
            e.to_string(),
            format!("the manifest is not valid: {why}"),
            "{text}"
        );
    }
    let edge = good.replace("\"valid_for_in_days\":30", "\"valid_for_in_days\":3650");
    assert!(Manifest::parse(&edge).is_ok());
    let edge = good.replace("\"valid_for_in_days\":30", "\"valid_for_in_days\":1");
    assert!(Manifest::parse(&edge).is_ok());
}
