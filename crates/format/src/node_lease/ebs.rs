//! A lease's `ebs` (docs/specs/ebs-health D5): what a node knows of the
//! indices kept on node disks, for health with no request. The Rust
//! node's own field: the Java skips it as unknown. It is written after
//! `copies_short`, only when something is set, so a lease without it is
//! byte-identical to before, and read leniently: a shape this reader does
//! not know reads as none.
//!
//! `lost` names the indices whose lines a repair walk found no copy of,
//! `waiting` those whose lines wait for copies (in their grace or past it), `held` the
//! indices the node keeps copies of, and `degraded` that the node's open
//! quorum epoch has both peers in one zone. Cut to fit
//! [`super::MAX_LEASE_BYTES`]: `held`'s uuids, `waiting`'s, then `held`,
//! then `waiting` ([`EbsHealth::cuts`]); `lost` and `degraded` go only
//! after `copies_short` and the quorum flag, `lost`'s uuids first
//! ([`EbsHealth::last_cuts`]), so a lease that fits without the field
//! always fits.

use super::WHAT;
use super::read::int;
use crate::error::FormatError;
use crate::json::out::Out;
use crate::json::{Reader, Token};

/// The most index uuids each part of an [`EbsHealth`] names.
pub const MAX_EBS_UUIDS: usize = 8;

/// A count and up to [`MAX_EBS_UUIDS`] of the indices it is about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EbsNamed {
    /// How many: shards for `lost` and `waiting`, indices for `held`; at
    /// least 1 in a lease.
    pub count: u32,
    /// Index uuids, at most [`MAX_EBS_UUIDS`]; empty when cut or when the
    /// node cannot name them all.
    pub uuids: Vec<String>,
}

impl EbsNamed {
    /// Whether `uuid` is named.
    #[must_use]
    pub fn names(&self, uuid: &str) -> bool {
        self.uuids.iter().any(|u| u == uuid)
    }
}

/// What a node's lease says of indices on node disks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EbsHealth {
    /// Shards of indices a repair walk found no copy of.
    pub lost: Option<EbsNamed>,
    /// Shards of indices whose lines wait for copies, in their grace or past it.
    pub waiting: Option<EbsNamed>,
    /// Indices the node keeps copies of.
    pub held: Option<EbsNamed>,
    /// The node's open quorum epoch has both peers in one zone.
    pub degraded: bool,
}

impl EbsHealth {
    /// Whether nothing is set (a part with a count of 0 counts as unset).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.degraded
            && [&self.lost, &self.waiting, &self.held]
                .iter()
                .all(|p| unset(p))
    }

    /// The field as written whole, then each cut in order: `held`'s
    /// uuids, `waiting`'s, `held`, `waiting`. The last keeps only `lost`
    /// and `degraded`.
    #[must_use]
    pub fn cuts(&self) -> [Self; 5] {
        let strip = |p: &Option<EbsNamed>| {
            p.as_ref().map(|n| EbsNamed {
                count: n.count,
                // ALLOC: none.
                uuids: Vec::new(),
            })
        };
        let whole = self.clone();
        let held_bare = Self {
            held: strip(&self.held),
            ..whole.clone()
        };
        let both_bare = Self {
            waiting: strip(&self.waiting),
            ..held_bare.clone()
        };
        let no_held = Self {
            held: None,
            ..both_bare.clone()
        };
        let no_waiting = Self {
            waiting: None,
            ..no_held.clone()
        };
        [whole, held_bare, both_bare, no_held, no_waiting]
    }

    /// What is cut after `copies_short` and the quorum flag, so a lease
    /// that fits without the field always fits: `lost`'s uuids (none
    /// named reads as every index), then the whole field.
    #[must_use]
    pub fn last_cuts(&self) -> [Self; 2] {
        let lost_bare = Self {
            lost: self.lost.as_ref().map(|n| EbsNamed {
                count: n.count,
                // ALLOC: none.
                uuids: Vec::new(),
            }),
            ..self.clone()
        };
        [lost_bare, Self::default()]
    }
}

