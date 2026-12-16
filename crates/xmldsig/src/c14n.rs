//! Exclusive XML canonicalisation 1.0 without comments
//! (<https://www.w3.org/TR/xml-exc-c14n/>) of one element's subtree, optionally leaving one
//! descendant out (the enveloped-signature transform).
//!
//! A namespace declaration is written on an element when the element or one of its attributes
//! uses the prefix, or the prefix is in the `InclusiveNamespaces` list, and the nearest output
//! ancestor did not already write the same binding. Declarations are sorted by prefix (the
//! default first), attributes by namespace URI then local name.

use crate::Error;
use crate::tree::{Document, Kind, XML_NS};

/// The algorithm URI.
pub const EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";

/// Canonicalises the subtree at `apex` into `out`, leaving `exclude` and its subtree out.
/// `inclusive` lists the `InclusiveNamespaces` prefixes, `None` standing for `#default`.
///
/// # Errors
///
/// `apex` is not an element.
pub fn exclusive(
    doc: &Document,
    apex: usize,
    exclude: Option<usize>,
    inclusive: &[Option<&str>],
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    if doc.element(apex).is_none() {
        return Err(Error::Refused("canonicalising a text node"));
    }
    // ALLOC: the bindings written by output ancestors, one per declaration, bounded by the nodes.
    let mut rendered: Vec<(Option<String>, String)> = Vec::new();
    write(doc, apex, exclude, inclusive, &mut rendered, out);
    Ok(())
}

fn write(
    doc: &Document,
    id: usize,
    exclude: Option<usize>,
    inclusive: &[Option<&str>],
    rendered: &mut Vec<(Option<String>, String)>,
    out: &mut Vec<u8>,
) {
    if Some(id) == exclude {
        return;
    }
    let e = match &doc.node(id).kind {
        Kind::Text(t) => {
            escape_text(t, out);
            return;
        }
        Kind::Element(e) => e,
    };
    // The prefixes this element visibly uses, then the inclusive ones.
    // ALLOC: one entry a used prefix, bounded by the element's attributes.
    let mut prefixes: Vec<Option<&str>> = vec![e.name.prefix.as_deref()];
    for a in &e.attrs {
        if let Some(p) = a.name.prefix.as_deref()
            && p != "xml"
        {
            prefixes.push(Some(p));
        }
    }
    prefixes.extend(inclusive.iter().copied());
    // ALLOC: the bindings this element writes, bounded as above.
    let mut mine: Vec<(Option<String>, String)> = Vec::new();
    for prefix in prefixes {
        if prefix == Some("xml") || mine.iter().any(|(p, _)| p.as_deref() == prefix) {
            continue;
        }
        let value = doc.namespace_of(id, prefix).unwrap_or("");
        let earlier = rendered
            .iter()
            .rev()
            .find(|(p, _)| p.as_deref() == prefix)
            .map(|(_, v)| v.as_str());
        let utilised = prefix.is_none() || doc.namespace_of(id, prefix).is_some();
        let write = match earlier {
            Some(v) => v != value,
            // An empty default with nothing written above needs no `xmlns=""`.
            None => !value.is_empty(),
        };
        if utilised && write {
            // ALLOC: one binding, bounded by the input.
            mine.push((prefix.map(str::to_owned), value.to_owned()));
        }
    }
    mine.sort_by(|a, b| {
        a.0.as_deref()
            .unwrap_or("")
            .cmp(b.0.as_deref().unwrap_or(""))
    });
    out.push(b'<');
    qname(e.name.prefix.as_deref(), &e.name.local, out);
    for (p, v) in &mine {
        match p {
            None => out.extend_from_slice(b" xmlns=\""),
            Some(p) => {
                out.extend_from_slice(b" xmlns:");
                out.extend_from_slice(p.as_bytes());
                out.extend_from_slice(b"=\"");
            }
        }
        escape_attr(v, out);
        out.push(b'"');
    }
    // ALLOC: one reference an attribute, to sort them.
    let mut attrs: Vec<(&str, &crate::tree::Attr)> = e
        .attrs
        .iter()
        .map(|a| {
            let ns = match a.name.prefix.as_deref() {
                None => "",
                Some("xml") => XML_NS,
                Some(p) => doc.namespace_of(id, Some(p)).unwrap_or(""),
            };
            (ns, a)
        })
        .collect();
    attrs.sort_by(|a, b| {
        a.0.cmp(b.0)
            .then_with(|| a.1.name.local.cmp(&b.1.name.local))
    });
    for (_, a) in attrs {
        out.push(b' ');
        qname(a.name.prefix.as_deref(), &a.name.local, out);
        out.extend_from_slice(b"=\"");
        escape_attr(&a.value, out);
        out.push(b'"');
    }
    out.push(b'>');
    let mark = rendered.len();
    rendered.extend(mine);
    for c in &e.children {
        write(doc, *c, exclude, inclusive, rendered, out);
    }
    rendered.truncate(mark);
    out.extend_from_slice(b"</");
    qname(e.name.prefix.as_deref(), &e.name.local, out);
    out.push(b'>');
}

fn qname(prefix: Option<&str>, local: &str, out: &mut Vec<u8>) {
    if let Some(p) = prefix {
        out.extend_from_slice(p.as_bytes());
        out.push(b':');
    }
    out.extend_from_slice(local.as_bytes());
}

fn escape_text(t: &str, out: &mut Vec<u8>) {
    for c in t.chars() {
        match c {
            '&' => out.extend_from_slice(b"&amp;"),
            '<' => out.extend_from_slice(b"&lt;"),
            '>' => out.extend_from_slice(b"&gt;"),
            '\r' => out.extend_from_slice(b"&#xD;"),
            c => push_char(c, out),
        }
    }
}

fn escape_attr(t: &str, out: &mut Vec<u8>) {
    for c in t.chars() {
        match c {
            '&' => out.extend_from_slice(b"&amp;"),
            '<' => out.extend_from_slice(b"&lt;"),
            '"' => out.extend_from_slice(b"&quot;"),
            '\t' => out.extend_from_slice(b"&#x9;"),
            '\n' => out.extend_from_slice(b"&#xA;"),
            '\r' => out.extend_from_slice(b"&#xD;"),
            c => push_char(c, out),
        }
    }
}

fn push_char(c: char, out: &mut Vec<u8>) {
    let mut buf = [0u8; 4];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
}
