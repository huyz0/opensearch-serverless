//! The holders a commit's copy gate confirmed before it was published
//! (docs/specs/ebs-accept EA-iv): `holders`, an array of node ids, at most
//! [`MAX_HOLDERS`]. Readers of a shard on node disks ask them for its
//! bytes before guessing from the ranking, which drifts as nodes come and
//! go. A Java reader skips the field.

use std::borrow::Cow;

use crate::error::FormatError;
use crate::json::{Reader, Token};
use crate::json_write::push_string;

/// The most holders a manifest names, as many as an ask names sources.
pub const MAX_HOLDERS: usize = 8;

/// `manifest` with `holders` (at most the first [`MAX_HOLDERS`]) written
/// as its last field; `None` when there are none or `manifest` does not
/// end as an object does (it is then swapped as it is). `manifest` names
/// no holders yet: it is a freshly encoded one.
#[must_use]
pub fn with_holders(manifest: &[u8], holders: &[&str]) -> Option<Vec<u8>> {
    if holders.is_empty() {
        return None;
    }
    let end = manifest.iter().rposition(|b| !b.is_ascii_whitespace())?;
    let (body, last) = manifest.split_at(end);
    if last.first() != Some(&b'}') || !body.starts_with(b"{") {
        return None;
    }
    let names = holders.iter().take(MAX_HOLDERS);
    let named: usize = names.clone().map(|n| n.len().saturating_add(3)).sum();
    // ALLOC: the manifest and a few short ids, once a gated publish.
    let mut out = Vec::with_capacity(manifest.len().saturating_add(named).saturating_add(16));
    out.extend_from_slice(body);
    // An object with no field yet takes no comma.
    if body.iter().any(|b| !b.is_ascii_whitespace() && *b != b'{') {
        out.push(b',');
    }
    out.extend_from_slice(b"\"holders\":[");
    for (i, name) in names.enumerate() {
        if i > 0 {
            out.push(b',');
        }
        push_string(&mut out, name);
    }
    out.extend_from_slice(b"]}");
    Some(out)
}

/// Reads `holders`' array; past [`MAX_HOLDERS`] the rest are skipped.
pub(crate) fn read_holders<'a>(json: &mut Reader<'a>) -> Result<Vec<Cow<'a, str>>, FormatError> {
    if json.expect_token()? != Token::StartArray {
        return Err(json.error("holders is an array"));
    }
    // ALLOC: at most MAX_HOLDERS ids.
    let mut holders = Vec::new();
    loop {
        match json.expect_token()? {
            Token::EndArray => return Ok(holders),
            Token::Str(name) if holders.len() < MAX_HOLDERS => holders.push(name),
            Token::Str(_) => {}
            _ => return Err(json.error("a holder is a string")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{CommitManifest, ManifestEntry, encode};

    fn manifest() -> Vec<u8> {
        let files = [ManifestEntry {
            name: "_0.si",
            location: "_0.si".into(),
            length: 4,
        }];
        encode(3, Some("w"), &files, 1, 2).expect("encodes")
    }

    // docs/specs/ebs-accept AC-7
    #[test]
    fn the_holders_written_are_read_back_and_the_rest_stays_as_it_was() {
        let plain = manifest();
        let held = with_holders(&plain, &["a", "b\"c"]).expect("written");
        let parsed = CommitManifest::parse(&held).expect("parses");
        assert_eq!(parsed.holders, ["a", "b\"c"]);
        let before = CommitManifest::parse(&plain).expect("parses");
        assert!(before.holders.is_empty());
        assert_eq!(parsed.term, before.term);
        assert_eq!(parsed.writer, before.writer);
        assert_eq!(parsed.files(), before.files());
        assert_eq!(parsed.stage_sequence, before.stage_sequence);
    }

    // docs/specs/ebs-accept AC-7
    #[test]
    fn at_most_eight_holders_are_written_or_read_and_none_writes_nothing() {
        let plain = manifest();
        assert_eq!(with_holders(&plain, &[]), None);
        assert_eq!(with_holders(b"[1]", &["a"]), None, "not an object");
        let many: Vec<String> = (0..12).map(|i| format!("n{i}")).collect();
        let names: Vec<&str> = many.iter().map(String::as_str).collect();
        let held = with_holders(&plain, &names).expect("written");
        assert_eq!(
            CommitManifest::parse(&held).expect("parses").holders.len(),
            MAX_HOLDERS
        );
        assert!(
            !held.windows(4).any(|w| w == b"\"n8\""),
            "the ninth is never written"
        );
        // A longer list someone else wrote is cut on read.
        let mut long = plain[..plain.len() - 1].to_vec();
        long.extend_from_slice(b",\"holders\":[");
        long.extend_from_slice(
            names
                .iter()
                .map(|n| format!("\"{n}\""))
                .collect::<Vec<_>>()
                .join(",")
                .as_bytes(),
        );
        long.extend_from_slice(b"]}");
        assert_eq!(
            CommitManifest::parse(&long).expect("parses").holders.len(),
            MAX_HOLDERS
        );
        let bad = [&plain[..plain.len() - 1], b",\"holders\":[1]}"].concat();
        assert!(CommitManifest::parse(&bad).is_err(), "a holder is a string");
    }
}
