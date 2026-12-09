//! The memory budget a `wildcard` field's trigram index asks for: the node
//! installs it once at boot, a query reads each block it decompresses
//! through it, and a flush or merge builds the field's gram map under it.
//! Nothing is installed in a tool or a test, which then ask nothing.

use std::sync::OnceLock;

use lucene_codecs::substring::{Reserve, with_write_reserve};

static QUERY: OnceLock<Reserve> = OnceLock::new();
static WRITE: OnceLock<Reserve> = OnceLock::new();

/// What a granted request holds until it is dropped, which returns the bytes.
pub type Held = Box<dyn Send>;

/// Installs the reserves, each asking `bytes` and answering what holds them
/// or `None` to refuse; the first install wins, a later one is ignored.
pub fn install(
    query: impl Fn(u64) -> Option<Held> + Send + Sync + 'static,
    write: impl Fn(u64) -> Option<Held> + Send + Sync + 'static,
) {
    let _ = QUERY.set(Reserve::new(query));
    let _ = WRITE.set(Reserve::new(write));
}

/// The reserve a query asks per decompressed block, if one is installed.
#[must_use]
pub fn query() -> Option<Reserve> {
    QUERY.get().cloned()
}

/// Runs `f`, a flush or merge on this thread, under the write reserve.
pub fn writing<R>(f: impl FnOnce() -> R) -> R {
    match WRITE.get() {
        Some(reserve) => with_write_reserve(reserve.clone(), f),
        None => f(),
    }
}
