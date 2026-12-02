//! A scroll's id: everything its next page needs, carried by the client, so
//! no node keeps a scroll's state and no blob is written a page.
//!
//! The id is URL-safe base64, without padding, of: a version byte, a flags
//! byte, the shard ordinal within the view, the last `_seq_no` returned on
//! that shard, the total, the keep-alive, the page size, the instant `now`
//! means, the view's id and the search body as the first page was given it.

/// The version this node writes and reads.
const VERSION: u8 = 1;

/// The total is written as a number.
const AS_INT: u8 = 1;
/// The page resumes after a `_seq_no`.
const AFTER: u8 = 2;

/// The most bytes of search body a scroll carries.
pub(super) const MAX_BODY_BYTES: usize = 16 * 1024;

/// The longest view id a scroll carries.
const MAX_VIEW_ID_BYTES: usize = 255;

/// The fixed part: version, flags, ordinal, after, total, keep-alive,
/// size, now, the view id's length and the body's length.
const FIXED: usize = 1 + 1 + 4 + 8 + 8 + 8 + 4 + 8 + 1 + 2;

/// Where a scroll is and what it searches.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ScrollState {
    /// The view the scroll reads.
    pub(super) view: String,
    /// The shard of the view, by its place in the view, the next page reads.
    pub(super) ordinal: u32,
    /// The last `_seq_no` returned on that shard; none, from its first.
    pub(super) after: Option<i64>,
    /// The matches of the whole view, counted on the first page.
    pub(super) total: u64,
    /// How long the view lives past each page, in milliseconds.
    pub(super) keep_alive: u64,
    /// The hits a page holds.
    pub(super) size: u32,
    /// The total is written as a number.
    pub(super) as_int: bool,
    /// The instant `now` in the query's date math means, the same on every
    /// page.
    pub(super) now: i64,
    /// The search body the first page was given.
    pub(super) body: Vec<u8>,
}

impl ScrollState {
    /// The id that carries this state.
    pub(super) fn encode(&self) -> String {
        let flags =
            if self.as_int { AS_INT } else { 0 } | if self.after.is_some() { AFTER } else { 0 };
        let view = self.view.as_bytes();
        let view_len = view.len().min(MAX_VIEW_ID_BYTES);
        let body_len = self.body.len().min(MAX_BODY_BYTES);
        // ALLOC: one id a page, at most FIXED plus 255 plus 16 KiB.
        let mut raw = Vec::with_capacity(FIXED.saturating_add(view_len).saturating_add(body_len));
        raw.push(VERSION);
        raw.push(flags);
        raw.extend_from_slice(&self.ordinal.to_be_bytes());
        raw.extend_from_slice(&self.after.unwrap_or(0).to_be_bytes());
        raw.extend_from_slice(&self.total.to_be_bytes());
        raw.extend_from_slice(&self.keep_alive.to_be_bytes());
        raw.extend_from_slice(&self.size.to_be_bytes());
        raw.extend_from_slice(&self.now.to_be_bytes());
        raw.push(u8::try_from(view_len).unwrap_or(u8::MAX));
        raw.extend_from_slice(&view[..view_len]);
        raw.extend_from_slice(&u16::try_from(body_len).unwrap_or(u16::MAX).to_be_bytes());
        raw.extend_from_slice(&self.body[..body_len]);
        encode_base64(&raw)
    }

    /// The state an id carries; none for text that is not an id this node
    /// wrote.
    pub(super) fn decode(id: &str) -> Option<Self> {
        let raw = decode_base64(id)?;
        let mut at = Reader { raw: &raw, at: 0 };
        if at.take(1)? != [VERSION] {
            return None;
        }
        let flags = *at.take(1)?.first()?;
        let ordinal = u32::from_be_bytes(at.take(4)?.try_into().ok()?);
        let after = i64::from_be_bytes(at.take(8)?.try_into().ok()?);
        let total = u64::from_be_bytes(at.take(8)?.try_into().ok()?);
        let keep_alive = u64::from_be_bytes(at.take(8)?.try_into().ok()?);
        let size = u32::from_be_bytes(at.take(4)?.try_into().ok()?);
        let now = i64::from_be_bytes(at.take(8)?.try_into().ok()?);
        let view_len = usize::from(*at.take(1)?.first()?);
        let view = std::str::from_utf8(at.take(view_len)?).ok()?;
        let body_len = usize::from(u16::from_be_bytes(at.take(2)?.try_into().ok()?));
        if body_len > MAX_BODY_BYTES {
            return None;
        }
        let body = at.take(body_len)?;
        if at.at != raw.len() {
            return None;
        }
        Some(Self {
            // ALLOC: the view id, at most 255 bytes.
            view: view.to_owned(),
            ordinal,
            after: (flags & AFTER != 0).then_some(after),
            total,
            keep_alive,
            size,
            as_int: flags & AS_INT != 0,
            now,
            // ALLOC: the body, at most 16 KiB.
            body: body.to_vec(),
        })
    }
}

