//! The ip2geo download is a zip with one CSV: spooled, unpacked, read twice.

#![cfg(all(feature = "reader", feature = "writer"))]

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};
use oss_node::ip2geo::{Spool, TableStore};

const CSV: &str = "cidr,city\n1.0.0.0/24,Brisbane\n2.0.0.0/24,Paris\n";

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ip2geo-unpack-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut out);
    for (name, body) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    out.into_inner()
}

fn text(mut r: impl Read) -> String {
    let mut bytes = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = r.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    String::from_utf8(bytes).unwrap()
}

fn left(d: &PathBuf) -> usize {
    std::fs::read_dir(d).unwrap().count()
}

#[test]
fn the_one_csv_is_unpacked_read_twice_and_built_into_a_table() {
    let d = dir("ok");
    let bytes = zip_of(&[
        ("GeoLite2/readme.txt", "hello"),
        ("GeoLite2/blocks.CSV", CSV),
    ]);
    let spool = Spool::new(bytes.as_slice(), &d, 1 << 20).expect("spool");
    assert_eq!(left(&d), 1, "only the CSV is kept");
    assert_eq!(text(spool.csv().unwrap()), CSV);
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(8 << 20, 1));
    let tables = TableStore::new(&store, "").unwrap();
    tables
        .publish("geo", "v1", spool.csv().unwrap(), spool.csv().unwrap())
        .expect("publish");
    let table = tables.open("geo").unwrap().unwrap();
    let found = table.lookup("2.0.0.9".parse().unwrap()).unwrap().unwrap();
    assert_eq!(found, vec![("city".to_owned(), "Paris".to_owned())]);
    drop(spool);
    assert_eq!(left(&d), 0, "the spool is removed with it");
}

#[test]
fn an_archive_that_is_not_one_csv_or_is_too_big_is_refused_and_leaves_nothing() {
    let d = dir("bad");
    let cases: Vec<(Vec<u8>, u64, &str)> = vec![
        (b"not a zip".to_vec(), 1 << 20, "it is not a readable zip"),
        (zip_of(&[("a.txt", "x")]), 1 << 20, "it holds no CSV"),
        (
            zip_of(&[("a.csv", CSV), ("b.csv", CSV)]),
            1 << 20,
            "it holds more than one CSV",
        ),
        (
            zip_of(&[("a.csv", CSV)]),
            CSV.len() as u64 - 1,
            "the CSV unpacks to more than the allowed size",
        ),
    ];
    for (bytes, max, why) in cases {
        let e = Spool::new(bytes.as_slice(), &d, max).err().expect(why);
        assert_eq!(
            e.to_string(),
            format!("the file is not a datasource archive: {why}")
        );
        assert_eq!(left(&d), 0, "{why}");
    }
    let exact = zip_of(&[("a.csv", CSV)]);
    assert!(Spool::new(exact.as_slice(), &d, CSV.len() as u64).is_ok());
}

#[test]
fn a_read_that_fails_fails_the_spool_and_leaves_nothing() {
    struct Broken(usize);
    impl Read for Broken {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "hash differs",
                ));
            }
            self.0 -= 1;
            buf[0] = 0;
            Ok(1)
        }
    }
    let d = dir("broken");
    let e = Spool::new(Broken(10), &d, 1 << 20).err().unwrap();
    assert_eq!(e.to_string(), "hash differs");
    assert_eq!(left(&d), 0);
}
