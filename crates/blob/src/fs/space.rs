//! How much room the filesystem under a store has, for a holder's disk
//! class (docs/specs/ebs-disk-weights). Not a store request: nothing is
//! metered.

use super::FsStore;

/// The filesystem's room, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    /// Bytes an unprivileged writer may still use.
    pub free: u64,
    /// The filesystem's size.
    pub total: u64,
}

impl FsStore {
    /// The room of the filesystem holding the store's root; `None` where
    /// it cannot be read (or off unix).
    #[must_use]
    pub fn space(&self) -> Option<Space> {
        space(self.root())
    }
}

#[cfg(unix)]
fn space(root: &std::path::Path) -> Option<Space> {
    let s = rustix::fs::statvfs(root).ok()?;
    // The fragment size's type differs by platform: u64 on some.
    #[allow(clippy::useless_conversion)]
    let unit = u64::try_from(s.f_frsize).ok().filter(|u| *u > 0)?;
    Some(Space {
        free: s.f_bavail.saturating_mul(unit),
        total: s.f_blocks.saturating_mul(unit),
    })
}

#[cfg(not(unix))]
fn space(_root: &std::path::Path) -> Option<Space> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_store_reads_its_filesystems_room() {
        let dir = std::env::temp_dir().join(format!("oss-space-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = FsStore::new(&dir).unwrap();
        let space = store.space().expect("readable on unix");
        assert!(space.total > 0 && space.free <= space.total, "{space:?}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
