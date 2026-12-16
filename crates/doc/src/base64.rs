//! Whether a string is base64 as Jackson's default variant reads it.

/// Whether `text` is standard-alphabet base64 with its padding, whitespace
/// skipped as Jackson skips it.
pub(crate) fn is_valid(text: &str) -> bool {
    let mut data = 0usize;
    let mut pad = 0usize;
    for b in text.bytes() {
        match b {
            b if b <= b' ' => {}
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' => {
                if pad > 0 {
                    return false;
                }
                data = data.saturating_add(1);
            }
            b'=' => pad = pad.saturating_add(1),
            _ => return false,
        }
    }
    // A final quantum of 2 or 3 characters is padded to 4; none is 0 or 1 left over.
    match data % 4 {
        0 => pad == 0,
        1 => false,
        2 => pad == 2,
        _ => pad == 1,
    }
}

#[cfg(test)]
mod tests {
    use super::is_valid;

    #[test]
    fn padding_and_alphabet_are_checked() {
        for ok in ["", "QQ==", "QUI=", "QUJD", "QUJD\nREVG", "  QUJD  "] {
            assert!(is_valid(ok), "{ok:?}");
        }
        for bad in ["Q", "QQ", "QQ=", "QUI", "QUJD=", "QQ==QQ==", "QU-D", "QUJ*"] {
            assert!(!is_valid(bad), "{bad:?}");
        }
    }
}
