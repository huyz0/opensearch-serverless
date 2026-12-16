//! Live branches over independently ordered publication journals.
mod access;
pub use access::{Access, Ticket};
pub use recovery::AccessStatus;
mod checkpoint;
mod control;
mod gc;
mod global;
pub use global::CutStep;
mod lanes;
mod logical;
mod sweep;
mod versioned;
mod wide;
pub use wide::{Partitions, WIDE};

/// Number of persistent publication partitions in the partitions-v1 layout.
/// This limits independent publication streams, not the membership size.
pub const PARTITIONS: usize = 64;

/// Stable partition of a shard. The live membership only determines who
/// serves the partition. Changing this hash requires a new layout version.
pub fn partition(index: &str, shard: u32) -> u8 {
    let hash = crate::murmur3(&[index]).cast_unsigned();
    let mixed = hash.wrapping_add(shard.wrapping_mul(0x9e37_79b9));
    mixed.to_le_bytes()[0] & 63
}
/// Rendezvous score for a virtual journal. Prefer the producer of the
/// node pack stream in this partition so unrelated shards do not compete
/// with its pack uploads. Ties use the cluster's normal node ID order.
pub fn publication_weight(node_id: &str, journal: i32) -> i32 {
    if i32::from(partition(node_id, 0)) == journal {
        return i32::MAX;
    }
    let mut buf = [0u8; 12];
    let mut remaining = &mut buf[..];
    let _ = std::io::Write::write_fmt(&mut remaining, format_args!("{journal}"));
    let used = 12usize.saturating_sub(remaining.len());
    let number = std::str::from_utf8(&buf[..used]).unwrap_or_default();
    crate::murmur3(&[node_id, "/branch-partition-v1/", number]).min(i32::MAX - 1)
}

mod lifetime;
pub(super) use lifetime::Session;
mod recovery;
pub use recovery::{BranchStatus, RegistryUsage};
mod packs;
mod security;
pub use security::MOVED;
mod store;
mod tree;

use super::*;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tree::{Cache, Record};

const BAD: BlobError = BlobError::Protocol("invalid live publication");
const CONTROL_LIMIT: usize = 256 * 1024;

fn physical_error(e: BlobError) -> BlobError {
    if e == BlobError::NotFound {
        BlobError::Unavailable
    } else {
        e
    }
}

fn token() -> BlobResult<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| BlobError::Unavailable)?;
    // ALLOC: one 32-byte random object identifier.
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

struct Catalog {
    versions: Option<versioned::Head>,
    lane: usize,
    wide: bool,
    logical: bool,
    base: String,
    marker: String,
    journal: String,
    backing: Arc<dyn BlobStore>,
    // Monotone lower bound sampled without taking a publisher lock.
    tip: AtomicU64,
    verify_through: AtomicU64,
    cache: Mutex<Cache>,
    writer: Mutex<()>,
    evidence: checkpoint::Evidence,
    dirty: AtomicBool,
}

/// A source deployment. Hosts share only the object store. The disposable
/// path cache never authorizes a mutation without a conditional creation.
#[derive(Clone)]
pub struct LiveStore {
    values: Arc<std::sync::OnceLock<store::Values>>,
    deployment: Arc<str>,
    process: Option<Arc<access::Process>>,
    drains: Arc<Mutex<lifetime::Drains>>,
    expiry_due: Arc<AtomicU64>,
    recovery_due: Arc<AtomicU64>,
    deferred_gc: Arc<AtomicU64>,
    gc_generation: Arc<AtomicU64>,
    gc_turn: Arc<AtomicU64>,
    sweep: Arc<Mutex<sweep::Sweep>>,
    recovery_offset: Arc<std::sync::atomic::AtomicUsize>,
    recoverable: bool,
    opened_generation: u64,
    catalog: Arc<Catalog>,
    observer: Arc<checkpoint::Observer>,
    watch: Arc<global::Watch>,
    lanes: Arc<[Arc<Catalog>]>,
    writers: Arc<[String]>,
    partitioned: bool,
    cut: Option<Arc<[u64]>>,
    local: Option<String>,
    // Whether `security/` keys are journaled (ADR 0216).
    security: Arc<AtomicBool>,
}

