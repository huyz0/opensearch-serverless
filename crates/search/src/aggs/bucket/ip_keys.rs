//! A `terms` over an `ip` field: its keys are the 16 bytes of each address,
//! which `DocValueFormat.IP` writes as `InetAddresses.toAddrString` text, at
//! OpenSearch 3.10.0. A key travels as lower-case hex, which orders as the
//! bytes do, so the reduce merges and orders the buckets as stock does.

use std::borrow::Cow;
use std::io::{self, Write};

use crate::aggs::metric::{Metric, MetricAgg};
use crate::mapping::{FieldType, Mapping};

/// `bytes` as the hex a bucket's key holds.
pub fn encode(bytes: &[u8]) -> String {
    // ALLOC: one key, 32 characters for an address.
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for b in bytes {
        for nibble in [b >> 4, b & 0xf] {
            out.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
        }
    }
    out
}

/// The address a key of [`encode`] holds, or `None` when it holds none.
fn decode(key: &str) -> Option<oss_doc::ip::Encoded> {
    let mut out = [0u8; 16];
    if key.len() != 32 {
        return None;
    }
    for (slot, pair) in out.iter_mut().zip(key.as_bytes().chunks(2)) {
        let text = std::str::from_utf8(pair).ok()?;
        *slot = u8::from_str_radix(text, 16).ok()?;
    }
    Some(out)
}

/// Writes `key` as a JSON string: the address's text, or the key itself if
/// it holds no address.
pub fn write(out: &mut dyn Write, key: &str) -> io::Result<()> {
    match decode(key) {
        Some(bytes) => oss_rest::write_json_str(out, &oss_doc::ip::format(&bytes)),
        None => oss_rest::write_json_str(out, key),
    }
}

fn reads_ip(agg: &MetricAgg, mapping: &Mapping) -> bool {
    agg.metric == Metric::Terms
        && agg.terms.is_some()
        && mapping
            .get(&agg.field)
            .is_some_and(|f| f.ty == FieldType::Ip)
}

fn any(aggs: &[MetricAgg], mapping: &Mapping) -> bool {
    aggs.iter()
        .any(|a| reads_ip(a, mapping) || any(&a.subs, mapping))
}

fn mark(aggs: &mut [MetricAgg], mapping: &Mapping) {
    for agg in aggs {
        if reads_ip(agg, mapping)
            && let Some(spec) = agg.terms.as_deref_mut()
        {
            spec.keyword.ip_keys = true;
        }
        mark(&mut agg.subs, mapping);
    }
}

/// `aggs`, with every `terms` over an `ip` field marked to key its buckets by
/// [`encode`]: borrowed when there is none.
pub fn marked<'a>(aggs: &'a [MetricAgg], mapping: &Mapping) -> Cow<'a, [MetricAgg]> {
    if !any(aggs, mapping) {
        return Cow::Borrowed(aggs);
    }
    // ALLOC: one copy of the request's aggregations, only when one reads an ip field.
    let mut owned = aggs.to_vec();
    mark(&mut owned, mapping);
    Cow::Owned(owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_orders_as_its_bytes_and_writes_as_its_address() {
        let a = oss_doc::ip::parse("9.0.0.1").expect("parses");
        let b = oss_doc::ip::parse("10.0.0.1").expect("parses");
        let c = oss_doc::ip::parse("2001:db8::1").expect("parses");
        let (ka, kb, kc) = (encode(&a), encode(&b), encode(&c));
        assert!(ka < kb && kb < kc, "{ka} {kb} {kc}");
        let mut out = Vec::new();
        write(&mut out, &kb).expect("writes");
        write(&mut out, &kc).expect("writes");
        write(&mut out, "not hex").expect("writes");
        write(&mut out, "zz000000000000000000000000000000").expect("writes");
        assert_eq!(
            String::from_utf8(out).expect("utf-8"),
            r#""10.0.0.1""2001:db8::1""not hex""zz000000000000000000000000000000""#
        );
    }
}
