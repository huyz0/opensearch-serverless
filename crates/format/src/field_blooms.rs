//! Which terms a published commit's low-cardinality fields hold: a small
//! Bloom filter a field, so a search can skip a cold shard whose filter says
//! a queried term is not there, where a keyword min/max would keep it.
//!
//! They ride in the commit manifest under their own top-level key,
//! `field_blooms`, which the Java manifest reader skips; a Java writer's
//! republish drops it, which only means the shard is not pruned on it.
//!
//! ```text
//! "field_blooms":{"h":"fnv1","fields":{"region":{"n":3,"bits":64,"k":8,"b":"..."}}}
//! ```
//!
//! A filter never says "absent" for a term it was built from, and a field the
//! object does not name is judged as "maybe": every cap here drops entries,
//! never narrows one. The hash is this crate's own and tagged, so a manifest
//! written under another tag is read as no filter at all.

use crate::error::{FormatError, corrupt};
use crate::json::{Reader, Token};
use crate::json_write::{push_string, push_u64};

const WHAT: &str = "field blooms";

/// The hash tag a filter is written under.
const HASH_TAG: &str = "fnv1";

/// The most bytes of filters the object holds in all, base64 text included.
pub const MAX_BLOOMS_BYTES: usize = 2048;

/// The most distinct terms a field may have and still get a filter.
pub const MAX_BLOOM_TERMS: usize = 512;

/// The probes a term sets; fixed so a filter is rebuilt from its size alone.
const HASHES: u32 = 8;

/// The bits a term gets, which is 16: a false-positive rate near 6e-4.
const BITS_PER_TERM: usize = 16;

/// The fewest bits a filter has.
const MIN_BITS: usize = 64;

/// A filter's largest size: `MAX_BLOOM_TERMS` terms at 16 bits.
const MAX_BITS: usize = MAX_BLOOM_TERMS * BITS_PER_TERM;

/// A Bloom filter over a field's terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermBloom {
    words: Vec<u64>,
}

impl TermBloom {
    /// A filter holding `terms`, sized for `count` of them.
    #[must_use]
    pub fn build<'a>(count: usize, terms: impl IntoIterator<Item = &'a [u8]>) -> Self {
        let bits = count
            .saturating_mul(BITS_PER_TERM)
            .clamp(MIN_BITS, MAX_BITS)
            .next_power_of_two();
        // ALLOC: one filter a capped field, at most MAX_BITS / 64 words.
        let mut bloom = Self {
            words: vec![0; bits / 64],
        };
        for term in terms {
            bloom.insert(term);
        }
        bloom
    }

    fn bit_count(&self) -> u64 {
        (self.words.len() as u64).saturating_mul(64)
    }

    fn probes(&self, term: &[u8]) -> impl Iterator<Item = u64> + use<> {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in term {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let first = mix(hash);
        let step = mix(first ^ 0x9e37_79b9_7f4a_7c15) | 1;
        let mask = self.bit_count().saturating_sub(1);
        (0..u64::from(HASHES)).map(move |i| first.wrapping_add(i.wrapping_mul(step)) & mask)
    }

    fn insert(&mut self, term: &[u8]) {
        for bit in self.probes(term) {
            if let Some(word) = self.words.get_mut((bit / 64) as usize) {
                *word |= 1u64 << (bit % 64);
            }
        }
    }

    /// Whether `term` may be in the field: false means it is not.
    #[must_use]
    pub fn may_contain(&self, term: &[u8]) -> bool {
        self.probes(term).all(|bit| {
            self.words
                .get((bit / 64) as usize)
                .is_some_and(|word| word & (1u64 << (bit % 64)) != 0)
        })
    }

    /// The filter's size in bits.
    #[must_use]
    pub fn bits(&self) -> usize {
        self.words.len().saturating_mul(64)
    }

    fn base64_len(&self) -> usize {
        self.words
            .len()
            .saturating_mul(8)
            .div_ceil(3)
            .saturating_mul(4)
    }
}

