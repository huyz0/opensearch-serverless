//! Queries on an `ip` field: `IpFieldMapper.IpFieldType.termQuery`,
//! `termsQuery` and `rangeQuery`, with `InetAddresses.forString` and
//! `parseCidr` and `InetAddressPoint.newPrefixQuery`, `nextUp` and
//! `nextDown`, at OpenSearch 3.10.0. Each is the point query alone: the
//! index-or-doc-values form matches the same documents.

use lucene_search::extended_query::{ExtendedQuery, PointInSetQuery, PointRangeQuery};
use lucene_search::{BooleanQuery, Clause, ConstantScoreQuery};
use oss_doc::ip::{self, Encoded};

use crate::dsl::Value;
use crate::failure::Failure;
use crate::lucene_query::{match_none, point};

/// `InetAddressPoint.MIN_VALUE` (`::`) and `MAX_VALUE`, encoded.
const MIN: Encoded = [0; 16];
const MAX: Encoded = [0xff; 16];

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// `InetAddresses.forString`: the address's 16 bytes.
pub(crate) fn parse(text: &str) -> Result<Encoded, Failure> {
    // ALLOC: error path; one message.
    ip::parse(text).ok_or_else(|| illegal(format!("'{text}' is not an IP string literal.")))
}

/// Whether `bytes` is an IPv4 address: `forString` gives an `Inet4Address`.
fn is_v4(bytes: &Encoded) -> bool {
    bytes[..12] == [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff]
}

/// `InetAddresses.parseCidr` then `InetAddressPoint.newPrefixQuery`'s
/// corners: the bits after the prefix cleared, then set.
// ARITH: none; the bit index is below 128.
#[allow(clippy::arithmetic_side_effects)]
pub(crate) fn cidr(text: &str) -> Result<(Encoded, Encoded), Failure> {
    // `String.split("/")` drops trailing empty parts.
    // ALLOC: one entry a part of one value's text.
    let mut fields: Vec<&str> = text.split('/').collect();
    while fields.last().is_some_and(|f| f.is_empty()) {
        fields.pop();
    }
    let [address, prefix] = fields[..] else {
        // ALLOC: error path; one message.
        return Err(illegal(format!("Expected [ip/prefix] but was [{text}]")));
    };
    let bytes = parse(address)?;
    let v4 = is_v4(&bytes);
    if address.contains(':') && v4 {
        // ALLOC: error path; one message.
        return Err(illegal(format!(
            "CIDR notation is not allowed with IPv6-mapped IPv4 address [{address} as it \
             introduces ambiguity as to whether the prefix length should be interpreted as a v4 \
             prefix length or a v6 prefix length"
        )));
    }
    let length: i32 = prefix.parse().map_err(|_| {
        Failure::plain(
            "number_format_exception",
            // ALLOC: error path; one message.
            format!("For input string: \"{prefix}\""),
        )
    })?;
    let bits: i32 = if v4 { 32 } else { 128 };
    if !(0..=bits).contains(&length) {
        // ALLOC: error path; one message.
        return Err(illegal(format!(
            "Illegal prefix length [{length}] in [{text}]. Must be 0-32 for IPv4 ranges, 0-128 \
             for IPv6 ranges"
        )));
    }
    // An IPv4 prefix counts the four bytes after the mapped prefix.
    let from = usize::try_from(length + 128 - bits).unwrap_or(128);
    let (mut lower, mut upper) = (bytes, bytes);
    for i in from..128 {
        let m = 1u8 << (7 - (i & 7));
        lower[i >> 3] &= !m;
        upper[i >> 3] |= m;
    }
    Ok((lower, upper))
}

fn range_query(field: &str, lower: Encoded, upper: Encoded) -> Result<Clause, Failure> {
    // ALLOC: the two 16-byte corners, once a query.
    let (lower, upper) = (lower.to_vec(), upper.to_vec());
    point(PointRangeQuery::new(field, 1, lower, upper))
}