struct Control {
    versioned: bool,
    logical: bool,
    retain_small: bool,
    lifetimes: lifetime::Lifetimes,
    requests: recovery::Requests,
    pending: Option<logical::Reservation>,
    generation: u64,
    id: String,
    writers: Vec<String>,
    partitioned: bool,
    cursor: Vec<u64>,
    next_lane: usize,
    pins: std::collections::BTreeMap<String, (Option<Vec<u64>>, String)>,
    security: bool,
}

impl Catalog {
    fn control(&self) -> BlobResult<Control> {
        Control::load(self.backing.as_ref(), &self.marker)
    }
    fn slot(&self, rev: u64) -> String {
        // ALLOC: one fixed-width object name.
        if self.versions.is_some() {
            self.journal.clone()
        } else if self.wide {
            wide::slot(&self.journal, self.lane, rev)
        } else {
            // ALLOC: journal prefix and 20 revision digits.
            format!("{}{:020}", self.journal, u64::MAX.saturating_sub(rev))
        }
    }
    fn latest(&self) -> BlobResult<u64> {
        if self.versions.is_some() {
            return self.current_version();
        }
        if self.wide {
            return self.probe_tip();
        }
        let mut latest = 0;
        // LIST: reverse ordering makes tip discovery a single one-key page.
        let page = self
            .backing
            .list_prefix(&self.journal, None, 1, &mut |k, _| {
                if let Some(n) = k
                    .strip_prefix(&self.journal)
                    .and_then(|s| s.parse::<u64>().ok())
                {
                    latest = u64::MAX.saturating_sub(n);
                }
            })?;
        if latest == 0 && page.keys != 0 {
            return Err(BAD);
        }
        Ok(latest)
    }
    fn refresh(&self) -> BlobResult<u64> {
        let latest = self.latest()?;
        Ok(self.tip.fetch_max(latest, Ordering::AcqRel).max(latest))
    }
}

impl LiveStore {
    /// Provision a source with stable partitions and dynamic writer membership.
    ///
    /// # Errors
    /// Invalid or occupied prefix or storage failure.
    pub fn initialize_serverless(backing: &dyn BlobStore, base: &str) -> BlobResult<()> {
        // ALLOC: no writer identifiers are persisted.
        Self::provision(backing, base, Vec::new(), PARTITIONS)
    }

    /// Provision 4096 journals with batched tip discovery.
    ///
    /// # Errors
    /// Invalid or occupied prefix or storage failure.
    pub fn initialize_wide(backing: &dyn BlobStore, base: &str) -> BlobResult<()> {
        // ALLOC: empty roster, membership stays external.
        Self::provision(backing, base, Vec::new(), WIDE)
    }

    /// Provision a wide source with logical-time captures under continuous writes.
    ///
    /// # Errors
    /// Invalid or occupied prefix or storage failure.
    pub fn initialize_logical(backing: &dyn BlobStore, base: &str) -> BlobResult<()> {
        // ALLOC: no fixed writer roster.
        Self::provision_layout(backing, base, Vec::new(), WIDE, true, false, false)
    }

    /// Provision a logical source retaining superseded metadata records
    /// up to 4 KiB as permanent receipts, including their original bytes.
    ///
    /// # Errors
    /// Invalid or occupied prefix or storage failure.
    pub fn initialize_retained(backing: &dyn BlobStore, base: &str) -> BlobResult<()> {
        // ALLOC: empty roster for the logical layout.
        Self::provision_layout(backing, base, Vec::new(), WIDE, true, true, false)
    }

    /// Provision independent CAS heads in a bucket with versioning enabled.
    /// # Errors
    /// Unsupported storage, occupied prefix, or failed validation.
    pub fn initialize_versioned(backing: &dyn BlobStore, base: &str) -> BlobResult<()> {
        versioned::storage(backing)?.enabled()?;
        // ALLOC: no fixed roster.
        Self::provision_layout(backing, base, Vec::new(), WIDE, true, false, true)
    }
    /// Durable placement scheme shared by storage and peer routing.
    pub fn partitions(&self) -> Option<Partitions> {
        self.partitioned.then_some(if self.catalog.wide {
            Partitions::Wide
        } else {
            Partitions::Standard
        })
    }

