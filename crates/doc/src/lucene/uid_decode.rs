//! `Uid.decodeId`: the id a stored or indexed `_id` holds, back as text.

const UTF8: u8 = 0xff;
const NUMERIC: u8 = 0xfe;
const BASE64_ESCAPE: u8 = 0xfd;

const BASE64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// `Uid.decodeId`: a numeric id two decimal digits a byte (a final `f`
/// nibble is padding), a UTF-8 id its bytes, and any other id URL-safe
/// base64 without padding, behind the escape byte or not. `None` for no
/// bytes or a UTF-8 id that is not UTF-8.
#[must_use]
pub fn decode_id(id: &[u8]) -> Option<String> {
    let (first, rest) = id.split_first()?;
    match *first {
        NUMERIC => {
            // ALLOC: one id, two digits a byte of a stored id.
            let mut out = String::with_capacity(rest.len().saturating_mul(2));
            let last = rest.len().saturating_sub(1);
            for (i, b) in rest.iter().enumerate() {
                out.push(char::from(b'0'.saturating_add(b >> 4)));
                let low = b & 0x0f;
                if i == last && low == 0x0f {
                    break;
                }
                out.push(char::from(b'0'.saturating_add(low)));
            }
            Some(out)
        }
        UTF8 => std::str::from_utf8(rest).ok().map(str::to_owned),
        BASE64_ESCAPE => Some(base64(rest)),
        _ => Some(base64(id)),
    }
}

fn base64(bytes: &[u8]) -> String {
    // ALLOC: one id, four symbols a three bytes of a stored id.
    let mut out = String::with_capacity(bytes.len().div_ceil(3).saturating_mul(4));
    for chunk in bytes.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for k in 0..=chunk.len() {
            let shift = 18u32.saturating_sub(6u32.saturating_mul(u32::try_from(k).unwrap_or(0)));
            let index = usize::try_from((n >> shift) & 0x3f).unwrap_or(0);
            out.push(char::from(BASE64_URL.get(index).copied().unwrap_or(b'A')));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::decode_id;
    use crate::lucene::encode::encode_id;

    #[test]
    fn every_kind_of_id_decodes_to_what_was_encoded() {
        for id in [
            "1", "12", "123", "0042", "abc", "a b", "é", "AAAA", "AAA", "Zm9v", "_-_-", "+x", "-",
            "AB_",
        ] {
            let bytes = encode_id(id).expect("encodes");
            assert_eq!(decode_id(&bytes).as_deref(), Some(id), "{id}");
        }
    }

    #[test]
    fn no_bytes_and_bad_utf8_decode_to_nothing() {
        assert_eq!(decode_id(&[]), None);
        assert_eq!(decode_id(&[0xff, 0xc3]), None);
    }
}
