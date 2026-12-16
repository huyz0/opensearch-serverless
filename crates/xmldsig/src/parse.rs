//! The strict parser behind [`Document::parse`](crate::Document::parse): a recursive descent
//! over normalised input that builds the node list and refuses every construct the profile
//! does not take.

use crate::Error;
use crate::tree::{Attr, Element, Kind, Limits, Name, Node, XML_NS};

/// Parses `s` (line ends already normalised) into nodes, the root element first.
pub(crate) fn nodes(s: &[u8], limits: Limits) -> Result<Vec<Node>, Error> {
    let mut p = Parser {
        s,
        at: 0,
        limits,
        // ALLOC: one node a construct, at most max_nodes.
        nodes: Vec::new(),
        count: 0,
    };
    p.prolog()?;
    p.element(None, 0)?;
    p.misc()?;
    if p.at != p.s.len() {
        return Err(Error::Syntax("content after the root element"));
    }
    Ok(p.nodes)
}

struct Parser<'a> {
    s: &'a [u8],
    at: usize,
    limits: Limits,
    nodes: Vec<Node>,
    count: usize,
}

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n')
}

fn is_name_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b':' || b >= 0x80
}

fn is_name(b: u8) -> bool {
    is_name_start(b) || b.is_ascii_digit() || b == b'.' || b == b'-'
}

/// Whether `c` is an XML 1.0 `Char`.
fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..)
}

