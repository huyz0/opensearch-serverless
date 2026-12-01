//! docs/specs/geospatial AC-7: a table of 3,000,000 ranges is built in
//! bounded memory, whatever the file's size.
//!
//! One test, so the binary's process holds nothing but it: the peak resident
//! size it reaches is the build's. The CSV is generated as it is read, never
//! held, and the blobs go to a directory, not to memory. Linux only, since it
//! reads `/proc`.

#![cfg(all(feature = "coordinator", target_os = "linux"))]
// ARITH: the counts are bounded by the test's constants.
#![allow(clippy::arithmetic_side_effects)]

use std::io::{self, BufRead, Read};
use std::sync::Arc;

use oss_blob::{BlobStore, FsStore};
use oss_node::ip2geo::TableStore;

const RANGES: u32 = 3_000_000;
const LIMIT: u64 = 64 << 20;

/// The datasource CSV, one `/32` a line starting at `1.0.0.0`, made line by
/// line.
struct Generated {
    next: u32,
    buf: Vec<u8>,
    at: usize,
}

impl Generated {
    fn new() -> Self {
        Self {
            next: 0,
            buf: b"cidr,city,country\n".to_vec(),
            at: 0,
        }
    }
}

impl Read for Generated {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let have = self.fill_buf()?;
        let n = have.len().min(out.len());
        out[..n].copy_from_slice(&have[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Generated {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.at >= self.buf.len() && self.next < RANGES {
            self.buf.clear();
            self.at = 0;
            for _ in 0..4096 {
                if self.next >= RANGES {
                    break;
                }
                let a = 0x0100_0000 + self.next;
                let line = format!(
                    "{}.{}.{}.{}/32,city-{},C{}\n",
                    a >> 24,
                    (a >> 16) & 255,
                    (a >> 8) & 255,
                    a & 255,
                    self.next % 5000,
                    self.next % 250
                );
                self.buf.extend_from_slice(line.as_bytes());
                self.next += 1;
            }
        }
        Ok(&self.buf[self.at..])
    }

    fn consume(&mut self, n: usize) {
        self.at += n;
    }
}

/// A field of `/proc/self/status`, in bytes.
fn status_bytes(field: &str) -> u64 {
    let file = std::fs::File::open("/proc/self/status").unwrap();
    let line = io::BufReader::new(file)
        .lines()
        .map(Result::unwrap)
        .find(|l| l.starts_with(field))
        .unwrap();
    let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kib * 1024
}

// AC-7
#[test]
#[ignore = "slow"]
fn a_table_of_three_million_ranges_is_built_in_bounded_memory() {
    let root = std::env::temp_dir().join(format!("ip2geo-memory-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let tables = TableStore::new(&store, "").unwrap();
    let before = status_bytes("VmRSS:");
    let marker = tables
        .publish("geo", "v1", Generated::new(), Generated::new())
        .expect("builds");
    let grew = status_bytes("VmHWM:").saturating_sub(before);
    assert_eq!(marker.v4_ranges, u64::from(RANGES));
    let table = tables.open("geo").unwrap().unwrap();
    let found = table.lookup("1.0.0.7".parse().unwrap()).unwrap().unwrap();
    assert_eq!(found[0], ("city".to_owned(), "city-7".to_owned()));
    let _ = std::fs::remove_dir_all(&root);
    eprintln!("peak growth while building {RANGES} ranges: {grew} bytes (provisional, sandbox)");
    assert!(grew <= LIMIT, "{grew} bytes over {LIMIT}");
}