    /// Whether shard placement should use virtual partitions.
    pub fn partitioned(&self) -> bool {
        self.partitioned
    }

    /// Provision a legacy single-journal deployment.
    ///
    /// # Errors
    /// Invalid or occupied prefix, or storage failure.
    pub fn initialize(backing: &dyn BlobStore, base: &str) -> BlobResult<()> {
        // ALLOC: no roster for a single journal.
        Self::provision(backing, base, Vec::new(), 0)
    }
    fn provision(
        backing: &dyn BlobStore,
        base: &str,
        writers: Vec<String>,
        partitions: usize,
    ) -> BlobResult<()> {
        Self::provision_layout(backing, base, writers, partitions, false, false, false)
    }
    fn provision_layout(
        backing: &dyn BlobStore,
        base: &str,
        writers: Vec<String>,
        partitions: usize,
        logical: bool,
        retain_small: bool,
        versioned: bool,
    ) -> BlobResult<()> {
        validate(base, None)?;
        // LIST: check emptiness only at provisioning.
        if backing.list_prefix(base, None, 1, &mut |_, _| {})?.keys != 0 {
            return Err(BlobError::Conflict);
        }
        // ALLOC: one marker name and fixed deployment id.
        let marker = [base, "branch-live-v1"].concat();
        // ALLOC: one cursor per configured journal.
        let mut state = Control {
            versioned,
            logical,
            retain_small,
            lifetimes: Default::default(),
            requests: Default::default(),
            pending: None,
            generation: 0,
            next_lane: 0,
            id: token()?,
            // ALLOC: fixed by the selected layout, at most WIDE cursors.
            cursor: vec![0; partitions.max(writers.len()).max(1)],
            partitioned: partitions != 0,
            writers,
            pins: Default::default(),
            security: true,
        };
        state.persist(backing, &marker)
    }

    /// Open either layout using its durable writer roster.
    ///
    /// # Errors
    /// Missing marker, incompatible layout or failed discovery.
    pub fn open(backing: Arc<dyn BlobStore>, base: &str) -> BlobResult<Self> {
        Self::load(backing, base, false)
    }

    /// Open an administrative or child view without an eager wide scan.
    /// Reads validate the successor, pinned views use their durable cuts
    /// and peer captures still require proof for every journal. Use
    /// [Self::open] for writers and restart recovery of abandoned work.
    ///
    /// # Errors
    /// Missing marker, unsupported layout or failed control read.
    pub fn open_view(backing: Arc<dyn BlobStore>, base: &str) -> BlobResult<Self> {
        Self::load(backing, base, true)
    }

    /// Source prefix.
    pub fn base(&self) -> &str {
        &self.catalog.base
    }

