//! What the rig reads from or sets on its emulated store beyond requests:
//! a GET's stream rate, the pending repairs register and holdings records;
//! and a kill that //! does not wait for the node's threads.

use super::{Backing, Cluster};

impl Cluster {
    /// Sets the most bytes a second one GET's body streams at in the
    /// emulator; 0 lifts it.
    pub fn set_stream_rate(&self, bytes_per_second: u64) {
        let Backing::Emulated(server) = &self._backing else {
            panic!("the stream rate is the emulator's");
        };
        server.store().set_stream_rate(bytes_per_second);
    }

    /// Takes the emulated store down (every request of every kind answered
    /// unavailable) or brings it back.
    pub fn set_store_down(&self, down: bool) {
        let Backing::Emulated(server) = &self._backing else {
            panic!("the outage is the emulator's");
        };
        let faults = oss_blob::emulator::faults::Faults {
            fail_ppm: if down { 1_000_000 } else { 0 },
            throttle_ppm: 0,
        };
        for op in oss_blob::S3Op::ALL {
            server.store().set_faults(op, faults);
        }
    }

    /// The register at `key` read from the emulated store as text (one
    /// metered GET), or `None` while it is absent.
    pub fn register_text(&self, key: &str) -> Option<String> {
        use oss_blob::BlobStore;
        let Backing::Emulated(server) = &self._backing else {
            panic!("the register is read from the emulator");
        };
        let mut buf = vec![0u8; 1 << 16];
        let read = server.store().read_register(key, &mut buf).ok()??;
        Some(String::from_utf8_lossy(&buf[..read.len]).into_owned())
    }

    /// The node ids the pending repairs register names, read from the
    /// emulated store (one metered GET).
    pub fn pending_repairs(&self) -> Vec<String> {
        use oss_blob::BlobStore;
        let Backing::Emulated(server) = &self._backing else {
            panic!("the register is read from the emulator");
        };
        let key = oss_format::pending_repairs_key("").expect("a key");
        let mut buf = vec![0u8; 1 << 20];
        let Ok(Some(read)) = server.store().read_register(&key, &mut buf) else {
            return Vec::new();
        };
        oss_format::decode_pending_repairs(&buf[..read.len])
            .expect("a pending register")
            .into_iter()
            .map(|e| e.node_id)
            .collect()
    }

    /// The lines of node `node`'s holdings record, each a shard name and
    /// its index's when recorded, read from the emulated store (one metered
    /// GET a chunk).
    pub fn holdings(&self, node: &str) -> Vec<(String, Option<String>)> {
        use oss_blob::BlobStore;
        let Backing::Emulated(server) = &self._backing else {
            panic!("the record is read from the emulator");
        };
        let mut buf = vec![0u8; 1 << 20];
        let mut lines = Vec::new();
        for chunk in 0..oss_format::HOLDINGS_CHUNKS {
            let key = oss_format::holdings_chunk_key("", node, chunk).expect("a key");
            let Some(read) = server
                .store()
                .read_register(&key, &mut buf)
                .expect("a chunk read")
            else {
                continue;
            };
            let decoded = oss_format::decode_holdings_chunk(&buf[..read.len]).expect("a chunk");
            for line in decoded.shards {
                lines.push((
                    oss_format::holding_key(line).to_owned(),
                    oss_format::holding_index(line).map(str::to_owned),
                ));
            }
        }
        lines
    }

    /// Kills the node in `slot` as [`Cluster::kill`] does, on a thread of
    /// its own. The drop stops its HTTP edge and lease renewal first and its
    /// transport server last; between them it joins loops that can wait out
    /// a copy ask's deadline (up to a minute), so a caller timing what
    /// follows the kill does not wait too.
    pub fn kill_detached(&mut self, slot: usize) -> std::thread::JoinHandle<()> {
        let node = self.nodes[slot].take().expect("the node is running");
        std::thread::spawn(move || node.crash())
    }
}