/// One field's filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldBloom {
    /// The field's full name.
    pub name: String,
    /// How many distinct terms the filter was built from.
    pub terms: u32,
    /// The filter.
    pub bloom: TermBloom,
}

/// A commit's filters, in name order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FieldBlooms {
    fields: Vec<FieldBloom>,
}

impl FieldBlooms {
    /// Filters of `fields`: the first of a name kept, empty names dropped, and
    /// fields past [`MAX_BLOOMS_BYTES`] dropped, those with fewest terms kept
    /// first, then sorted by name.
    #[must_use]
    pub fn new(mut fields: Vec<FieldBloom>) -> Self {
        fields.retain(|f| !f.name.is_empty());
        fields.sort_by(|a, b| a.name.cmp(&b.name));
        fields.dedup_by(|b, a| a.name == b.name);
        fields.sort_by(|a, b| a.terms.cmp(&b.terms).then_with(|| a.name.cmp(&b.name)));
        let mut spent = 0usize;
        fields.retain(|f| {
            spent = spent.saturating_add(
                f.bloom
                    .base64_len()
                    .saturating_add(f.name.len().saturating_add(40)),
            );
            spent <= MAX_BLOOMS_BYTES
        });
        fields.sort_by(|a, b| a.name.cmp(&b.name));
        Self { fields }
    }

    /// The filter of field `name`, if held.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&FieldBloom> {
        self.fields
            .binary_search_by(|f| f.name.as_str().cmp(name))
            .ok()
            .and_then(|at| self.fields.get(at))
    }

    /// Every filter, in name order.
    #[must_use]
    pub fn fields(&self) -> &[FieldBloom] {
        &self.fields
    }

    /// Whether there is nothing to write.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// Appends the `field_blooms` object.
    pub fn write_json(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"{\"h\":\"");
        out.extend_from_slice(HASH_TAG.as_bytes());
        out.extend_from_slice(b"\",\"fields\":{");
        for (i, f) in self.fields.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            push_string(out, &f.name);
            out.extend_from_slice(b":{\"n\":");
            push_u64(out, u64::from(f.terms));
            out.extend_from_slice(b",\"bits\":");
            push_u64(out, f.bloom.bits() as u64);
            out.extend_from_slice(b",\"k\":");
            push_u64(out, u64::from(HASHES));
            out.extend_from_slice(b",\"b\":\"");
            // ALLOC: one filter's bytes at publish, at most MAX_BITS / 8.
            let bytes: Vec<u8> = f.bloom.words.iter().flat_map(|w| w.to_le_bytes()).collect();
            encode_base64(&bytes, out);
            out.extend_from_slice(b"\"}");
        }
        out.extend_from_slice(b"}}");
    }

    /// Reads the object, `json` positioned before its opening brace. A field
    /// whose entry is malformed, or a whole object under another hash tag,
    /// gives no filter, never an error.
    pub(crate) fn read(json: &mut Reader<'_>) -> Result<Self, FormatError> {
        if json.expect_token()? != Token::StartObject {
            return Err(corrupt(WHAT, "expected an object"));
        }
        let mut tag_ok = false;
        // ALLOC: one entry a field, at most what `new` keeps.
        let mut fields = Vec::new();
        while let Some(key) = json.next_field()? {
            match key.as_ref() {
                "h" => match json.expect_token()? {
                    Token::Str(tag) => tag_ok = tag == HASH_TAG,
                    other => json.skip_after(&other)?,
                },
                "fields" if json.next_is_object() => read_fields(json, &mut fields)?,
                _ => json.skip_value()?,
            }
        }
        Ok(if tag_ok {
            Self::new(fields)
        } else {
            Self::default()
        })
    }
}

