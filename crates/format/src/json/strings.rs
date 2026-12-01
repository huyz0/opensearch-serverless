//! JSON strings: scanning, escapes, and checking a skipped string without
//! decoding it.

use std::borrow::Cow;

use super::{Reader, escape};
use crate::error::FormatError;

impl<'a> Reader<'a> {
    /// A string's content, after its opening quote; leaves the reader past the
    /// closing one.
    pub(super) fn string(&mut self) -> Result<Cow<'a, str>, FormatError> {
        let start = self.at;
        loop {
            self.at = escape::plain_end(self.bytes, self.at);
            match self.bytes.get(self.at) {
                None => return Err(self.truncated()),
                Some(b'"') => {
                    let raw = self.bytes.get(start..self.at).unwrap_or_default();
                    self.bump();
                    return std::str::from_utf8(raw)
                        .map(Cow::Borrowed)
                        .map_err(|_| self.corrupt("a string is not UTF-8"));
                }
                Some(b'\\') if !self.decode => return self.scan_escaped(start),
                Some(b'\\') => return self.escaped(start).map(Cow::Owned),
                Some(b) if *b < 0x20 => {
                    return Err(self.corrupt("a string holds a control character"));
                }
                Some(_) => self.bump(),
            }
        }
    }

    /// The rest of a string that holds an escape, checked as [`Reader::escaped`]
    /// checks it, and returned raw, escapes undecoded, without a copy.
    fn scan_escaped(&mut self, start: usize) -> Result<Cow<'a, str>, FormatError> {
        loop {
            self.at = escape::plain_end(self.bytes, self.at);
            match self.bytes.get(self.at) {
                None => return Err(self.truncated()),
                Some(b'"') => {
                    let raw = self.bytes.get(start..self.at).unwrap_or_default();
                    self.bump();
                    return std::str::from_utf8(raw)
                        .map(Cow::Borrowed)
                        .map_err(|_| self.corrupt("a string is not UTF-8"));
                }
                Some(b'\\') => {
                    self.bump();
                    self.escape()?;
                }
                Some(b) if *b < 0x20 => {
                    return Err(self.corrupt("a string holds a control character"));
                }
                Some(_) => self.bump(),
            }
        }
    }

    /// The rest of a string that holds an escape, decoded into a new string
    /// in one pass: plain runs are copied whole, the common escapes are
    /// decoded in place, `\u` goes through [`Reader::escape`], and the UTF-8
    /// of the result is checked once at the end.
    fn escaped(&mut self, start: usize) -> Result<String, FormatError> {
        let plain = self.bytes.get(start..self.at).unwrap_or_default();
        // ALLOC: one string per escaped JSON string, no longer than the record the caller bounded.
        let mut out: Vec<u8> = Vec::with_capacity(plain.len().saturating_add(16));
        out.extend_from_slice(plain);
        loop {
            let end = escape::plain_end(self.bytes, self.at);
            out.extend_from_slice(self.bytes.get(self.at..end).unwrap_or_default());
            self.at = end;
            match self.bytes.get(end) {
                None => return Err(self.truncated()),
                Some(b'"') => {
                    self.bump();
                    return String::from_utf8(out)
                        .map_err(|_| self.corrupt("a string is not UTF-8"));
                }
                Some(b'\\') => {
                    self.bump();
                    match self.bytes.get(self.at).copied() {
                        Some(b @ (b'"' | b'\\' | b'/')) => {
                            out.push(b);
                            self.bump();
                        }
                        Some(b'n') => {
                            out.push(b'\n');
                            self.bump();
                        }
                        Some(b't') => {
                            out.push(b'\t');
                            self.bump();
                        }
                        _ => {
                            let decoded = self.escape()?;
                            let mut utf8 = [0u8; 4];
                            out.extend_from_slice(decoded.encode_utf8(&mut utf8).as_bytes());
                        }
                    }
                }
                Some(_) => return Err(self.corrupt("a string holds a control character")),
            }
        }
    }

    fn escape(&mut self) -> Result<char, FormatError> {
        let Some(b) = self.bytes.get(self.at).copied() else {
            return Err(self.truncated());
        };
        self.bump();
        Ok(match b {
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let high = self.hex4()?;
                if (0xD800..0xDC00).contains(&high) {
                    if self.bytes.get(self.at..self.at.saturating_add(2)) != Some(b"\\u") {
                        return Err(self.corrupt("a string holds a lone surrogate"));
                    }
                    self.at = self.at.saturating_add(2);
                    let low = self.hex4()?;
                    if !(0xDC00..0xE000).contains(&low) {
                        return Err(self.corrupt("a string holds a lone surrogate"));
                    }
                    let units = [
                        u16::try_from(high).unwrap_or_default(),
                        u16::try_from(low).unwrap_or_default(),
                    ];
                    char::decode_utf16(units)
                        .next()
                        .and_then(Result::ok)
                        .ok_or_else(|| self.corrupt("a string holds a lone surrogate"))?
                } else {
                    char::from_u32(high)
                        .ok_or_else(|| self.corrupt("a string holds a lone surrogate"))?
                }
            }
            _ => return Err(self.corrupt("a string holds an unknown escape")),
        })
    }

    fn hex4(&mut self) -> Result<u32, FormatError> {
        let end = self.at.saturating_add(4);
        let Some(digits) = self.bytes.get(self.at..end) else {
            return Err(self.truncated());
        };
        let mut value = 0u32;
        for d in digits {
            let nibble = char::from(*d)
                .to_digit(16)
                .ok_or_else(|| self.corrupt("a \\u escape is not hex"))?;
            value = (value << 4) | nibble;
        }
        self.at = end;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::Token;

    fn read(json: &[u8]) -> Result<String, FormatError> {
        match Reader::new(json, "test").expect_token()? {
            Token::Str(s) => Ok(s.into_owned()),
            other => panic!("not a string: {other:?}"),
        }
    }

    #[test]
    fn every_escape_decodes() {
        let cases: [(&str, &str); 10] = [
            (r#""a\"b""#, "a\"b"),
            (r#""a\\b""#, "a\\b"),
            (r#""a\/b""#, "a/b"),
            (r#""\n\t\r\b\f""#, "\n\t\r\u{8}\u{c}"),
            (r#""café""#, "caf\u{e9}"),
            (r#""\u0001x""#, "\u{1}x"),
            (r#""😀!""#, "\u{1F600}!"),
            (
                r#""plain run of text then \n and more plain text""#,
                "plain run of text then \n and more plain text",
            ),
            (
                "\"h\u{e9}llo \\\"w\u{f6}rld\\\"\"",
                "h\u{e9}llo \"w\u{f6}rld\"",
            ),
            (r#""\"\"\"\"\"\"\"\"\"\"\"\"""#, "\"\"\"\"\"\"\"\"\"\"\"\""),
        ];
        for (json, want) in cases {
            assert_eq!(read(json.as_bytes()).unwrap(), want, "{json}");
        }
    }

    #[test]
    fn a_bad_string_is_refused() {
        for json in [
            &br#""a\ud83dz""#[..],
            br#""a\ude00""#,
            br#""a\q""#,
            br#""a\u12""#,
            br#""a\u12zz""#,
            b"\"a\\n\x01\"",
            b"\"a\x01\"",
            br#""unterminated \n"#,
            b"\"a\\n\xff\"",
        ] {
            assert!(read(json).is_err(), "{}", String::from_utf8_lossy(json));
        }
    }
}
