//! What a release runner reaches: the stock cluster ([`Java`]) and this
//! cluster ([`Local`]), so the runner's steps are tested without either.

use oss_blob::BlobStore;
use oss_coordinator::indices::create::CreateRequest;
use oss_meta::CreateCheck;

use super::java_index::JavaIndex;

/// The Java setting naming an index's settings record.
pub const RECORD_KEY: &str = "index.routing.allocation.exclude.oss_settings_record";

/// The Java setting a release in progress marks its index with.
pub const RELEASE_MARK: &str = "index.routing.allocation.exclude.oss_release";

/// One primary shard as Java shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Primary {
    /// Whether it is started.
    pub started: bool,
    /// Its documents as Java counts them (refreshed ones only), `None`
    /// when Java does not know.
    pub docs: Option<u64>,
}

/// What a release asks of the stock cluster, with the caller's
/// credentials.
pub trait Java: Send + Sync {
    /// The index as Java holds it now, `None` when it holds none.
    ///
    /// # Errors
    ///
    /// Java unreachable or refusing.
    fn look(&self) -> Result<Option<JavaIndex>, String>;

    /// Sets the release mark to `value`, or clears it, and waits for every
    /// node to acknowledge it.
    ///
    /// # Errors
    ///
    /// Java refusing, or answering without `acknowledged: true`.
    fn mark(&self, value: Option<&str>) -> Result<(), String>;

    /// Sets the index's verified write block (`_block/write`) and requires
    /// every shard to acknowledge it. Java skips an index already blocked,
    /// so the block must be lifted first.
    ///
    /// # Errors
    ///
    /// Java refusing, or any shard not acknowledging.
    fn block(&self) -> Result<(), String>;

    /// Lifts the index's write block (`index.blocks.write: false`).
    ///
    /// # Errors
    ///
    /// Java refusing, or answering without `acknowledged: true`.
    fn unblock(&self) -> Result<(), String>;

    /// The index's primaries in shard order.
    ///
    /// # Errors
    ///
    /// Java refusing, or an answer missing a primary.
    fn primaries(&self) -> Result<Vec<Primary>, String>;

    /// What else refuses the release: the security plugin, an index state
    /// management policy held in the plugin's own index, a snapshot of the
    /// index in progress. Empty when nothing does.
    ///
    /// # Errors
    ///
    /// Java refusing or unreachable.
    fn refusals(&self) -> Result<Vec<String>, String>;

    /// Puts the fence of release `of` (its id and Java uuid): the
    /// composable template `id`, matching only the index's name at the
    /// highest priority, so any index of that name Java creates is born
    /// write-blocked; then checks Java would create the name blocked.
    /// Putting it again is a no-op.
    ///
    /// # Errors
    ///
    /// Java refusing it (another template at that priority matching the
    /// name among others), or a create of the name that would not be
    /// blocked.
    fn fence(&self, id: &str, of: (&str, &str)) -> Result<(), String>;

    /// Removes the fence `id`; one already gone is removed.
    ///
    /// # Errors
    ///
    /// Java refusing.
    fn unfence(&self, id: &str) -> Result<(), String>;

    /// Deletes the index by name, whatever its uuid: asked only right after
    /// a look found the released one. One Java no longer holds is deleted.
    ///
    /// # Errors
    ///
    /// Java refusing (a snapshot of it in progress) or not acknowledging.
    fn delete(&self) -> Result<(), String>;
}

/// What a release asks of this cluster.
pub trait Local {
    /// The settings record `id` from the stock base `stock_base`, empty for
    /// none.
    ///
    /// # Errors
    ///
    /// A base that is not a stock cluster's, or a record missing or
    /// unreadable.
    fn record(&self, stock_base: &str, id: Option<&str>) -> Result<Vec<(String, String)>, String>;

    /// The uuid of `name` in this cluster's catalog, `None` when it holds
    /// none.
    ///
    /// # Errors
    ///
    /// The catalog unreadable.
    fn holds(&self, name: &str) -> Result<Option<String>, String>;

    /// Creates `name` as released with `uuid`, asking only `check`; a dry
    /// create writes nothing and asks nothing.
    ///
    /// # Errors
    ///
    /// Whatever the create refuses.
    fn create(
        &self,
        name: &str,
        request: CreateRequest,
        uuid: &str,
        check: &dyn CreateCheck,
        dry: bool,
    ) -> Result<(), String>;

    /// Copies shard `(name, uuid, shard)` from `stock_base`, asking
    /// `cancel` between files: whether it landed (a shard never published
    /// lands nothing). A shard whose manifest is already here landed
    /// earlier in this release.
    ///
    /// # Errors
    ///
    /// The copy failing or cancelled.
    fn copy(
        &self,
        stock_base: &str,
        at: (&str, &str, u32),
        cancel: &dyn Fn() -> bool,
    ) -> Result<bool, String>;

    /// Whether any of the first `shards` shards of `name` with `uuid` has a
    /// manifest here: one read a shard, no LIST.
    ///
    /// # Errors
    ///
    /// The store failing.
    fn left_over(&self, name: &str, uuid: &str, shards: u32) -> Result<bool, String>;

    /// Removes what a release copied of shard `(name, uuid, shard)`.
    ///
    /// # Errors
    ///
    /// The store failing.
    fn reclaim(&self, at: (&str, &str, u32)) -> Result<(), String>;

    /// Lifts the write block `name` was created with while it is still the
    /// incarnation `uuid`, keeping any other setting: whether it was (false
    /// when the name holds no index or another one, left untouched).
    ///
    /// # Errors
    ///
    /// The catalog failing, or its settings kept changing.
    fn lift(&self, name: &str, uuid: &str) -> Result<bool, String>;

    /// Deletes `name` from the catalog while it is still the incarnation
    /// `uuid` and still carries the write block it was created with, its
    /// shards reclaimed as any delete's are: whether it was.
    ///
    /// # Errors
    ///
    /// The delete failing.
    fn remove(&self, name: &str, uuid: &str) -> Result<bool, String>;
}

/// What a runner is given.
pub struct Ports<'a> {
    /// The stock cluster.
    pub java: &'a dyn Java,
    /// This cluster.
    pub local: &'a dyn Local,
    /// This cluster's store, holding the release's record.
    pub store: &'a dyn BlobStore,
    /// This cluster's base.
    pub base: &'a str,
    /// Milliseconds since the epoch.
    pub now: &'a dyn Fn() -> u64,
    /// How long a renewal claims the release for.
    pub claim_millis: u64,
    /// Sleeps this many milliseconds on the runner's own clock.
    pub sleep: &'a dyn Fn(u64),
    /// How long the last steps wait.
    pub waits: Waits,
}

/// How long a release's last steps wait, in milliseconds on the runner's
/// own clock; a takeover waits again from the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waits {
    /// From this cluster's create to Java's delete, so every route node
    /// has read the create and sends the name's writes here.
    pub before_delete: u64,
    /// From Java's delete to the fence's removal, so a write a route node
    /// forwarded before has arrived or failed.
    pub fence_hold: u64,
}

impl Ports<'_> {
    /// When a claim made now runs out.
    pub(super) fn until(&self) -> u64 {
        (self.now)().saturating_add(self.claim_millis)
    }
}