struct Reader<'a> {
    raw: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        let out = self.raw.get(self.at..end)?;
        self.at = end;
        Some(out)
    }
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// The longest id decoded: the largest state an id carries, in base64.
const MAX_ID_CHARS: usize = (FIXED + MAX_VIEW_ID_BYTES + MAX_BODY_BYTES) * 4 / 3 + 4;

/// Where each of a group's four symbols sits in its 24 bits.
const SHIFTS: [u32; 4] = [18, 12, 6, 0];

fn encode_base64(raw: &[u8]) -> String {
    // ALLOC: one id a page, four symbols for each three bytes.
    let mut out = String::with_capacity(raw.len().div_ceil(3).saturating_mul(4));
    for chunk in raw.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for shift in SHIFTS.iter().take(chunk.len().saturating_add(1)) {
            let symbol = (n >> shift) & 63;
            out.push(char::from(ALPHABET[symbol as usize]));
        }
    }
    out
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    if text.len() > MAX_ID_CHARS || text.len() % 4 == 1 {
        return None;
    }
    // ALLOC: one decoded id, at most MAX_ID_CHARS.
    let mut out = Vec::with_capacity(text.len().div_ceil(4).saturating_mul(3));
    for chunk in text.as_bytes().chunks(4) {
        let mut n = 0u32;
        for (shift, c) in SHIFTS.iter().zip(chunk) {
            let v = ALPHABET.iter().position(|a| a == c)?;
            n |= u32::try_from(v).ok()? << shift;
        }
        let bytes = n.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> ScrollState {
        ScrollState {
            view: "AAAAAAAAAAAAAAAAAAAAAA".into(),
            ordinal: 3,
            after: Some(-7),
            total: 42,
            keep_alive: 60_000,
            size: 100,
            as_int: true,
            now: 1_700_000_000_000,
            body: br#"{"query":{"match_all":{}}}"#.to_vec(),
        }
    }

    #[test]
    fn a_state_round_trips_through_its_id() {
        let s = state();
        assert_eq!(ScrollState::decode(&s.encode()), Some(s.clone()));
        let first = ScrollState {
            after: None,
            as_int: false,
            body: Vec::new(),
            ..s
        };
        assert_eq!(ScrollState::decode(&first.encode()), Some(first));
        let id = state().encode();
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{id}"
        );
    }

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (raw, text) in [
            (&b""[..], ""),
            (b"f", "Zg"),
            (b"fo", "Zm8"),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg"),
            (b"fooba", "Zm9vYmE"),
            (b"foobar", "Zm9vYmFy"),
            (&[0xfb, 0xff], "-_8"),
        ] {
            assert_eq!(encode_base64(raw), text);
            assert_eq!(decode_base64(text).as_deref(), Some(raw));
        }
    }

    #[test]
    fn text_that_is_no_id_is_refused() {
        let id = state().encode();
        for bad in [
            "",
            "!!!!",
            "A",
            &id[..id.len() - 1],
            &format!("{id}AA"),
            &id.replacen('A', "B", 1),
        ] {
            assert_eq!(ScrollState::decode(bad), None, "{bad}");
        }
        assert_eq!(decode_base64(&"A".repeat(MAX_ID_CHARS + 4)), None);
        // A body length past the bound is refused, whatever follows.
        let mut raw = decode_base64(&id).expect("decodes");
        let at = FIXED - 2 + 22;
        raw[at..at + 2].copy_from_slice(&u16::MAX.to_be_bytes());
        assert_eq!(ScrollState::decode(&encode_base64(&raw)), None);
    }
}
