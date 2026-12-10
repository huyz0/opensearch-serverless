//! What the rig reads from or sets on its emulated store beyond requests:
//! a GET's stream rate and the pending repairs register; and a kill that
//! does not wait for the node's threads.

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
