//! What the emulator behind a [`Cluster`] counted.

use oss_blob::S3Op;

use super::{Backing, Cluster};

impl Cluster {
    /// How many `op` requests the emulator has counted.
    pub fn sent(&self, op: S3Op) -> u64 {
        use oss_blob::BlobStore;
        match &self._backing {
            Backing::Emulated(server) => server.store().meter().count(op),
            Backing::RustFs(..) => panic!("RustFS has no meter"),
        }
    }

    /// How many `op` reads the emulator has counted for keys starting with
    /// `prefix`; 0 for PUT, Copy, List and Delete, counted by kind only.
    pub fn sent_under(&self, op: S3Op, prefix: &str) -> u64 {
        match &self._backing {
            Backing::Emulated(server) => server.store().requests_under(op, prefix),
            Backing::RustFs(..) => panic!("RustFS has no per-key count"),
        }
    }

    /// How many PUTs the emulator has counted for keys starting with `prefix`.
    pub fn puts_under(&self, prefix: &str) -> u64 {
        match &self._backing {
            Backing::Emulated(server) => server.store().puts_under(prefix),
            Backing::RustFs(..) => panic!("RustFS has no per-key count"),
        }
    }

    /// Every key reads named (GET, ranged GET, HEAD), by kind, with how
    /// many; PUT, Copy, List and Delete are counted by kind only.
    pub fn reads_by_key(&self) -> Vec<(S3Op, String, u64)> {
        match &self._backing {
            Backing::Emulated(server) => server.store().read_counts(),
            Backing::RustFs(..) => panic!("RustFS has no per-key count"),
        }
    }

    /// Every request the emulator has counted, and the bytes it has served.
    pub fn sent_total(&self) -> (u64, u64) {
        use oss_blob::BlobStore;
        match &self._backing {
            Backing::Emulated(server) => {
                let meter = server.store().meter();
                (meter.total(), meter.bytes_read())
            }
            Backing::RustFs(..) => panic!("RustFS has no meter"),
        }
    }
}
