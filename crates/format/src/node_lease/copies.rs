//! A lease's `copies_short` (docs/specs/ebs-settings): the shards a
//! writer holds back for want of copies. The Rust writer's own field: the
//! Java skips it as unknown, and a Java digest writer drops it. It is
//! written last and only when shards are short, so a lease without it is
//! byte-identical to the Java's, and it is the one field cut to fit
//! [`super::MAX_LEASE_BYTES`]: its uuids first, then the field. It is read
//! leniently.

use super::WHAT;
use super::read::int;
use crate::error::FormatError;
use crate::json::out::Out;
use crate::json::{Reader, Token};

/// The most index uuids a lease's [`CopiesShort`] names.
pub const MAX_SHORT_UUIDS: usize = 8;

/// The shards a writer holds back for want of copies, as its lease says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopiesShort {
    /// How many shards are short; at least 1 in a lease.
    pub shards: u32,
    /// The indices those shards belong to, at most [`MAX_SHORT_UUIDS`];
    /// empty when the writer cannot name them all.
    pub uuids: Vec<String>,
}

/// Writes a lease through `write`, with the field when it fits: the whole
/// field, then the count alone, then none.
pub(super) fn fit(
    short: Option<&CopiesShort>,
    mut write: impl FnMut(Option<(u32, &[String])>) -> Result<usize, FormatError>,
) -> Result<usize, FormatError> {
    let short = short.filter(|c| c.shards > 0);
    let first = write(short.map(|c| (c.shards, c.uuids.as_slice())));
    let Some(short) = short else {
        return first;
    };
    let Err(FormatError::TooLarge { .. }) = first else {
        return first;
    };
    if !short.uuids.is_empty() {
        let cut = write(Some((short.shards, &[])));
        if !matches!(cut, Err(FormatError::TooLarge { .. })) {
            return cut;
        }
    }
    write(None)
}

/// Writes the field: the count, and the uuids when there are any.
pub(super) fn write(out: &mut Out<'_>, shards: u32, uuids: &[String]) {
    out.start_object_field("copies_short");
    out.int_field("shards", i64::from(shards));
    if !uuids.is_empty() {
        out.start_array_field("uuids");
        for uuid in uuids {
            out.string(uuid);
        }
        out.end_array();
    }
    out.end_object();
}

/// `copies_short`, read leniently: the field only informs health, so a
/// shape this reader does not know (not an object, no `shards` count, a
/// repeat inside it, uuids that are not strings) reads as none rather than
/// refusing the lease, whose node log a successor needs. A 0 reads as none,
/// uuids past [`MAX_SHORT_UUIDS`] are dropped and unknown fields skipped.
/// Bytes that are not JSON still refuse the lease, as anywhere in it.
pub(super) fn read(json: &mut Reader<'_>) -> Result<Option<CopiesShort>, FormatError> {
    if !json.next_is_object() {
        json.skip_value()?;
        return Ok(None);
    }
    let raw = json.raw_object("copies_short is an object")?;
    Ok(short_fields(&mut Reader::new(raw, WHAT)).ok().flatten())
}

fn short_fields(json: &mut Reader<'_>) -> Result<Option<CopiesShort>, FormatError> {
    json.start_object("copies_short is an object")?;
    let (mut shards, mut uuids) = (None, None);
    while let Some(field) = json.next_field()? {
        match field.as_ref() {
            "shards" => {
                let n = u32::try_from(int(json)?)
                    .map_err(|_| json.error("copies_short's shards is a count"))?;
                if shards.replace(n).is_some() {
                    return Err(json.error("a copies_short field is repeated"));
                }
            }
            "uuids" => {
                if uuids.replace(short_uuids(json)?).is_some() {
                    return Err(json.error("a copies_short field is repeated"));
                }
            }
            _ => json.skip_value()?,
        }
    }
    json.finish()?;
    let Some(shards) = shards else {
        return Err(json.error("copies_short has no shards"));
    };
    Ok((shards > 0).then(|| CopiesShort {
        shards,
        uuids: uuids.unwrap_or_default(),
    }))
}

fn short_uuids(json: &mut Reader<'_>) -> Result<Vec<String>, FormatError> {
    if json.expect_token()? != Token::StartArray {
        return Err(json.error("copies_short's uuids is an array"));
    }
    // ALLOC: at most MAX_SHORT_UUIDS uuids, within MAX_LEASE_BYTES.
    let mut uuids = Vec::new();
    loop {
        match json.expect_token()? {
            Token::EndArray => return Ok(uuids),
            Token::Str(s) if uuids.len() < MAX_SHORT_UUIDS => uuids.push(s.into_owned()),
            Token::Str(_) => {}
            _ => return Err(json.error("a copies_short uuid is a string")),
        }
    }
}
