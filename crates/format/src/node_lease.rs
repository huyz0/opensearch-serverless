//! A node's lease: the register that says a node is alive, what it does,
//! and which epochs of its write log a successor must replay.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/membership/NodeLease.java`
//! (`toBytes`, `fromStream`) and `store/NodeLogEpoch.java`. The Java writes
//! compact JSON with `XContentBuilder`: the five required fields, then each
//! optional one only when set, so a lease from a node that does not publish
//! a field is byte-identical to one written before the field existed. Roles
//! are written sorted and without repeats, a blank zone is dropped, and a
//! `node_log` that is empty is left out. Unknown fields are skipped, for a
//! lease written by a newer node.
//!
//! Where the Java coerces a JSON type it never writes there (a number as
//! text, `null` as absent), or keeps the last of a repeated field, this
//! refuses: such a lease came from no shell node (`fixtures/node-leases/strict.txt`).
//!
//! `copies_short` is the Rust writer's own field, which the Java skips: see
//! the `copies` module.

use crate::error::FormatError;
use crate::json::Reader;
use crate::json::out::Out;
use fields::Fields;

mod caps;
mod copies;
mod disk;
mod drain;
mod ebs;
mod epochs;
mod fields;
mod lifetime;
mod read;

pub use caps::Caps;
pub use copies::{CopiesShort, MAX_SHORT_UUIDS};
pub use disk::DiskClass;
pub use drain::DrainPhase;
pub use ebs::{EbsHealth, EbsNamed, MAX_EBS_UUIDS};
pub use read::java_order;

const WHAT: &str = "node lease";

/// The longest lease read or written: room for the required fields, every
/// optional one and about twenty node-log epochs numbered by the clock in
/// milliseconds. A lease a Java node wrote
/// longer than this is refused, which a refresh treats as not live and a
/// liveness check as alive.
pub const MAX_LEASE_BYTES: usize = 2048;

/// One epoch of a node's write log that still holds records not yet
/// published.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeLogEpoch {
    /// The epoch; never negative.
    pub epoch: i64,
    /// Records before this have been published; never negative.
    pub trim: i64,
    /// A hint of how far records have landed; never negative.
    pub landed: i64,
}

/// A node's lease, as the Java's `NodeLease` holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeLease {
    /// The stable node identity.
    pub node_id: String,
    /// Changes on every restart, so a restarted node is told apart.
    pub ephemeral_id: String,
    /// The transport address, a hint for peers.
    pub address: String,
    /// What the node accepts, sorted as the Java writes them (by UTF-16
    /// code unit) and without repeats: keep them so with [`NodeLease::set_roles`].
    roles: Vec<String>,
    /// The expiry the writer stamped, epoch milliseconds.
    pub expires_at_millis: i64,
    /// The node's name, if it publishes one (it may be blank).
    pub name: Option<String>,
    /// The node's build version, if it publishes one.
    pub version: Option<String>,
    /// Whether a successor revoked the lease.
    pub revoked: bool,
    /// Shards held, or -1 when the lease does not say.
    pub held: i32,
    /// The most shards the node holds, or -1.
    pub cap: i32,
    /// Shards used in the last minute, or -1.
    pub in_use: i32,
    /// Shards turned away at the cap in the last minute, or -1.
    pub refused: i32,
    /// The failure domain the node runs in, never blank.
    zone: Option<String>,
    /// When the node first advertised the `search` role, epoch milliseconds;
    /// `None` when the lease does not say (a fully ramped reader).
    pub search_since: Option<i64>,
    /// How warm the node judges its cache, 0 to 1000; `None` when it does not say.
    ramp_permille: Option<i32>,
    /// The write-log epochs a successor must fence and replay, oldest first.
    pub node_log: Vec<NodeLogEpoch>,
    /// The shards this writer holds back short of copies; `None` when none
    /// (a `shards` of 0 is written as none).
    pub copies_short: Option<CopiesShort>,
    /// How full the node's disk is, for holder picks; `Ok` is not written.
    pub disk: DiskClass,
    /// How far the node's evacuation is; `None` (not written) unless the
    /// node drains.
    pub drain: Option<DrainPhase>,
    /// The node serves an open quorum log replica, for writers picking
    /// peers; false is not written.
    pub quorum: bool,
    /// The node may hold quorum log epochs in its log ensemble register: a
    /// dead lease that says so is listed dead and never pruned until a
    /// reaper collected the register; false is not written.
    pub quorum_log: bool,
    /// What this node's build serves; none is not written.
    pub caps: Caps,
    /// What the node knows of indices on node disks; empty is not written.
    pub ebs: EbsHealth,
    /// The lifetime the writer stamped on this renewal, milliseconds; `None`
    /// (not written) when the lease does not say, as from an older build.
    pub lifetime_millis: Option<i64>,
}