fn read_fields(json: &mut Reader<'_>, out: &mut Vec<FieldBloom>) -> Result<(), FormatError> {
    json.start_object("fields must be an object")?;
    while let Some(name) = json.next_field()? {
        if !json.next_is_object() {
            json.skip_value()?;
            continue;
        }
        json.expect_token()?;
        let (mut n, mut bits, mut k, mut text) = (None, None, None, None);
        while let Some(key) = json.next_field()? {
            let token = json.expect_token()?;
            match (key.as_ref(), token) {
                ("n", Token::Int(v)) => n = u32::try_from(v).ok(),
                ("bits", Token::Int(v)) => bits = usize::try_from(v).ok(),
                ("k", Token::Int(v)) => k = u32::try_from(v).ok(),
                ("b", Token::Str(b)) => text = Some(b.into_owned()),
                (_, first) => json.skip_after(&first)?,
            }
        }
        if let Some(entry) = entry_of(name.into_owned(), n, bits, k, text)
            && out.len() < MAX_BLOOMS_BYTES
        {
            // ALLOC: one entry a field, at most MAX_BLOOMS_BYTES (checked above).
            out.push(entry);
        }
    }
    Ok(())
}

/// A field's entry, none unless every part is as this crate writes it.
fn entry_of(
    name: String,
    n: Option<u32>,
    bits: Option<usize>,
    k: Option<u32>,
    text: Option<String>,
) -> Option<FieldBloom> {
    let (terms, bits, text) = (n?, bits?, text?);
    if k? != HASHES || !bits.is_power_of_two() || !(MIN_BITS..=MAX_BITS).contains(&bits) {
        return None;
    }
    let bytes = decode_base64(&text, bits / 8)?;
    let words = bytes
        .chunks_exact(8)
        .map(|c| u64::from_le_bytes(c.try_into().unwrap_or([0; 8])))
        // ALLOC: one word per 64 bits, at most MAX_BITS / 64 (checked above).
        .collect();
    Some(FieldBloom {
        name,
        terms,
        bloom: TermBloom { words },
    })
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_base64(bytes: &[u8], out: &mut Vec<u8>) {
    for chunk in bytes.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> shift) & 63) as usize]);
            } else {
                out.push(b'=');
            }
        }
    }
}

/// The `expected` bytes `text` encodes (padded standard base64), none for any
/// other length or a character outside the alphabet.
fn decode_base64(text: &str, expected: usize) -> Option<Vec<u8>> {
    let raw = text.as_bytes();
    if raw.len() != expected.div_ceil(3).checked_mul(4)? {
        return None;
    }
    // ALLOC: one filter's bytes, at most MAX_BITS / 8.
    let mut out = Vec::with_capacity(expected);
    let quads = raw.len() / 4;
    for (at, quad) in raw.chunks(4).enumerate() {
        let pad = quad.iter().rev().take_while(|c| **c == b'=').count();
        if pad > 2 || (pad > 0 && at.saturating_add(1) != quads) {
            return None;
        }
        let mut n = 0u32;
        for c in quad.iter().take(4usize.saturating_sub(pad)) {
            let v = ALPHABET.iter().position(|a| a == c)?;
            n = (n << 6) | u32::try_from(v).ok()?;
        }
        n <<= 6u32.saturating_mul(u32::try_from(pad).unwrap_or(0));
        let bytes = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        out.extend_from_slice(bytes.get(..3usize.saturating_sub(pad))?);
    }
    (out.len() == expected).then_some(out)
}

