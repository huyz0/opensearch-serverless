//! Refreshing an ip2geo datasource: manifest, download, unpack, publish.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::arithmetic_side_effects)] // ARITH: test lengths are tiny.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_node::ip2geo::{Refreshed, Refresher, TableStore};
use oss_node::ml_route::{Limits, Outbound, Policy};
use oss_node::notifications_route::{EgressPolicy, system_lookup};

const CSV: &str = "cidr,city\n1.0.0.0/24,Brisbane\n2.0.0.0/24,Paris\n";

fn zip_of(csv: &str) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut out);
        zip.start_file("blocks.csv", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(csv.as_bytes()).unwrap();
        zip.finish().unwrap();
    }
    out.into_inner()
}

fn sha(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Serves `(path, body)` pairs; the manifest is built from the port.
fn serve(file: Vec<u8>, claimed_sha: String) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let manifest = format!(
        r#"{{"url":"http://127.0.0.1:{port}/file.zip","db_name":"x","sha256_hash":"{claimed_sha}","valid_for_in_days":30,"updated_at_in_epoch_milli":1,"provider":"p"}}"#
    );
    std::thread::spawn(move || {
        for mut s in listener.incoming().flatten() {
            let mut head = [0u8; 2048];
            let n = s.read(&mut head).unwrap_or(0);
            let text = String::from_utf8_lossy(&head[..n]).into_owned();
            let body: &[u8] = match text.split_whitespace().nth(1) {
                Some("/manifest.json") => manifest.as_bytes(),
                Some("/file.zip") => &file,
                _ => b"",
            };
            let h = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(h.as_bytes());
            let _ = s.write_all(body);
        }
    });
    port
}

fn outbound(port: u16) -> Outbound {
    Outbound::new(
        system_lookup(),
        Policy {
            egress: EgressPolicy {
                allow_private: true,
                ports: vec![port],
                deny_hosts: Vec::new(),
            },
            allow_http: true,
        },
        Limits::default(),
    )
}

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ip2geo-refresh-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn city(tables: &TableStore, addr: &str) -> Option<String> {
    let t = tables.open("geo").unwrap()?;
    let row = t.lookup(addr.parse().unwrap()).unwrap()?;
    row.into_iter().next().map(|(_, v)| v)
}

struct Fixture {
    port: u16,
    spool: PathBuf,
    tables: TableStore,
    client: Outbound,
    hosts: Vec<String>,
}

impl Fixture {
    fn new(name: &str, file: Vec<u8>, claimed: String) -> Self {
        Self::on(
            name,
            file,
            claimed,
            &(Arc::new(Emulator::new(8 << 20, 1)) as Arc<dyn BlobStore>),
        )
    }

    fn on(name: &str, file: Vec<u8>, claimed: String, store: &Arc<dyn BlobStore>) -> Self {
        let port = serve(file, claimed);
        Self {
            port,
            spool: dir(name),
            tables: TableStore::new(store, "").unwrap(),
            client: outbound(port),
            hosts: vec!["127.0.0.1".to_owned()],
        }
    }

    fn refresh(&self, max_download: u64) -> Result<Refreshed, String> {
        Refresher {
            outbound: &self.client,
            allowed: &self.hosts,
            max_download_bytes: max_download,
            max_csv_bytes: 1 << 20,
            spool_dir: &self.spool,
            tables: &self.tables,
        }
        .refresh(
            "geo",
            &format!("http://127.0.0.1:{}/manifest.json", self.port),
        )
        .map_err(|e| e.to_string())
    }
}

#[test]
fn a_refresh_builds_the_version_and_an_unchanged_manifest_builds_nothing() {
    let zip = zip_of(CSV);
    let f = Fixture::new("ok", zip.clone(), sha(&zip));
    let Refreshed::Built(marker) = f.refresh(1 << 20).expect("refresh") else {
        panic!("first refresh builds");
    };
    assert_eq!(marker.version, format!("v{}", &sha(&zip)[..16]));
    assert_eq!(city(&f.tables, "2.0.0.9").as_deref(), Some("Paris"));
    let Refreshed::Unchanged(again) = f.refresh(1 << 20).expect("again") else {
        panic!("same manifest is unchanged");
    };
    assert_eq!(again.version, marker.version);
    assert_eq!(std::fs::read_dir(&f.spool).unwrap().count(), 0);
}

#[test]
fn a_refused_refresh_leaves_the_previous_version_and_no_spool() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(8 << 20, 1));
    let zip = zip_of(CSV);
    let good = Fixture::on("keep", zip.clone(), sha(&zip), &store);
    good.refresh(1 << 20).expect("first");
    // A newer manifest over the download bound, then a file whose hash
    // differs from its manifest: both refused, the first version stays.
    let newer = zip_of("cidr,city\n2.0.0.0/24,Lyon\n");
    let big = Fixture::on("big", newer.clone(), sha(&newer), &store);
    assert!(big.refresh(10).unwrap_err().contains("allowed"));
    let bad = Fixture::on("bad", newer, sha(b"other"), &store);
    assert!(bad.refresh(1 << 20).is_err());
    assert_eq!(city(&good.tables, "2.0.0.9").as_deref(), Some("Paris"));
    for f in [&big, &bad] {
        assert_eq!(std::fs::read_dir(&f.spool).unwrap().count(), 0);
    }
}
