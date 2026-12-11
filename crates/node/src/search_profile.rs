//! `profile: true` on a search: the response carries `profile.serverless`,
//! where this request's time went, read from the request's own tally
//! ([`oss_blob::cost::RequestCost`]) the node keeps for every search. It adds
//! no store request and no work to a search that did not ask. Stock's
//! per-shard Lucene query tree is not built: `profile.shards` is an empty
//! array so a client that walks it finds nothing to walk.
//!
//! The block is written last, so the `reduce` it reports ends where the
//! rendering of the hits ends, not at the last byte sent.

use std::io::{self, Write};

use oss_blob::S3Op;
use oss_blob::cost::{self, Part};

/// `name` as the inside of a JSON string.
fn escaped(name: &str) -> String {
    let mut out = Vec::new(); // ALLOC: one node name, only for a profile.
    let _ = oss_rest::write_json_str(&mut out, name);
    let text = String::from_utf8(out).unwrap_or_default();
    let inner = text.strip_prefix('"').unwrap_or(&text);
    inner.strip_suffix('"').unwrap_or(inner).to_owned()
}

/// The `"profile":{...}` member of a response, from the tally of the request
/// so far.
pub(crate) fn member() -> String {
    let tally = cost::capture().unwrap_or_default();
    let total = tally.elapsed_nanos();
    let (coordinate, wait, reduce) = match tally.coordinate_nanos() {
        Some(c) => {
            let w = tally.fan_out_nanos();
            (c, w, total.saturating_sub(c).saturating_sub(w))
        }
        None => (total, 0, 0),
    };
    let reads = |op| tally.requests(op);
    let part = |p: Part| {
        format!(
            "{{\"count\":{},\"time_in_nanos\":{}}}",
            tally.part_calls(p),
            tally.part_nanos(p)
        )
    };
    let legs = tally.peer_legs();
    let nodes = legs
        .iter()
        .map(|(node, calls, nanos)| {
            format!(
                "{{\"node_id\":\"{}\",\"calls\":{calls},\"time_in_nanos\":{nanos}}}",
                escaped(node)
            )
        })
        .collect::<Vec<_>>() // ALLOC: at most NAMED + 1 entries, only for a profile.
        .join(",");
    let slowest = legs
        .iter()
        .find(|(node, _, _)| node != cost::PEER_OTHERS)
        .map_or(String::new(), |(node, _, _)| {
            format!(",\"slowest_node\":\"{}\"", escaped(node))
        });
    // ALLOC: one small string, only for a search that asked for a profile.
    format!(
        "\"profile\":{{\"shards\":[],\"serverless\":{{\"took_in_nanos\":{total},\
         \"source\":\"{}\",\
         \"coordinate_in_nanos\":{coordinate},\"shard_wait_in_nanos\":{wait},\"reduce_in_nanos\":{reduce},\
         \"store\":{{\"get\":{},\"get_range\":{},\"head\":{},\"bytes_read\":{},\
         \"time_in_nanos\":{},\"coordinate_time_in_nanos\":{}}},\
         \"shard\":{},\"open\":{},\"recheck\":{},\"nodes\":[{nodes}]{slowest}}}}}",
        tally.source_label(),
        reads(S3Op::Get),
        reads(S3Op::GetRange),
        reads(S3Op::Head),
        tally.bytes_read(),
        tally.part_nanos(Part::Store),
        tally.coordinate_store_nanos(),
        part(Part::Shard),
        part(Part::Open),
        part(Part::Recheck),
    )
}

#[cfg(any(feature = "coordinator", test))]
/// [`splice`] when `profile` was asked for, else `body` as it is.
pub(crate) fn splice_if(profile: bool, body: Vec<u8>) -> Vec<u8> {
    if profile { splice(body) } else { body }
}

#[cfg(any(feature = "coordinator", test))]
/// `body`, a JSON object, with the profile as its last member.
pub(crate) fn splice(mut body: Vec<u8>) -> Vec<u8> {
    let Some(end) = body.iter().rposition(|b| *b == b'}') else {
        return body;
    };
    let tail = body.split_off(end);
    let empty = body
        .iter()
        .rev()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|b| *b == b'{');
    if !empty {
        body.push(b',');
    }
    body.extend_from_slice(member().as_bytes());
    body.extend_from_slice(&tail);
    body
}