/// `termQuery`: one address, or a CIDR block when the text holds a `/`.
pub(crate) fn term(field: &str, value: &Value) -> Result<Clause, Failure> {
    let text = value.text();
    if text.contains('/') {
        let (lower, upper) = cidr(text)?;
        return range_query(field, lower, upper);
    }
    let bytes = parse(text)?;
    range_query(field, bytes, bytes)
}

fn constant(inner: Clause) -> Clause {
    // ALLOC: one box a constant-score query.
    Clause::ConstantScore(Box::new(ConstantScoreQuery::new(inner, 1.0)))
}

fn union(clauses: Vec<Clause>) -> Clause {
    let q = BooleanQuery {
        should: clauses,
        ..BooleanQuery::default()
    };
    // ALLOC: one box a bool of an ip field's queries.
    Clause::Boolean(Box::new(q))
}

/// `termsQuery`: the addresses as one exact or set query, the CIDR blocks as
/// one range or a constant-scored union of them, and both as a constant-scored union.
pub(crate) fn terms(field: &str, values: &[Value]) -> Result<Clause, Failure> {
    // ALLOC: one entry a value, bounded by the body's recording.
    let mut ips = Vec::new();
    // ALLOC: one entry a value, bounded by the body's recording.
    let mut masks = Vec::new();
    for v in values {
        let text = v.text();
        if text.contains('/') {
            masks.push(cidr(text)?);
        } else {
            ips.push(parse(text)?);
        }
    }
    // ALLOC: at most two queries.
    let mut queries = Vec::with_capacity(2);
    match ips[..] {
        [] => {}
        [one] => queries.push(range_query(field, one, one)?),
        _ => {
            // ALLOC: 16 bytes an address, bounded by the body's recording.
            let points = ips.iter().map(|b| b.to_vec());
            let set = PointInSetQuery::new(field, 1, 16, points)
                // ALLOC: error path; one message.
                .map_err(|e| illegal(e.to_string()))?;
            // ALLOC: one box a point set query.
            queries.push(Clause::Extended(Box::new(ExtendedQuery::PointInSet(set))));
        }
    }
    match masks[..] {
        [] => {}
        [(lower, upper)] => queries.push(range_query(field, lower, upper)?),
        _ => {
            // `MultiRangeQuery` scores a match once, whatever ranges hold it.
            // ALLOC: one query a block, bounded by the body's recording.
            let mut ranges = Vec::with_capacity(masks.len());
            for (lower, upper) in masks {
                ranges.push(range_query(field, lower, upper)?);
            }
            queries.push(constant(union(ranges)));
        }
    }
    Ok(match queries.len() {
        0 => match_none(),
        1 => queries.pop().unwrap_or_else(match_none),
        _ => constant(union(queries)),
    })
}

/// `InetAddressPoint.nextUp` or `nextDown` of an address not at the end it moves to.
// ARITH: none; a byte is incremented only below 0xff and decremented only above 0.
#[allow(clippy::arithmetic_side_effects)]
pub(crate) fn step(mut bytes: Encoded, up: bool) -> Encoded {
    for b in bytes.iter_mut().rev() {
        if up && *b == 0xff {
            *b = 0;
        } else if !up && *b == 0 {
            *b = 0xff;
        } else {
            *b = if up { *b + 1 } else { *b - 1 };
            break;
        }
    }
    bytes
}

/// `rangeQuery`: an open end is the first or last address, and an excluded
/// bound the next address in, or nothing past the last.
pub(crate) fn range(
    field: &str,
    from: Option<&Value>,
    to: Option<&Value>,
    include_lower: bool,
    include_upper: bool,
) -> Result<Clause, Failure> {
    let lower = match from {
        None => MIN,
        Some(v) => {
            let b = parse(v.text())?;
            if include_lower {
                b
            } else if b == MAX {
                return Ok(match_none());
            } else {
                step(b, true)
            }
        }
    };
    let upper = match to {
        None => MAX,
        Some(v) => {
            let b = parse(v.text())?;
            if include_upper {
                b
            } else if b == MIN {
                return Ok(match_none());
            } else {
                step(b, false)
            }
        }
    };
    range_query(field, lower, upper)
}

#[cfg(test)]
#[path = "ip_query_tests.rs"]
mod tests;
