//! The keytab file the acceptor reads at start: MIT's format version 0x502, every entry's
//! principal, key version, encryption type and key. Entries of an encryption type this acceptor
//! does not take are skipped, not refused, since a keytab usually holds several.

use super::crypto::key_len;

/// The largest keytab read.
pub const MAX_BYTES: usize = 64 * 1024;
/// The most entries kept.
pub const MAX_ENTRIES: usize = 256;

/// One key of the keytab.
#[derive(Clone, PartialEq, Eq)]
pub struct Key {
    /// The principal's name components, as `HTTP` and `node.example.com`.
    pub name: Vec<String>,
    /// The principal's realm.
    pub realm: String,
    /// The key version number.
    pub kvno: u32,
    /// The encryption type.
    pub etype: i32,
    /// The key.
    pub key: Vec<u8>,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Key")
            .field("name", &self.name)
            .field("realm", &self.realm)
            .field("kvno", &self.kvno)
            .field("etype", &self.etype)
            .finish_non_exhaustive()
    }
}

impl Key {
    /// The principal as `HTTP/node.example.com@EXAMPLE.COM`.
    #[must_use]
    pub fn principal(&self) -> String {
        // ALLOC: one principal name, at most a few hundred bytes, at start.
        format!("{}@{}", self.name.join("/"), self.realm)
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1)?.first().copied()
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn text(&mut self) -> Option<String> {
        let len = usize::from(self.u16()?);
        // ALLOC: one name component of at most 64 KiB, at start.
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

/// The keys of a keytab file's bytes, or why it is refused.
///
/// # Errors
///
/// The file is too large, is not version 0x502, is cut short, or holds no key this acceptor can
/// use.
pub fn parse(bytes: &[u8]) -> Result<Vec<Key>, String> {
    if bytes.len() > MAX_BYTES {
        return Err(format!("the keytab is over {MAX_BYTES} bytes"));
    }
    let mut r = Reader(bytes);
    if r.take(2) != Some(&[0x05, 0x02][..]) {
        return Err("the keytab is not format 0x502".to_owned());
    }
    // ALLOC: at most MAX_ENTRIES keys, at start.
    let mut keys = Vec::new();
    while !r.0.is_empty() {
        let size = i32::from_be_bytes(
            r.take(4)
                .ok_or("the keytab is cut short")?
                .try_into()
                .map_err(|_| "the keytab is cut short")?,
        );
        let len = usize::try_from(size.unsigned_abs()).map_err(|_| "a keytab entry is too long")?;
        let body = r.take(len).ok_or("the keytab is cut short")?;
        if size <= 0 {
            continue;
        }
        let key = entry(body).ok_or("a keytab entry does not parse")?;
        if let Some(key) = key {
            if keys.len() == MAX_ENTRIES {
                return Err(format!("the keytab holds over {MAX_ENTRIES} keys"));
            }
            keys.push(key);
        }
    }
    if keys.is_empty() {
        return Err("the keytab holds no aes128- or aes256-cts-hmac-sha1-96 key".to_owned());
    }
    Ok(keys)
}

/// One entry: `None` inside when its encryption type is not taken.
fn entry(body: &[u8]) -> Option<Option<Key>> {
    let mut r = Reader(body);
    let count = r.u16()?;
    let realm = r.text()?;
    // ALLOC: one principal's components, at start.
    let mut name = Vec::new();
    for _ in 0..count {
        name.push(r.text()?);
    }
    let _name_type = r.u32()?;
    let _timestamp = r.u32()?;
    let kvno8 = r.u8()?;
    let etype = i32::from(r.u16()?);
    let key_bytes = usize::from(r.u16()?);
    let key = r.take(key_bytes)?;
    let kvno = match r.u32() {
        Some(k) if k != 0 => k,
        _ => u32::from(kvno8),
    };
    if key_len(etype) != Some(key.len()) {
        return Some(None);
    }
    Some(Some(Key {
        name,
        realm,
        kvno,
        etype,
        // ALLOC: one key of 16 or 32 bytes, at start.
        key: key.to_vec(),
    }))
}

#[cfg(test)]
mod tests {
    // ARITH: test sizes are small constants; an overflow panics the test.
    #![allow(clippy::arithmetic_side_effects)]
    use super::*;

    fn entry_bytes(name: &[&str], etype: u16, key: &[u8], kvno: Option<u32>) -> Vec<u8> {
        let mut e = Vec::new();
        e.extend_from_slice(&u16::try_from(name.len()).expect("n").to_be_bytes());
        for part in std::iter::once("EXAMPLE.COM").chain(name.iter().copied()) {
            e.extend_from_slice(&u16::try_from(part.len()).expect("n").to_be_bytes());
            e.extend_from_slice(part.as_bytes());
        }
        e.extend_from_slice(&1u32.to_be_bytes());
        e.extend_from_slice(&0u32.to_be_bytes());
        e.push(3);
        e.extend_from_slice(&etype.to_be_bytes());
        e.extend_from_slice(&u16::try_from(key.len()).expect("n").to_be_bytes());
        e.extend_from_slice(key);
        if let Some(k) = kvno {
            e.extend_from_slice(&k.to_be_bytes());
        }
        e
    }

    fn file(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut f = vec![5, 2];
        for e in entries {
            f.extend_from_slice(&i32::try_from(e.len()).expect("n").to_be_bytes());
            f.extend_from_slice(e);
        }
        f
    }

    #[test]
    fn keys_of_taken_types_are_read_and_others_skipped() {
        let f = file(&[
            entry_bytes(&["HTTP", "node"], 23, &[1; 16], None),
            entry_bytes(&["HTTP", "node"], 18, &[2; 32], Some(300)),
            entry_bytes(&["HTTP", "node"], 17, &[3; 16], None),
        ]);
        let keys = parse(&f).expect("parses");
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].principal(), "HTTP/node@EXAMPLE.COM");
        assert_eq!((keys[0].kvno, keys[0].etype), (300, 18));
        assert_eq!((keys[1].kvno, keys[1].etype), (3, 17));
        assert!(
            !format!("{:?}", keys[0]).contains('2'),
            "no key in debug output"
        );
    }

    #[test]
    fn a_bad_file_is_refused() {
        let good = entry_bytes(&["HTTP", "node"], 18, &[2; 32], None);
        let mut hole = file(std::slice::from_ref(&good));
        hole.extend_from_slice(&(-4i32).to_be_bytes());
        hole.extend_from_slice(&[0; 4]);
        assert_eq!(parse(&hole).expect("a hole is skipped").len(), 1);
        for bad in [
            vec![5, 1],
            file(&[entry_bytes(&["HTTP"], 23, &[1; 16], None)]),
            file(std::slice::from_ref(&good))[..20].to_vec(),
            file(&[entry_bytes(&["HTTP"], 18, &[1; 16], None)]),
            vec![0; MAX_BYTES + 1],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }
}
