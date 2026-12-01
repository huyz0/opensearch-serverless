//! A CIDR block as the range of addresses it covers.

use std::net::{Ipv4Addr, Ipv6Addr};

use super::Family;

/// Reads `address/prefix` as its family and first and last address.
///
/// # Errors
///
/// A block that is not an address and a prefix length within its family, or
/// one with bits set after the prefix.
pub fn parse(text: &str) -> Result<(Family, u128, u128), String> {
    let (address, prefix) = text
        .split_once('/')
        .ok_or_else(|| format!("[{text}] is not an address and a prefix length"))?;
    let prefix: u32 = prefix
        .parse()
        .map_err(|_| format!("[{text}] has a prefix length that is not a number"))?;
    let (family, value, bits) = if let Ok(a) = address.parse::<Ipv4Addr>() {
        (Family::V4, u128::from(u32::from(a)), 32u32)
    } else if let Ok(a) = address.parse::<Ipv6Addr>() {
        (Family::V6, u128::from(a), 128u32)
    } else {
        return Err(format!("[{text}] does not start with an address"));
    };
    if prefix > bits {
        return Err(format!("[{text}] has a prefix longer than {bits} bits"));
    }
    let host = bits.saturating_sub(prefix);
    // The mask of the host bits; a whole-width host is all ones.
    let hosts = if host >= 128 {
        u128::MAX
    } else {
        (1u128 << host).saturating_sub(1)
    };
    if value & hosts != 0 {
        return Err(format!("[{text}] has bits set after its prefix"));
    }
    Ok((family, value, value | hosts))
}