impl NodeLease {
    /// A lease with the required fields and nothing optional.
    pub fn new(node_id: &str, ephemeral_id: &str, address: &str, expires_at_millis: i64) -> Self {
        Self {
            // ALLOC: one lease's three ids, bounded by MAX_LEASE_BYTES when written.
            node_id: node_id.to_owned(),
            // ALLOC: as above.
            ephemeral_id: ephemeral_id.to_owned(),
            // ALLOC: as above.
            address: address.to_owned(),
            // ALLOC: none until roles are set.
            roles: Vec::new(),
            expires_at_millis,
            name: None,
            version: None,
            revoked: false,
            held: -1,
            cap: -1,
            in_use: -1,
            refused: -1,
            zone: None,
            search_since: None,
            ramp_permille: None,
            // ALLOC: none until epochs are set.
            node_log: Vec::new(),
            copies_short: None,
            disk: DiskClass::Ok,
            drain: None,
            quorum: false,
            quorum_log: false,
            caps: Caps::default(),
            ebs: EbsHealth::default(),
            lifetime_millis: None,
        }
    }

    /// Whether a successor may have to replay something of this node: its
    /// lease names S3 write-log epochs or says it may hold quorum log
    /// epochs. A dead lease that does is never pruned.
    #[must_use]
    pub fn names_epochs(&self) -> bool {
        !self.node_log.is_empty() || self.quorum_log
    }

    /// The roles, sorted and without repeats.
    pub fn roles(&self) -> &[String] {
        &self.roles
    }

    /// Sets the roles, sorted as the Java writes them and without repeats.
    pub fn set_roles<I: IntoIterator<Item = String>>(&mut self, roles: I) {
        // ALLOC: the node's roles, a handful.
        let mut roles: Vec<String> = roles.into_iter().collect();
        roles.sort_by(|a, b| java_order(a, b));
        roles.dedup();
        self.roles = roles;
    }

    /// The zone, `None` when unknown.
    pub fn zone(&self) -> Option<&str> {
        self.zone.as_deref()
    }

    /// The node's own judgement of how warm it is, 0 to 1000, `None` when unknown.
    pub fn ramp_permille(&self) -> Option<i32> {
        self.ramp_permille
    }

    /// Sets the ramp; a value outside 0 to 1000 is clamped into it.
    pub fn set_ramp_permille(&mut self, ramp: Option<i32>) {
        self.ramp_permille = ramp.map(|r| r.clamp(0, 1000));
    }

    /// Sets the zone; a blank one is unknown (`withZone`).
    pub fn set_zone(&mut self, zone: Option<String>) {
        self.zone = zone.filter(|z| !z.trim().is_empty());
    }

    /// The name to show: the node id when none, or a blank one, is published.
    pub fn display_name(&self) -> &str {
        match &self.name {
            Some(name) if !name.trim().is_empty() => name,
            _ => &self.node_id,
        }
    }

    /// When the lease was last renewed: its expiry less the lifetime it was
    /// stamped for, or less `fallback_ttl_millis` (the reader's own lease
    /// time) when it does not say.
    #[must_use]
    pub fn renewed_at_millis(&self, fallback_ttl_millis: i64) -> i64 {
        self.expires_at_millis
            .saturating_sub(self.lifetime_millis.unwrap_or(fallback_ttl_millis))
    }

    /// Whether the lease has run out by `now_millis`, the observer's clock:
    /// a revoked lease is dead whatever its expiry says.
    pub fn is_expired_at(&self, now_millis: i64) -> bool {
        self.revoked || now_millis >= self.expires_at_millis
    }

