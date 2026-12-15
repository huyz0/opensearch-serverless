//! Conditional writes and historical reads use the same signed request path.
use super::request::{failure, header};
use super::*;
use crate::{S3Op, http_date};
use crate::{
    register::tagged::Precondition,
    versions::{UNSUPPORTED, Version, Versions, valid},
};
use std::io::Read;
use ureq::http::Method;

pub(super) type Answer = (GetOutcome, Option<String>, Option<String>);
fn identity(tag: Option<String>, id: Option<String>) -> BlobResult<Version> {
    let tag = tag
        .filter(|s| s.len() > 2 && s.starts_with('"') && s.ends_with('"'))
        .ok_or(UNSUPPORTED)?;
    let id = id.filter(|s| valid(s)).ok_or(UNSUPPORTED)?;
    Ok(Version { tag, id })
}
impl Versions for S3Store {
    fn enabled(&self) -> BlobResult<()> {
        self.run(|_| {
            Some((
                (|| {
                    let mut r = self.send(
                        S3Op::Get,
                        Method::GET,
                        None,
                        &[("versioning", "")],
                        &[],
                        None,
                    )?;
                    if r.status().as_u16() != 200 {
                        return Err(request::failure(&mut r));
                    }
                    let mut buf = [0; 4096];
                    let n = bounded(&mut r.body_mut().as_reader(), &mut buf)?;
                    let s = std::str::from_utf8(&buf[..n]).map_err(|_| UNSUPPORTED)?;
                    if s.contains("<Status>Enabled</Status>")
                        && s.contains("</VersioningConfiguration>")
                    {
                        Ok(())
                    } else {
                        Err(UNSUPPORTED)
                    }
                })(),
                true,
            ))
        })
    }
    fn read(
        &self,
        key: &str,
        id: Option<&str>,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<(GetOutcome, Version)> {
        check_key(key)?;
        check_buf(buf)?;
        if id.is_some_and(|s| !valid(s)) || matches!(range, ByteRange::From { len: 0, .. }) {
            return Err(UNSUPPORTED);
        }
        self.run(|_| {
            let (result, again) = self.get_version_once(key, id, range, buf, sink);
            Some((
                result.and_then(|(out, tag, address)| {
                    let v = identity(tag, address)?;
                    if id.is_some_and(|s| s != v.id) {
                        return Err(UNSUPPORTED);
                    }
                    Ok((out, v))
                }),
                again,
            ))
        })
    }
    fn append(
        &self,
        key: &str,
        expected: Option<&str>,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<Option<Version>> {
        let token = self.writer_token();
        let cond = Condition {
            pre: expected.map_or(Precondition::Absent, Precondition::Matches),
            writer: &token,
        };
        let mut last = 0;
        match self.write(key, body, buf, Some(cond), &mut last)? {
            PutAnswer::Stored(tag, id) => identity(tag, id).map(Some),
            PutAnswer::Refused => {
                self.meter.record_error();
                if last == 0 {
                    Ok(None)
                } else {
                    Err(BlobError::Unavailable)
                }
            }
        }
    }
    fn age(&self, key: &str, id: &str) -> BlobResult<Option<u64>> {
        check_key(key)?;
        if !valid(id) {
            return Err(UNSUPPORTED);
        }
        self.run(|_| Some((self.age_once(key, Some(id)), true)))
    }
    fn remove(&self, key: &str, id: &str) -> BlobResult<()> {
        check_key(key)?;
        if !valid(id) {
            return Err(UNSUPPORTED);
        }
        self.run(|_| {
            Some((
                (|| {
                    let mut r = self.send(
                        S3Op::Delete,
                        Method::DELETE,
                        Some(key),
                        &[("versionId", id)],
                        &[],
                        None,
                    )?;
                    match r.status().as_u16() {
                        200 | 204 => Ok(()),
                        _ => Err(request::failure(&mut r)),
                    }
                })(),
                true,
            ))
        })
    }
    fn history(&self, key: &str, after: Option<&str>) -> BlobResult<Vec<String>> {
        check_key(key)?;
        if after.is_some_and(|s| !valid(s)) {
            return Err(UNSUPPORTED);
        }
        let q = [
            ("versions", ""),
            ("prefix", key),
            ("max-keys", "128"),
            ("key-marker", key),
            ("version-id-marker", after.unwrap_or_default()),
        ];
        self.run(|_| {
            Some((
                (|| {
                    // LIST: opaque historical IDs cannot be derived after a cold restart.
                    let mut r = self.send(
                        S3Op::List,
                        Method::GET,
                        None,
                        &q[..if after.is_some() { 5 } else { 3 }],
                        &[],
                        None,
                    )?;
                    if r.status().as_u16() != 200 {
                        return Err(request::failure(&mut r));
                    }
                    parse(&mut r.body_mut().as_reader(), key)
                })(),
                true,
            ))
        })
    }
}
fn bounded(r: &mut dyn Read, buf: &mut [u8]) -> BlobResult<usize> {
    let mut n = 0usize;
    while n < buf.len() {
        let got = r.read(&mut buf[n..]).map_err(|_| BlobError::Unavailable)?;
        if got == 0 {
            return Ok(n);
        }
        n = n.saturating_add(got);
    }
    Err(UNSUPPORTED)
}
// Keep a single XML token at a time and reject foreign keys and delete markers.
fn parse(reader: &mut dyn Read, key: &str) -> BlobResult<Vec<String>> {
    // ALLOC: one bounded XML token and 128 opaque identifiers.
    let mut ids = Vec::with_capacity(128);
    let mut token = Vec::with_capacity(8192);
    let mut block = [0; 4096];
    let mut inside = false;
    let mut matched = false;
    let mut id = None;
    let mut end = false;
    let mut truncated = None;
    loop {
        let n = reader
            .read(&mut block)
            .map_err(|_| BlobError::Unavailable)?;
        if n == 0 {
            break;
        }
        for &b in &block[..n] {
            if token.len() >= 8192 {
                return Err(UNSUPPORTED);
            }
            if b != b'>' {
                token.push(b);
                continue;
            }
            let (text, name) =
                token.split_at(token.iter().position(|b| *b == b'<').ok_or(UNSUPPORTED)?);
            match name {
                b"<Version" if !inside && !end => inside = true,
                b"</Key" if inside => {
                    // ALLOC: XML decoder caps decoded keys at MAX_KEY_BYTES.
                    let mut decoded = Vec::new();
                    xml::decode(text, &mut decoded)?;
                    if decoded != key.as_bytes() {
                        return Err(UNSUPPORTED);
                    }
                    matched = true;
                }
                b"</VersionId" if inside => {
                    let value = std::str::from_utf8(text).map_err(|_| UNSUPPORTED)?;
                    if !valid(value) || id.is_some() {
                        return Err(UNSUPPORTED);
                    }
                    // ALLOC: validated version ID, at most 1024 bytes.
                    id = Some(value.to_owned());
                }
                b"</Version" if inside && matched && ids.len() < 128 => {
                    ids.push(id.take().ok_or(UNSUPPORTED)?);
                    inside = false;
                    matched = false;
                }
                b"</IsTruncated" => {
                    truncated = Some(match text {
                        b"true" => true,
                        b"false" => false,
                        _ => return Err(UNSUPPORTED),
                    })
                }
                b"</ListVersionsResult" => end = true,
                b"<DeleteMarker" | b"<Version" | b"</Version" | b"<Error" => {
                    return Err(UNSUPPORTED);
                }
                _ => {}
            }
            token.clear();
        }
    }
    if !end || inside || truncated.is_none() || truncated == Some(true) && ids.len() != 128 {
        return Err(UNSUPPORTED);
    }
    Ok(ids)
}
impl S3Store {
    /// One HEAD for the object's age in milliseconds: the response's `Date`
    /// less its `Last-Modified`, both stamped by the store.
    pub(super) fn age_once(&self, key: &str, id: Option<&str>) -> BlobResult<Option<u64>> {
        let query = [("versionId", id.unwrap_or_default())];
        let mut response = self.send(
            S3Op::Head,
            Method::HEAD,
            Some(key),
            &query[..usize::from(id.is_some())],
            &[],
            None,
        )?;
        if response.status().as_u16() == 200
            && id.is_some()
            && header(&response, "x-amz-version-id") != id
        {
            return Err(UNSUPPORTED);
        }
        match response.status().as_u16() {
            200 => {
                let date = header(&response, "date").and_then(http_date::parse);
                let modified = header(&response, "last-modified").and_then(http_date::parse);
                match (date, modified) {
                    (Some(date), Some(modified)) => {
                        Ok(Some(date.saturating_sub(modified).saturating_mul(1_000)))
                    }
                    _ => Err(BlobError::Protocol("no Date or Last-Modified")),
                }
            }
            404 => Ok(None),
            _ => Err(failure(&mut response)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_response_is_exact() {
        let doc=b"<ListVersionsResult><IsTruncated>false</IsTruncated><Version><Key>a&amp;b</Key><VersionId>f+/=</VersionId></Version></ListVersionsResult>";
        assert_eq!(parse(&mut &doc[..], "a&b").unwrap(), ["f+/="]);
        assert!(parse(&mut &doc[..], "x").is_err());
        assert!(parse(&mut &doc[..88], "a&b").is_err());
        assert!(parse(&mut &b"<DeleteMarker>"[..], "x").is_err());
        assert!(identity(Some("\"tag\"".into()), Some("null".into())).is_err());
        assert!(identity(Some("\"tag\"".into()), Some("abc".into())).is_ok());
        assert!(bounded(&mut &doc[..], &mut [0; 3]).is_err());
        assert_eq!(bounded(&mut &doc[..], &mut [0; 512]).unwrap(), doc.len());
    }
}