impl Parser<'_> {
    fn advance(&mut self, n: usize) {
        self.at = self.at.saturating_add(n);
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.at).copied()
    }

    fn starts(&self, lit: &str) -> bool {
        self.s
            .get(self.at..)
            .is_some_and(|r| r.starts_with(lit.as_bytes()))
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(is_space) {
            self.advance(1);
        }
    }

    fn expect(&mut self, lit: &str) -> Result<(), Error> {
        if !self.starts(lit) {
            return Err(Error::Syntax("unexpected input"));
        }
        self.advance(lit.len());
        Ok(())
    }

    fn bump(&mut self) -> Result<(), Error> {
        self.count = self.count.saturating_add(1);
        if self.count > self.limits.max_nodes {
            return Err(Error::Limit("nodes"));
        }
        Ok(())
    }

    /// Skips one comment when the limits let comments through; answers whether it did.
    fn skip_comment(&mut self) -> Result<bool, Error> {
        if !(self.limits.comments && self.starts("<!--")) {
            return Ok(false);
        }
        let end = find(self.s, self.at.saturating_add(4), b"-->")
            .ok_or(Error::Syntax("an open comment"))?;
        self.at = end.saturating_add(3);
        Ok(true)
    }

    /// Refuses the constructs no profile here takes.
    fn refuse_markup(&self) -> Result<(), Error> {
        if self.starts("<!--") {
            return Err(Error::Refused("a comment"));
        }
        if self.starts("<!") && !self.starts("<![CDATA[") {
            return Err(Error::Refused("a document type declaration"));
        }
        if self.starts("<?") {
            return Err(Error::Refused("a processing instruction"));
        }
        Ok(())
    }

    fn prolog(&mut self) -> Result<(), Error> {
        if self.starts("<?xml")
            && self
                .s
                .get(self.at.saturating_add(5))
                .is_some_and(|b| is_space(*b))
        {
            let end = find(self.s, self.at, b"?>").ok_or(Error::Syntax("an open declaration"))?;
            let decl = std::str::from_utf8(&self.s[self.at..end]).unwrap_or("");
            if let Some(i) = decl.find("encoding") {
                let rest = decl[i.saturating_add(8)..]
                    .trim_start()
                    .trim_start_matches('=')
                    .trim_start();
                let value = rest.trim_start_matches(['"', '\'']);
                let value = value.split(['"', '\'']).next().unwrap_or("");
                if !value.eq_ignore_ascii_case("utf-8") {
                    return Err(Error::Refused("an encoding other than UTF-8"));
                }
            }
            self.at = end.saturating_add(2);
        }
        self.misc()
    }

    fn misc(&mut self) -> Result<(), Error> {
        loop {
            self.skip_space();
            if self.at < self.s.len() && !self.starts("<") {
                return Err(Error::Syntax("text outside the root element"));
            }
            if self.at >= self.s.len() || !self.skip_comment()? {
                break;
            }
        }
        if self.at < self.s.len() {
            self.refuse_markup()?;
        }
        Ok(())
    }

    fn name(&mut self) -> Result<Name, Error> {
        let start = self.at;
        if !self.peek().is_some_and(is_name_start) {
            return Err(Error::Syntax("a name was expected"));
        }
        while self.peek().is_some_and(is_name) {
            self.advance(1);
        }
        let raw =
            std::str::from_utf8(&self.s[start..self.at]).map_err(|_| Error::Syntax("a name"))?;
        // ALLOC: one name, bounded by the input.
        Ok(match raw.split_once(':') {
            None => Name {
                prefix: None,
                local: raw.to_owned(),
            },
            Some((p, l)) if !p.is_empty() && !l.is_empty() && !l.contains(':') => Name {
                prefix: Some(p.to_owned()),
                local: l.to_owned(),
            },
            Some(_) => return Err(Error::Syntax("a malformed qualified name")),
        })
    }

    /// Reads a reference after `&`, pushing its character.
    fn reference(&mut self, out: &mut String) -> Result<(), Error> {
        let end = find(self.s, self.at, b";").ok_or(Error::Syntax("an open reference"))?;
        let body = std::str::from_utf8(&self.s[self.at.saturating_add(1)..end]).unwrap_or("");
        let c = match body {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) = body.strip_prefix("#x") {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(dec) = body.strip_prefix('#') {
                    dec.parse::<u32>().ok()
                } else {
                    return Err(Error::Refused("an entity reference"));
                };
                code.and_then(char::from_u32)
                    .filter(|c| is_xml_char(*c))
                    .ok_or(Error::Syntax("a bad character reference"))?
            }
        };
        out.push(c);
        self.at = end.saturating_add(1);
        Ok(())
    }

    fn attr_value(&mut self) -> Result<String, Error> {
        let quote = self
            .peek()
            .filter(|q| *q == b'"' || *q == b'\'')
            .ok_or(Error::Syntax("a quote"))?;
        self.advance(1);
        // ALLOC: one value, bounded by the input.
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(Error::Syntax("an open attribute value")),
                Some(q) if q == quote => {
                    self.advance(1);
                    return Ok(out);
                }
                Some(b'<') => return Err(Error::Syntax("'<' in an attribute value")),
                Some(b'&') => self.reference(&mut out)?,
                Some(b'\t' | b'\n') => {
                    out.push(' ');
                    self.advance(1);
                }
                Some(_) => self.char_into(&mut out)?,
            }
        }
    }

    /// Copies one character of literal input, refusing one XML does not allow.
    ///
    /// Only the bytes of that one character are decoded, so a run of text costs time linear in
    /// its length.
    fn char_into(&mut self, out: &mut String) -> Result<(), Error> {
        let width = match self.peek().ok_or(Error::Syntax("end of input"))? {
            0x00..=0x7F => 1,
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return Err(Error::Syntax("UTF-8")),
        };
        let bytes = self
            .s
            .get(self.at..self.at.saturating_add(width))
            .ok_or(Error::Syntax("UTF-8"))?;
        let one = std::str::from_utf8(bytes).map_err(|_| Error::Syntax("UTF-8"))?;
        let c = one.chars().next().ok_or(Error::Syntax("end of input"))?;
        if !is_xml_char(c) {
            return Err(Error::Syntax("a character XML does not allow"));
        }
        out.push(c);
        self.advance(c.len_utf8());
        Ok(())
    }

    fn push(&mut self, parent: Option<usize>, kind: Kind) -> Result<usize, Error> {
        self.bump()?;
        let id = self.nodes.len();
        self.nodes.push(Node { parent, kind });
        if let Some(p) = parent
            && let Kind::Element(e) = &mut self.nodes[p].kind
        {
            e.children.push(id);
        }
        Ok(id)
    }

    fn element(&mut self, parent: Option<usize>, depth: usize) -> Result<(), Error> {
        if depth >= self.limits.max_depth {
            return Err(Error::Limit("depth"));
        }
        self.expect("<")?;
        let name = self.name()?;
        // ALLOC: the element's declarations and attributes, bounded by max_nodes.
        let (mut namespaces, mut attrs) = (Vec::new(), Vec::<Attr>::new());
        loop {
            let spaced = self.peek().is_some_and(is_space);
            self.skip_space();
            match self.peek() {
                Some(b'/' | b'>') => break,
                Some(_) if !spaced => return Err(Error::Syntax("space before an attribute")),
                Some(_) => {}
                None => return Err(Error::Syntax("an open start tag")),
            }
            let a = self.name()?;
            self.skip_space();
            self.expect("=")?;
            self.skip_space();
            let value = self.attr_value()?;
            self.bump()?;
            match (a.prefix.as_deref(), a.local.as_str()) {
                (None, "xmlns") => namespaces.push((None, value)),
                (Some("xmlns"), p) => {
                    if value.is_empty() || p == "xmlns" || (p == "xml") != (value == XML_NS) {
                        return Err(Error::Syntax("a bad namespace declaration"));
                    }
                    namespaces.push((Some(p.to_owned()), value));
                }
                _ => {
                    if attrs.iter().any(|x| x.name == a) {
                        return Err(Error::Syntax("a duplicate attribute"));
                    }
                    attrs.push(Attr { name: a, value });
                }
            }
        }
        if namespaces
            .iter()
            .enumerate()
            .any(|(i, (p, _))| namespaces[..i].iter().any(|(q, _)| q == p))
        {
            return Err(Error::Syntax("a namespace declared twice"));
        }
        let id = self.push(
            parent,
            Kind::Element(Element {
                name: name.clone(),
                namespaces,
                attrs,
                children: Vec::new(),
            }),
        )?;
        if self.starts("/>") {
            self.advance(2);
            return Ok(());
        }
        self.expect(">")?;
        self.content(id, depth)?;
        self.expect("</")?;
        let end = self.name()?;
        if end != name {
            return Err(Error::Syntax("a mismatched end tag"));
        }
        self.skip_space();
        self.expect(">")
    }

    fn content(&mut self, id: usize, depth: usize) -> Result<(), Error> {
        // ALLOC: one text run at a time, bounded by the input.
        let mut text = String::new();
        loop {
            match self.peek() {
                None => return Err(Error::Syntax("an open element")),
                Some(b'<') if self.starts("</") => break,
                Some(b'<') if self.starts("<![CDATA[") => {
                    let start = self.at.saturating_add(9);
                    let end = find(self.s, start, b"]]>").ok_or(Error::Syntax("an open CDATA"))?;
                    let raw = std::str::from_utf8(&self.s[start..end])
                        .map_err(|_| Error::Syntax("UTF-8"))?;
                    if !raw.chars().all(is_xml_char) {
                        return Err(Error::Syntax("a character XML does not allow"));
                    }
                    text.push_str(raw);
                    self.at = end.saturating_add(3);
                }
                Some(b'<') if self.skip_comment()? => {}
                Some(b'<') => {
                    self.refuse_markup()?;
                    self.flush(id, &mut text)?;
                    self.element(Some(id), depth.saturating_add(1))?;
                }
                Some(b'&') => self.reference(&mut text)?,
                Some(b'>') if text.ends_with("]]") => {
                    return Err(Error::Syntax("']]>' in text"));
                }
                Some(_) => self.char_into(&mut text)?,
            }
        }
        self.flush(id, &mut text)
    }

    fn flush(&mut self, id: usize, text: &mut String) -> Result<(), Error> {
        if !text.is_empty() {
            self.push(Some(id), Kind::Text(std::mem::take(text)))?;
        }
        Ok(())
    }
}

fn find(s: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    s.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| from.saturating_add(i))
}