/// A writer that holds back the last byte it is given and, when finished,
/// writes the profile before it: a streamed response is one JSON object that
/// ends in `}`.
pub(crate) struct Closing<'a> {
    out: &'a mut dyn Write,
    held: Option<u8>,
    /// The byte before the held one.
    before: u8,
}

impl<'a> Closing<'a> {
    pub(crate) fn new(out: &'a mut dyn Write) -> Self {
        Self {
            out,
            held: None,
            before: 0,
        }
    }

    /// Writes the profile and the closing brace.
    pub(crate) fn finish(mut self) -> io::Result<()> {
        match self.held.take() {
            Some(b'}') => {
                if self.before != b'{' {
                    self.out.write_all(b",")?;
                }
                self.out.write_all(member().as_bytes())?;
                self.out.write_all(b"}")
            }
            // Not a JSON object: nothing to add a member to.
            held => {
                if let Some(byte) = held {
                    self.out.write_all(&[byte])?;
                }
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a profiled response did not end in an object",
                ))
            }
        }
    }
}

impl Write for Closing<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let Some((last, rest)) = buf.split_last() else {
            return Ok(0);
        };
        if let Some(held) = self.held.take() {
            self.out.write_all(&[held])?;
            self.before = held;
        }
        self.out.write_all(rest)?;
        if let Some(b) = rest.last() {
            self.before = *b;
        }
        self.held = Some(*last);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_gets_the_profile_as_its_last_member() {
        let out = splice(br#"{"took":1,"hits":{"hits":[]}}"#.to_vec());
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.starts_with(
                r#"{"took":1,"hits":{"hits":[]},"profile":{"shards":[],"serverless":{"#
            )
        );
        assert!(text.ends_with("}}}"));
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["profile"]["serverless"]["source"], "memory");
        assert!(v["profile"]["serverless"]["took_in_nanos"].is_u64());
        assert_eq!(v["took"], 1);
    }

    #[test]
    fn an_empty_object_takes_no_comma() {
        let text = String::from_utf8(splice(b"{}".to_vec())).unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap();
        assert!(text.starts_with(r#"{"profile""#));
    }

    #[test]
    fn a_stream_of_an_empty_object_takes_no_comma_and_a_stream_that_is_not_an_object_fails() {
        let mut sink = Vec::new();
        let mut closing = Closing::new(&mut sink);
        closing.write_all(b"{}").unwrap();
        closing.finish().unwrap();
        serde_json::from_slice::<serde_json::Value>(&sink).unwrap();
        let mut sink = Vec::new();
        let mut closing = Closing::new(&mut sink);
        closing.write_all(b"[1]").unwrap();
        assert!(closing.finish().is_err());
    }

    #[test]
    fn a_stream_is_closed_with_the_profile_however_it_was_cut() {
        for chunks in [
            vec![&br#"{"a":1}"#[..]],
            vec![&br#"{"a":"#[..], &b"1"[..], &b"}"[..]],
            vec![&b"{"[..], &b"\"a\":1"[..], &b"}"[..]],
        ] {
            let mut sink = Vec::new();
            let mut closing = Closing::new(&mut sink);
            for c in chunks {
                closing.write_all(c).unwrap();
            }
            // The brace is held, so the profile can come before it.
            closing.finish().unwrap();
            let v: serde_json::Value = serde_json::from_slice(&sink).unwrap();
            assert_eq!(v["a"], 1);
            assert!(v["profile"]["serverless"]["store"]["get"].is_u64());
        }
    }
}

#[cfg(test)]
mod peer_tests {
    use super::escaped;

    // docs/specs/search-profile-peers AC-3: a name is written as the inside of
    // a JSON string, whatever it holds.
    #[test]
    fn a_node_name_with_quotes_and_backslashes_stays_valid_json() {
        for name in ["w", "a\"", "\"a", "b\\", "\"\"", "c\nd"] {
            let json = format!("\"{}\"", escaped(name));
            let back: String = serde_json::from_str(&json).expect("valid json");
            assert_eq!(back.replace(['\n'], "\n"), name.replace(['\n'], "\n"));
        }
    }
}
