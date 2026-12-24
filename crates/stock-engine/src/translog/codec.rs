//! The parts of Lucene's `CodecUtil` the translog writes: the codec header
//! (magic, name, version) and the checksum footer, both big-endian whatever
//! the byte order of the data between them.

use super::error::TranslogError;

/// `CodecUtil.CODEC_MAGIC`.
pub(crate) const CODEC_MAGIC: u32 = 0x3fd7_6c17;
/// `CodecUtil.FOOTER_MAGIC`, the codec magic's complement.
pub(crate) const FOOTER_MAGIC: u32 = !CODEC_MAGIC;
/// `CodecUtil.footerLength()`: magic, algorithm id, checksum.
pub(crate) const FOOTER_LEN: usize = 16;

/// `CodecUtil.headerLength(codec)`: magic, the name as a one-byte VInt
/// length and its bytes, version.
pub(crate) const fn header_len(codec: &str) -> usize {
    9usize.saturating_add(codec.len())
}

/// `CodecUtil.writeHeader`. `codec` is ASCII and under 128 bytes, so its
/// VInt length is one byte.
pub(crate) fn write_header(out: &mut Vec<u8>, codec: &str, version: u32) {
    debug_assert!(codec.is_ascii() && codec.len() < 128);
    out.extend_from_slice(&CODEC_MAGIC.to_be_bytes());
    out.push(u8::try_from(codec.len()).unwrap_or(0));
    out.extend_from_slice(codec.as_bytes());
    out.extend_from_slice(&version.to_be_bytes());
}

/// `CodecUtil.checkHeader`: the magic, the codec name and a version within
/// `min..=max`. Returns the version.
///
/// # Errors
///
/// [`TranslogError::Corrupted`] for a wrong magic or name, or a version out
/// of range; [`TranslogError::Truncated`] when `bytes` end first.
pub(crate) fn check_header(
    file: &str,
    bytes: &[u8],
    codec: &str,
    min: u32,
    max: u32,
) -> Result<u32, TranslogError> {
    let len = header_len(codec);
    let head = bytes
        .get(..len)
        .ok_or_else(|| TranslogError::truncated(file))?;
    if be_u32(head, 0) != Some(CODEC_MAGIC) {
        return Err(TranslogError::corrupted(
            file,
            "codec header mismatch: wrong magic",
        ));
    }
    let name_len = usize::from(head.get(4).copied().unwrap_or(0));
    if name_len != codec.len() || head.get(5..len.saturating_sub(4)) != Some(codec.as_bytes()) {
        return Err(TranslogError::corrupted(
            file,
            format!("codec mismatch: expected {codec}"),
        ));
    }
    let version = be_u32(head, len.saturating_sub(4)).unwrap_or(0);
    if version < min || version > max {
        return Err(TranslogError::corrupted(
            file,
            format!("format version {version} is not within {min}..={max}"),
        ));
    }
    Ok(version)
}

/// `CodecUtil.writeFooter`: the checksum covers every byte before it,
/// footer magic and algorithm id included.
pub(crate) fn write_footer(out: &mut Vec<u8>) {
    out.extend_from_slice(&FOOTER_MAGIC.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    let crc = crc32fast::hash(out);
    out.extend_from_slice(&u64::from(crc).to_be_bytes());
}

/// `CodecUtil.checksumEntireFile`: the footer's magic, algorithm and
/// checksum, the checksum's high 32 bits zero.
///
/// # Errors
///
/// [`TranslogError::Corrupted`] for a file shorter than a footer or any
/// footer field that does not hold.
pub(crate) fn check_footer(file: &str, bytes: &[u8]) -> Result<(), TranslogError> {
    let Some(start) = bytes.len().checked_sub(FOOTER_LEN) else {
        return Err(TranslogError::corrupted(
            file,
            "shorter than its checksum footer",
        ));
    };
    if be_u32(bytes, start) != Some(FOOTER_MAGIC) {
        return Err(TranslogError::corrupted(
            file,
            "codec footer mismatch: wrong magic",
        ));
    }
    if be_u32(bytes, start.saturating_add(4)) != Some(0) {
        return Err(TranslogError::corrupted(file, "unknown checksum algorithm"));
    }
    let stored = be_u64(bytes, start.saturating_add(8)).unwrap_or(u64::MAX);
    let actual = u64::from(crc32fast::hash(
        bytes.get(..start.saturating_add(8)).unwrap_or_default(),
    ));
    if stored != actual {
        return Err(TranslogError::corrupted(
            file,
            format!("checksum failed: expected {stored:#x}, actual {actual:#x}"),
        ));
    }
    Ok(())
}

pub(crate) fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(b.try_into().ok()?))
}

pub(crate) fn be_u64(bytes: &[u8], at: usize) -> Option<u64> {
    let b = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_be_bytes(b.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_header_and_footer_round_trip_and_each_field_is_checked() {
        let mut out = Vec::new();
        write_header(&mut out, "ckp", 4);
        assert_eq!(out.len(), header_len("ckp"));
        assert_eq!(check_header("f", &out, "ckp", 3, 4).unwrap(), 4);
        assert!(check_header("f", &out, "ckq", 3, 4).is_err());
        assert!(check_header("f", &out, "ckp", 5, 6).is_err());
        assert!(check_header("f", &out, "ckp", 1, 3).is_err());
        assert!(
            check_header("f", &out[..5], "ckp", 3, 4)
                .unwrap_err()
                .is_corruption()
        );
        let mut bad = out.clone();
        bad[0] ^= 1;
        assert!(check_header("f", &bad, "ckp", 3, 4).is_err());

        write_footer(&mut out);
        check_footer("f", &out).unwrap();
        for at in 0..out.len() {
            let mut bad = out.clone();
            bad[at] ^= 0x10;
            assert!(check_footer("f", &bad).is_err(), "flip at {at}");
        }
        assert!(check_footer("f", &out[..10]).is_err());
    }

    #[test]
    fn readers_refuse_short_slices() {
        assert_eq!(be_u32(&[1, 2, 3], 0), None);
        assert_eq!(be_u64(&[0; 8], 1), None);
        assert_eq!(be_u32(&[0, 0, 0, 7], 0), Some(7));
        assert_eq!(be_u32(&[0, 0, 0, 7], usize::MAX), None);
    }
}