    /// Writes the lease as the Java's `toBytes`, into the front of `buf`,
    /// and returns its length.
    ///
    /// # Errors
    ///
    /// [`FormatError::TooLarge`] when the lease is longer than `buf` or than
    /// [`MAX_LEASE_BYTES`] even without `copies_short`: `actual` is the
    /// length it needs. What does not fit is cut: the `ebs` field's parts
    /// as [`EbsHealth::cuts`] orders them, then `copies_short`'s uuids,
    /// then the whole of it, then the `quorum` flag, then `lost`'s uuids
    /// and the rest of the field ([`EbsHealth::last_cuts`]).
    pub fn write(&self, buf: &mut [u8]) -> Result<usize, FormatError> {
        let cuts = self.ebs.cuts();
        let (last, earlier) = cuts.split_last().unwrap_or((&cuts[0], &[]));
        for ebs in earlier {
            match self.write_with(
                buf,
                self.copies_short
                    .as_ref()
                    .filter(|c| c.shards > 0)
                    .map(short_of),
                self.quorum,
                ebs,
            ) {
                Err(FormatError::TooLarge { .. }) => {}
                other => return other,
            }
        }
        let written = copies::fit(self.copies_short.as_ref(), |short| {
            self.write_with(buf, short, self.quorum, last)
        });
        let written = match written {
            // The quorum flag goes next: without it the node is only no
            // writer's peer, where a lease past its bound is a dead node.
            Err(FormatError::TooLarge { .. }) if self.quorum => {
                self.write_with(buf, None, false, last)
            }
            other => other,
        };
        // Last, `lost`'s uuids, then the whole field: a lease that fitted
        // before the field always fits.
        let mut written = written;
        for ebs in &last.last_cuts() {
            match written {
                Err(FormatError::TooLarge { .. }) => {
                    written = self.write_with(buf, None, false, ebs);
                }
                other => return other,
            }
        }
        written
    }

    fn write_with(
        &self,
        buf: &mut [u8],
        short: Option<(u32, &[String])>,
        quorum: bool,
        ebs: &EbsHealth,
    ) -> Result<usize, FormatError> {
        let cap = buf.len().min(MAX_LEASE_BYTES);
        let mut out = Out::new(buf.get_mut(..cap).unwrap_or_default());
        out.start_object();
        out.string_field("node_id", &self.node_id);
        out.string_field("ephemeral_id", &self.ephemeral_id);
        out.string_field("address", &self.address);
        out.start_array_field("roles");
        for role in &self.roles {
            out.string(role);
        }
        out.end_array();
        out.int_field("expires_at_millis", self.expires_at_millis);
        if let Some(name) = &self.name {
            out.string_field("name", name);
        }
        if let Some(version) = &self.version {
            out.string_field("version", version);
        }
        if self.revoked {
            out.bool_field("revoked", true);
        }
        for (field, n) in [
            ("held", self.held),
            ("cap", self.cap),
            ("in_use", self.in_use),
            ("refused", self.refused),
        ] {
            if n >= 0 {
                out.int_field(field, i64::from(n));
            }
        }
        if let Some(zone) = &self.zone {
            out.string_field("zone", zone);
        }
        if let Some(since) = self.search_since {
            out.int_field("search_since", since);
        }
        if let Some(ramp) = self.ramp_permille {
            out.int_field("ramp_permille", i64::from(ramp));
        }
        if !self.node_log.is_empty() {
            out.start_array_field("node_log");
            for epoch in &self.node_log {
                out.start_object();
                out.int_field("epoch", epoch.epoch);
                out.int_field("trim", epoch.trim);
                out.int_field("landed", epoch.landed);
                out.end_object();
            }
            out.end_array();
        }
        disk::write(&mut out, self.disk);
        drain::write(&mut out, self.drain);
        caps::write(&mut out, self.caps);
        lifetime::write(&mut out, self.lifetime_millis);
        // Never cut: a dead node's quorum log is found by it alone.
        if self.quorum_log {
            out.bool_field("quorum_log", true);
        }
        if quorum {
            out.bool_field("quorum", true);
        }
        if let Some((shards, uuids)) = short {
            copies::write(&mut out, shards, uuids);
        }
        ebs::write(&mut out, ebs);
        out.end_object();
        out.finish(WHAT)
    }

    /// Parses a lease as the Java's `fromStream` does.
    ///
    /// # Errors
    ///
    /// [`FormatError::TooLarge`] past [`MAX_LEASE_BYTES`];
    /// [`FormatError::Corrupt`] for malformed JSON, content after the lease,
    /// a missing `node_id`, `ephemeral_id` or `address`, a node-log entry
    /// without an epoch or with a negative number, a repeated field, or a
    /// field of a type the Java never writes there.
    pub fn parse(value: &[u8]) -> Result<Self, FormatError> {
        if value.len() > MAX_LEASE_BYTES {
            return Err(FormatError::TooLarge {
                what: WHAT,
                limit: MAX_LEASE_BYTES as u64,
                actual: u64::try_from(value.len()).unwrap_or(u64::MAX),
            });
        }
        let mut json = Reader::new(value, WHAT);
        json.start_object("a lease is an object")?;
        let mut fields = Fields::new();
        while let Some(field) = json.next_field()? {
            fields.read(&mut json, &field)?;
        }
        json.finish()?;
        fields.lease(&json)
    }
}

/// A `copies_short` as written whole.
fn short_of(short: &CopiesShort) -> (u32, &[String]) {
    (short.shards, short.uuids.as_slice())
}
