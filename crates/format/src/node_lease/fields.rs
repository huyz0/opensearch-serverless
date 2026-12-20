//! Reading a lease's fields, each at most once, as the Java's
//! `fromStream` does.

use super::read::{int, lenient_true, roles, text};
use super::{
    Caps, CopiesShort, DiskClass, DrainPhase, EbsHealth, NodeLease, NodeLogEpoch, caps, copies,
    disk, drain, ebs, epochs, lifetime,
};
use crate::error::FormatError;
use crate::json::{Reader, Token};

/// The fields read so far, each at most once.
pub(super) struct Fields {
    seen: u32,
    node_id: Option<String>,
    ephemeral_id: Option<String>,
    address: Option<String>,
    roles: Vec<String>,
    expires: i64,
    name: Option<String>,
    version: Option<String>,
    revoked: bool,
    counts: [i32; 4],
    zone: Option<String>,
    search_since: Option<i64>,
    ramp: Option<i64>,
    node_log: Vec<NodeLogEpoch>,
    copies_short: Option<CopiesShort>,
    disk: DiskClass,
    drain: Option<DrainPhase>,
    quorum: bool,
    quorum_log: bool,
    caps: Caps,
    ebs: EbsHealth,
    lifetime: Option<i64>,
}

const FIELDS: [&str; 24] = [
    "node_id",
    "ephemeral_id",
    "address",
    "roles",
    "expires_at_millis",
    "name",
    "version",
    "revoked",
    "held",
    "cap",
    "in_use",
    "refused",
    "zone",
    "node_log",
    "search_since",
    "ramp_permille",
    "copies_short",
    "disk",
    "quorum",
    "quorum_log",
    "drain",
    "caps",
    "ebs",
    "lifetime_millis",
];

impl Fields {
    pub(super) fn new() -> Self {
        Self {
            seen: 0,
            node_id: None,
            ephemeral_id: None,
            address: None,
            // ALLOC: none until roles are read.
            roles: Vec::new(),
            expires: 0,
            name: None,
            version: None,
            revoked: false,
            // Absent shard counts are -1, as the Java's defaults.
            counts: [-1; 4],
            zone: None,
            search_since: None,
            ramp: None,
            // ALLOC: none until epochs are read.
            node_log: Vec::new(),
            copies_short: None,
            disk: DiskClass::Ok,
            drain: None,
            quorum: false,
            quorum_log: false,
            caps: Caps::default(),
            ebs: EbsHealth::default(),
            lifetime: None,
        }
    }

    pub(super) fn read(&mut self, json: &mut Reader<'_>, field: &str) -> Result<(), FormatError> {
        let Some(at) = FIELDS.iter().position(|f| *f == field) else {
            return json.skip_value();
        };
        let bit = 1u32 << at;
        if self.seen & bit != 0 {
            return Err(json.error("a lease field is repeated"));
        }
        self.seen |= bit;
        match at {
            0 => self.node_id = Some(text(json)?),
            1 => self.ephemeral_id = Some(text(json)?),
            2 => self.address = Some(text(json)?),
            3 => self.roles = roles(json)?,
            4 => self.expires = int(json)?,
            5 => self.name = Some(text(json)?),
            6 => self.version = Some(text(json)?),
            7 => {
                let Token::Bool(revoked) = json.expect_token()? else {
                    return Err(json.error("revoked is a boolean"));
                };
                self.revoked = revoked;
            }
            8..=11 => {
                let n = i32::try_from(int(json)?)
                    .map_err(|_| json.error("a lease's shard count is an int"))?;
                if let Some(slot) = self.counts.get_mut(at.saturating_sub(8)) {
                    *slot = n;
                }
            }
            12 => self.zone = Some(text(json)?),
            13 => self.node_log = epochs::epochs(json)?,
            14 => self.search_since = Some(int(json)?),
            15 => self.ramp = Some(int(json)?),
            16 => self.copies_short = copies::read(json)?,
            17 => self.disk = disk::read(json)?,
            // Lenient, as the other Rust-only fields: only `true` counts.
            18 => self.quorum = lenient_true(json)?,
            19 => self.quorum_log = lenient_true(json)?,
            20 => self.drain = drain::read(json)?,
            21 => self.caps = caps::read(json)?,
            22 => self.ebs = ebs::read(json)?,
            23 => self.lifetime = lifetime::read(json)?,
            // Every position of FIELDS has its arm above.
            _ => return json.skip_value(),
        }
        Ok(())
    }

    pub(super) fn lease(self, json: &Reader<'_>) -> Result<NodeLease, FormatError> {
        let (Some(node_id), Some(ephemeral_id), Some(address)) =
            (self.node_id, self.ephemeral_id, self.address)
        else {
            return Err(json.error("a lease needs node_id, ephemeral_id and address"));
        };
        let [held, cap, in_use, refused] = self.counts.map(|n| if n < 0 { -1 } else { n });
        let mut lease = NodeLease {
            node_id,
            ephemeral_id,
            address,
            // ALLOC: none; set below.
            roles: Vec::new(),
            expires_at_millis: self.expires,
            name: self.name,
            version: self.version,
            revoked: self.revoked,
            held,
            cap,
            in_use,
            refused,
            zone: None,
            search_since: self.search_since,
            ramp_permille: None,
            node_log: self.node_log,
            copies_short: self.copies_short,
            disk: self.disk,
            drain: self.drain,
            quorum: self.quorum,
            quorum_log: self.quorum_log,
            caps: self.caps,
            ebs: self.ebs,
            lifetime_millis: self.lifetime,
        };
        lease.set_ramp_permille(
            self.ramp
                .map(|r| i32::try_from(r.clamp(0, 1000)).unwrap_or(0)),
        );
        lease.set_roles(self.roles);
        lease.set_zone(self.zone);
        Ok(lease)
    }
}