    /// Consume the local janitor wakeup hint. A manual pass needs no hint.
    pub fn take_dirty(&self) -> bool {
        let deadline = self.deferred_gc.load(Ordering::Acquire);
        let mut pending = deadline != 0
            && logical::now().is_ok_and(|now| now >= deadline)
            && self
                .deferred_gc
                .compare_exchange(deadline, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok();
        for c in self.lanes.iter() {
            pending |= c.dirty.swap(false, Ordering::Relaxed);
        }
        pending
    }

    /// Arrange another bounded janitor pass after a full page or transient failure.
    pub fn request_collection(&self) {
        self.catalog.dirty.store(true, Ordering::Relaxed);
    }

    /// Capture published state. The control CAS fences concurrent collection.
    ///
    /// # Errors
    /// Duplicate name, invalid descriptor, concurrent control change or storage failure.
    pub fn fork(
        &self,
        name: &str,
        index: Option<&str>,
        check: impl FnOnce(&[u8]) -> BlobResult<()>,
    ) -> BlobResult<()> {
        if !self.security_journaled() {
            return Err(BlobError::InvalidArgument(
                "journal the source's security first: oss-node branch journal-security",
            ));
        }
        if self.catalog.logical {
            return self.logical_fork(name, index, check, false, |_, _| {});
        }
        self.pin(name, index, check, || self.snapshot())
    }
    fn pin(
        &self,
        name: &str,
        index: Option<&str>,
        check: impl FnOnce(&[u8]) -> BlobResult<()>,
        capture: impl FnOnce() -> BlobResult<Vec<u64>>,
    ) -> BlobResult<()> {
        root(name)?;
        validate(self.base(), index)?;
        if self.recoverable {
            return Err(INVALID);
        }
        let mut control = self.catalog.control()?;
        if control.pins.contains_key(name) {
            return Err(BlobError::Conflict);
        }
        let cut = capture()?;
        self.check_descriptor(index, check, &cut)?;
        // ALLOC: two validated names.
        control
            .pins
            .insert(name.to_owned(), (Some(cut), index.unwrap_or("").to_owned()));
        control.save(&self.catalog)
    }
    fn check_descriptor(
        &self,
        index: Option<&str>,
        check: impl FnOnce(&[u8]) -> BlobResult<()>,
        cut: &[u64],
    ) -> BlobResult<()> {
        if let Some(i) = index {
            let mut view = self.clone();
            // ALLOC: one fixed-width cut vector.
            view.cut = Some(cut.into());
            // ALLOC: one bounded logical name.
            let key = [self.base(), "indices/", i].concat();
            let len = view
                .head(&key)?
                .ok_or(BlobError::NotFound)?
                .len
                .saturating_sub(8);
            let size = usize::try_from(len).map_err(|_| BAD)?;
            if size > crate::register::MAX_REGISTER_VALUE {
                return Err(BAD);
            }
            // ALLOC: one selected descriptor bounded by MAX_REGISTER_VALUE.
            let mut buf = vec![0; size];
            let read = view.read_register(&key, &mut buf)?.ok_or(BAD)?;
            check(&buf[..read.len])?;
        }
        Ok(())
    }

    /// Mount an isolated child with a fixed parent revision.
    ///
    /// # Errors
    /// Missing or retired branch, or storage failure.
    pub fn mount(&self, name: &str) -> BlobResult<BranchStore> {
        root(name)?;
        let mut control = self.catalog.control()?;
        let session = lifetime::Session::enter(
            &self.catalog,
            &mut control,
            name,
            self.process.as_ref().map(|p| p.id.as_str()),
        )?;
        let Some((Some(cut), scope)) = control.pins.remove(name) else {
            return Err(BlobError::NotFound);
        };
        if !control.security {
            // Forked before security was journaled: its cut has none, and a
            // view of an unjournaled source would read the live policy.
            return Err(BlobError::InvalidArgument(
                "this branch predates detached security (ADR 0216): retire it",
            ));
        }
        let index = (!scope.is_empty()).then_some(scope);
        let local = control.local(name);
        // ALLOC: one view and two bounded prefixes.
        let mut view = self.clone();
        view.cut = Some(cut.into());
        view.local = Some(local.clone());
        Ok(BranchStore {
            session: session.map(|s| Mutex::new(Some(s))),
            inner: Arc::new(view),
            local,
            // ALLOC: one validated source prefix.
            source: self.base().to_owned(),
            index,
            inherited: KnownVersions::default(),
            adapt: |_, _, _, len| Ok(len),
        })
    }

    /// Release a stopped child's pin. Its name stays reserved.
    ///
    /// # Errors
    /// Unknown name, concurrent change or storage failure.
    pub fn retire(&self, name: &str) -> BlobResult<()> {
        let mut control = self.catalog.control()?;
        control.close(name)?;
        control.save(&self.catalog)?;
        self.observe_drains(&control)?;
        self.catalog.dirty.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn indexed(&self, key: &str) -> BlobResult<bool> {
        check_key(key)?;
        if self.local.as_ref().is_some_and(|p| key.starts_with(p)) {
            return Ok(false);
        }
        let k = key.strip_prefix(self.base()).ok_or(INVALID)?;
        if k.contains('\0')
            || k.starts_with("branch-live-v1")
            || k.starts_with("live-journal-v2")
            || k.starts_with("live-journal-v3")
            || k.is_empty()
        {
            return Err(INVALID);
        }
        Ok([
            "indices/",
            "segments/",
            "shards/",
            "packs/",
            "buckets/",
            "bucket-open/",
            "templates/",
            "cluster/config/",
        ]
        .iter()
        .any(|p| k.starts_with(p))
            || (k.starts_with("security/") && self.security.load(Ordering::Acquire)))
    }
}
