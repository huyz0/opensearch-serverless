//! IP addresses as an `ip` field reads and writes them, at OpenSearch 3.10.0:
//! `InetAddresses.ipStringToBytes` and `toAddrString`
//! (libs/common/src/main/java/org/opensearch/common/network/InetAddresses.java)
//! and Lucene's `InetAddressPoint.encode` and `decode`, which keep every
//! address as 16 bytes, an IPv4 address mapped into IPv6 (`::ffff:a.b.c.d`).

/// The 16 bytes of an address: what the point, the doc value and the stored
/// field hold.
pub type Encoded = [u8; 16];

/// `InetAddressPoint`'s prefix of an IPv4 address mapped into IPv6.
const IPV4_PREFIX: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff];

/// `InetAddresses.forString` then `InetAddressPoint.encode`: `text`'s 16
/// bytes, or `None` when it is not an IP string literal.
pub fn parse(text: &str) -> Option<Encoded> {
    let mut has_colon = false;
    let mut has_dot = false;
    let mut percent = None;
    for (i, c) in text.char_indices() {
        match c {
            '.' => has_dot = true,
            ':' if has_dot => return None,
            ':' => has_colon = true,
            '%' => {
                // Everything after a '%' is a scope id, ignored.
                percent = Some(i);
                break;
            }
            c if c.is_ascii_hexdigit() => {}
            _ => return None,
        }
    }
    if has_colon {
        // ALLOC: one address's text, a few dozen bytes.
        let mut text = text.to_owned();
        if has_dot {
            text = dotted_quad_to_hex(&text)?;
        }
        if let Some(at) = percent {
            // Java compares the index found before the quad was rewritten.
            if at == text.len().saturating_sub(1) {
                return None;
            }
            text.truncate(at.min(text.len()));
        }
        return v6(&text);
    }
    if has_dot {
        let quad = v4(text)?;
        let mut out = [0u8; 16];
        out[..12].copy_from_slice(&IPV4_PREFIX);
        out[12..].copy_from_slice(&quad);
        return Some(out);
    }
    None
}

/// `textToNumericFormatV4`: four decimal octets without leading zeroes.
fn v4(text: &str) -> Option<[u8; 4]> {
    // `split("\\.", 5)`: a fifth part means too many.
    let parts: Vec<&str> = text.splitn(5, '.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut out = [0u8; 4];
    for (slot, part) in out.iter_mut().zip(parts) {
        *slot = octet(part)?;
    }
    Some(out)
}

/// `parseOctet`: `Integer.parseInt`, at most 255, no leading zero.
fn octet(part: &str) -> Option<u8> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if part.len() > 1 && part.starts_with('0') {
        return None;
    }
    part.parse::<u32>().ok().and_then(|v| u8::try_from(v).ok())
}

/// `parseHextet`: `Integer.parseInt(part, 16)`, at most 0xffff.
fn hextet(part: &str) -> Option<u16> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(part, 16)
        .ok()
        .and_then(|v| u16::try_from(v).ok())
}

/// `textToNumericFormatV6`: up to eight hextets, one `::` for a run of
/// zeroes.
// ARITH: none; the counts are of at most ten parts, each checked against the
// others before it is subtracted, and the writes stop at sixteen bytes.
#[allow(clippy::arithmetic_side_effects)]
fn v6(text: &str) -> Option<Encoded> {
    const PARTS: usize = 8;
    // `split(":", 10)`: Java drops no trailing empty part with a limit.
    let parts: Vec<&str> = text.splitn(PARTS + 2, ':').collect();
    if parts.len() < 3 || parts.len() > PARTS + 1 {
        return None;
    }
    let last = parts.len() - 1;
    let mut skip = None;
    for (i, part) in parts.iter().enumerate().take(last).skip(1) {
        if part.is_empty() {
            if skip.is_some() {
                return None;
            }
            skip = Some(i);
        }
    }
    let (mut hi, mut lo) = match skip {
        Some(at) => (at, parts.len() - at - 1),
        None => (parts.len(), 0),
    };
    if skip.is_some() {
        if parts[0].is_empty() {
            hi -= 1;
            if hi != 0 {
                return None;
            }
        }
        if parts[last].is_empty() {
            lo -= 1;
            if lo != 0 {
                return None;
            }
        }
    }
    let skipped = PARTS.checked_sub(hi + lo)?;
    if skip.is_some() && skipped < 1 || skip.is_none() && skipped != 0 {
        return None;
    }
    let mut out = [0u8; 16];
    let mut at = 0;
    let mut put = |v: u16| {
        out[at..at + 2].copy_from_slice(&v.to_be_bytes());
        at += 2;
    };
    for part in &parts[..hi] {
        put(hextet(part)?);
    }
    for _ in 0..skipped {
        put(0);
    }
    for part in &parts[parts.len() - lo..] {
        put(hextet(part)?);
    }
    Some(out)
}

/// `convertDottedQuadToHex`: the IPv4 tail of an IPv6 text as two hextets.
// ARITH: none; a colon's index plus one is within the text.
#[allow(clippy::arithmetic_side_effects)]
fn dotted_quad_to_hex(text: &str) -> Option<String> {
    let colon = text.rfind(':')?;
    let (head, quad) = text.split_at(colon + 1);
    let q = v4(quad)?;
    let hi = (u16::from(q[0]) << 8) | u16::from(q[1]);
    let lo = (u16::from(q[2]) << 8) | u16::from(q[3]);
    // ALLOC: one address's text, a few dozen bytes.
    Some(format!("{head}{hi:x}:{lo:x}"))
}

/// `InetAddressPoint.decode` then `InetAddresses.toAddrString`: an IPv4
/// address in dotted decimal, an IPv6 one in lower-case hex with its longest
/// run of two or more zero hextets as `::`.
// ARITH: none; indices below 16 and run lengths below 9.
#[allow(clippy::arithmetic_side_effects)]
pub fn format(bytes: &Encoded) -> String {
    if bytes[..12] == IPV4_PREFIX {
        // ALLOC: one address's text.
        return format!("{}.{}.{}.{}", bytes[12], bytes[13], bytes[14], bytes[15]);
    }
    let mut hextets = [0i32; 8];
    for (i, h) in hextets.iter_mut().enumerate() {
        *h = i32::from(u16::from_be_bytes([bytes[2 * i], bytes[2 * i + 1]]));
    }
    // `compressLongestRunOfZeroes`: the first longest run, if two or more.
    let (mut best_start, mut best_len) = (0usize, 0usize);
    let mut run: Option<usize> = None;
    // One past the end closes a run that reaches it.
    for (i, h) in hextets.iter().map(Some).chain([None]).enumerate() {
        if h == Some(&0) {
            run.get_or_insert(i);
        } else if let Some(start) = run.take()
            && i - start > best_len
        {
            (best_start, best_len) = (start, i - start);
        }
    }
    if best_len >= 2 {
        for h in &mut hextets[best_start..best_start + best_len] {
            *h = -1;
        }
    }
    // ALLOC: one address's text, at most 39 bytes.
    let mut out = String::with_capacity(39);
    let mut last_was_number = false;
    for (i, &h) in hextets.iter().enumerate() {
        let number = h >= 0;
        if number {
            if last_was_number {
                out.push(':');
            }
            out.push_str(&format!("{h:x}"));
        } else if i == 0 || last_was_number {
            out.push_str("::");
        }
        last_was_number = number;
    }
    out
}

#[cfg(test)]
#[path = "ip_tests.rs"]
mod tests;