fn unset(part: &Option<EbsNamed>) -> bool {
    part.as_ref().is_none_or(|n| n.count == 0)
}

/// Writes the field, when anything is set.
pub(super) fn write(out: &mut Out<'_>, ebs: &EbsHealth) {
    if ebs.is_empty() {
        return;
    }
    out.start_object_field("ebs");
    for (name, count, part) in [
        ("lost", "shards", &ebs.lost),
        ("waiting", "shards", &ebs.waiting),
        ("held", "indices", &ebs.held),
    ] {
        let Some(part) = part.as_ref().filter(|n| n.count > 0) else {
            continue;
        };
        out.start_object_field(name);
        out.int_field(count, i64::from(part.count));
        if !part.uuids.is_empty() {
            out.start_array_field("uuids");
            for uuid in part.uuids.iter().take(MAX_EBS_UUIDS) {
                out.string(uuid);
            }
            out.end_array();
        }
        out.end_object();
    }
    if ebs.degraded {
        out.bool_field("degraded", true);
    }
    out.end_object();
}

/// `ebs`, read leniently: it only informs health, so a shape this reader
/// does not know reads as none rather than refusing the lease. Uuids past
/// [`MAX_EBS_UUIDS`] are dropped, unknown fields skipped and a count of 0
/// reads as an unset part. Bytes that are not JSON still refuse the lease.
pub(super) fn read(json: &mut Reader<'_>) -> Result<EbsHealth, FormatError> {
    if !json.next_is_object() {
        json.skip_value()?;
        return Ok(EbsHealth::default());
    }
    let raw = json.raw_object("ebs is an object")?;
    Ok(fields(&mut Reader::new(raw, WHAT)).unwrap_or_default())
}

fn fields(json: &mut Reader<'_>) -> Result<EbsHealth, FormatError> {
    json.start_object("ebs is an object")?;
    let mut out = EbsHealth::default();
    while let Some(field) = json.next_field()? {
        let (slot, count) = match field.as_ref() {
            "lost" => (&mut out.lost, "shards"),
            "waiting" => (&mut out.waiting, "shards"),
            "held" => (&mut out.held, "indices"),
            "degraded" => {
                out.degraded = json.expect_token()? == Token::Bool(true);
                continue;
            }
            _ => {
                json.skip_value()?;
                continue;
            }
        };
        if slot.is_some() {
            return Err(json.error("an ebs field is repeated"));
        }
        *slot = named(json, count)?;
    }
    json.finish()?;
    Ok(out)
}

fn named(json: &mut Reader<'_>, count_field: &str) -> Result<Option<EbsNamed>, FormatError> {
    json.start_object("an ebs part is an object")?;
    // ALLOC: at most MAX_EBS_UUIDS uuids kept; past them, none.
    let (mut count, mut uuids, mut over) = (None, Vec::new(), false);
    while let Some(field) = json.next_field()? {
        if field.as_ref() == count_field {
            let n = u32::try_from(int(json)?).map_err(|_| json.error("an ebs count"))?;
            count = Some(n);
        } else if field.as_ref() == "uuids" {
            if json.expect_token()? != Token::StartArray {
                return Err(json.error("ebs uuids is an array"));
            }
            loop {
                match json.expect_token()? {
                    Token::EndArray => break,
                    // ALLOC: at most MAX_EBS_UUIDS uuids, within MAX_LEASE_BYTES.
                    Token::Str(s) if uuids.len() < MAX_EBS_UUIDS => uuids.push(s.into_owned()),
                    // More than can be named: read as none named.
                    Token::Str(_) => over = true,
                    _ => return Err(json.error("an ebs uuid is a string")),
                }
            }
        } else {
            json.skip_value()?;
        }
    }
    let count = count.ok_or_else(|| json.error("an ebs part has no count"))?;
    if over {
        uuids.clear();
    }
    Ok((count > 0).then_some(EbsNamed { count, uuids }))
}