/// A 64-bit finaliser (splitmix64's).
fn mix(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bloom_of(name: &str, terms: &[&str]) -> FieldBloom {
        FieldBloom {
            name: name.to_owned(),
            terms: terms.len() as u32,
            bloom: TermBloom::build(terms.len(), terms.iter().map(|t| t.as_bytes())),
        }
    }

    fn parse(json: &str) -> FieldBlooms {
        let mut reader = Reader::new(json.as_bytes(), WHAT);
        FieldBlooms::read(&mut reader).expect("parses")
    }

    fn written(blooms: &FieldBlooms) -> String {
        let mut out = Vec::new();
        blooms.write_json(&mut out);
        String::from_utf8(out).expect("utf8")
    }

    #[test]
    fn a_filter_round_trips_and_keeps_every_term() {
        let terms: Vec<String> = (0..256).map(|i| format!("term-{i}")).collect();
        let refs: Vec<&str> = terms.iter().map(String::as_str).collect();
        let blooms = FieldBlooms::new(vec![bloom_of("status", &refs)]);
        let back = parse(&written(&blooms));
        assert_eq!(back, blooms);
        let field = back.field("status").expect("kept");
        assert!(terms.iter().all(|t| field.bloom.may_contain(t.as_bytes())));
    }

    #[test]
    fn the_false_positive_rate_is_near_the_design() {
        let terms: Vec<String> = (0..256).map(|i| format!("in-{i}")).collect();
        let refs: Vec<&str> = terms.iter().map(String::as_str).collect();
        let field = bloom_of("f", &refs);
        let hits = (0..100_000)
            .filter(|i| field.bloom.may_contain(format!("out-{i}").as_bytes()))
            .count();
        assert!(hits < 200, "{hits} false positives in 100000");
    }

    #[test]
    fn a_256_term_field_is_about_700_bytes_of_json() {
        let terms: Vec<String> = (0..256).map(|i| format!("t{i}")).collect();
        let refs: Vec<&str> = terms.iter().map(String::as_str).collect();
        let len = written(&FieldBlooms::new(vec![bloom_of("f", &refs)])).len();
        assert!((600..800).contains(&len), "{len}");
    }

    #[test]
    fn a_known_set_pins_the_hash() {
        let b = TermBloom::build(2, [b"us".as_slice(), b"eu".as_slice()]);
        let blooms = FieldBlooms::new(vec![FieldBloom {
            name: "r".into(),
            terms: 2,
            bloom: b,
        }]);
        assert_eq!(
            written(&blooms),
            "{\"h\":\"fnv1\",\"fields\":{\"r\":{\"n\":2,\"bits\":64,\"k\":8,\"b\":\"LYQBEAASYgg=\"}}}"
        );
    }

    #[test]
    fn malformed_entries_give_no_filter_never_an_error() {
        let good = written(&FieldBlooms::new(vec![bloom_of("f", &["a", "b"])]));
        assert!(parse(&good).field("f").is_some());
        for bad in [
            good.replace("fnv1", "mm3"),
            good.replace("\"k\":8", "\"k\":99"),
            good.replace("\"bits\":64", "\"bits\":63"),
            good.replace("\"bits\":64", "\"bits\":128"),
            good.replace("\"b\":\"", "\"b\":\"!"),
            good.replace("\"n\":2,", ""),
            "{\"h\":\"fnv1\",\"fields\":{\"f\":5}}".to_owned(),
            "{\"fields\":{}}".to_owned(),
        ] {
            assert!(parse(&bad).field("f").is_none(), "{bad}");
        }
    }

    #[test]
    fn fields_past_the_byte_budget_are_dropped_fewest_terms_first_kept() {
        let big: Vec<String> = (0..256).map(|i| format!("t{i}")).collect();
        let refs: Vec<&str> = big.iter().map(String::as_str).collect();
        let blooms = FieldBlooms::new(vec![
            bloom_of("a", &refs),
            bloom_of("b", &refs),
            bloom_of("c", &refs),
            bloom_of("tiny", &["x"]),
        ]);
        assert!(blooms.field("tiny").is_some());
        assert!(blooms.fields().len() < 4);
        assert!(written(&blooms).len() <= MAX_BLOOMS_BYTES);
    }

    #[test]
    fn base64_matches_the_standard_alphabet_for_every_tail() {
        for len in 0..9usize {
            let bytes: Vec<u8> = (0..len as u8).map(|b| b.wrapping_mul(37)).collect();
            let mut out = Vec::new();
            encode_base64(&bytes, &mut out);
            let text = String::from_utf8(out).expect("ascii");
            assert_eq!(decode_base64(&text, len).as_deref(), Some(bytes.as_slice()));
        }
        assert_eq!(decode_base64("AAAA", 4), None);
        assert_eq!(decode_base64("AA=A", 2), None);
        assert_eq!(decode_base64("AAAA====", 3), None);
    }
}
