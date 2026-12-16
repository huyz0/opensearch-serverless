//! A strict XML 1.0 parser into a bounded tree: elements, attributes and text only.
//!
//! Refused anywhere: a document type declaration, a processing instruction other than the XML
//! declaration, a comment, an entity other than the five predefined ones, an undeclared
//! namespace prefix, a duplicate attribute, a non-UTF-8 encoding, and input past [`Limits`].
//! Line ends are normalised and attribute values are normalised as XML 1.0 requires, so the
//! tree holds what a conforming parser hands canonicalisation.

use crate::Error;

/// The XML namespace, bound to the `xml` prefix.
pub const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// How much a document may hold.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The most input bytes.
    pub max_bytes: usize,
    /// The deepest element nesting.
    pub max_depth: usize,
    /// The most nodes: elements, text runs and attributes together.
    pub max_nodes: usize,
    /// Whether comments are dropped rather than refused. Only for a document no signature
    /// covers, such as IdP metadata: dropping a comment joins the text around it.
    pub comments: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_bytes: 512 * 1024,
            max_depth: 64,
            max_nodes: 4096,
            comments: false,
        }
    }
}

/// A namespace-qualified name as written: an optional prefix and a local part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name {
    /// The prefix, `None` when unprefixed.
    pub prefix: Option<String>,
    /// The local part.
    pub local: String,
}

/// An attribute other than a namespace declaration.
#[derive(Debug, Clone)]
pub struct Attr {
    /// The attribute's name.
    pub name: Name,
    /// Its value, normalised.
    pub value: String,
}

/// An element.
#[derive(Debug, Clone)]
pub struct Element {
    /// The element's name.
    pub name: Name,
    /// Namespace declarations on this element: prefix (`None` for the default) and URI.
    pub namespaces: Vec<(Option<String>, String)>,
    /// Its other attributes, in document order.
    pub attrs: Vec<Attr>,
    /// Its children, in document order.
    pub children: Vec<usize>,
}

/// What a node is.
#[derive(Debug, Clone)]
pub enum Kind {
    /// An element.
    Element(Element),
    /// A run of character data (adjacent text and CDATA merged).
    Text(String),
}

/// One node of the tree.
#[derive(Debug, Clone)]
pub struct Node {
    /// The parent element, `None` for the root element.
    pub parent: Option<usize>,
    /// What it is.
    pub kind: Kind,
}

/// A parsed document; node 0 is the root element.
#[derive(Debug, Clone)]
pub struct Document {
    nodes: Vec<Node>,
}

impl Document {
    /// Parses `input` under `limits`.
    ///
    /// # Errors
    ///
    /// The input is not well-formed, uses a refused construct, or is past `limits`.
    pub fn parse(input: &[u8], limits: Limits) -> Result<Self, Error> {
        if input.len() > limits.max_bytes {
            return Err(Error::Limit("input bytes"));
        }
        let text = std::str::from_utf8(input).map_err(|_| Error::Syntax("not UTF-8"))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        // ALLOC: one copy of the input, at most max_bytes.
        let normalised = text.replace("\r\n", "\n").replace('\r', "\n");
        let nodes = crate::parse::nodes(normalised.as_bytes(), limits)?;
        let doc = Self { nodes };
        doc.check_prefixes()?;
        Ok(doc)
    }

    /// The node `id`.
    ///
    /// # Panics
    ///
    /// `id` is not a node of this document.
    #[must_use]
    pub fn node(&self, id: usize) -> &Node {
        &self.nodes[id]
    }

    /// How many nodes the document holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Always false: a document has a root element.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The element `id`, `None` for a text node.
    #[must_use]
    pub fn element(&self, id: usize) -> Option<&Element> {
        match &self.nodes.get(id)?.kind {
            Kind::Element(e) => Some(e),
            Kind::Text(_) => None,
        }
    }

    /// The namespace URI `prefix` is bound to at `id`, walking up the ancestors; `None` when
    /// unbound (and, for the default namespace, when it is empty).
    #[must_use]
    pub fn namespace_of(&self, id: usize, prefix: Option<&str>) -> Option<&str> {
        if prefix == Some("xml") {
            return Some(XML_NS);
        }
        let mut at = Some(id);
        while let Some(i) = at {
            if let Some(e) = self.element(i)
                && let Some((_, uri)) = e.namespaces.iter().find(|(p, _)| p.as_deref() == prefix)
            {
                return (!uri.is_empty()).then_some(uri.as_str());
            }
            at = self.nodes[i].parent;
        }
        None
    }

    /// Whether element `id` is `local` in namespace `ns`.
    #[must_use]
    pub fn is(&self, id: usize, ns: &str, local: &str) -> bool {
        self.element(id).is_some_and(|e| {
            e.name.local == local && self.namespace_of(id, e.name.prefix.as_deref()) == Some(ns)
        })
    }

    /// The child elements of `id`, in order.
    pub fn child_elements(&self, id: usize) -> impl Iterator<Item = usize> + '_ {
        self.element(id)
            .into_iter()
            .flat_map(|e| e.children.iter().copied())
            .filter(|c| self.element(*c).is_some())
    }

    /// Whether every text child of `id` is whitespace, so it holds only elements.
    #[must_use]
    pub fn only_elements(&self, id: usize) -> bool {
        self.element(id).is_some_and(|e| {
            e.children.iter().all(|c| match &self.nodes[*c].kind {
                Kind::Text(t) => t.bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n')),
                Kind::Element(_) => true,
            })
        })
    }

    /// The text content of `id`: its text children joined, `None` when it has a child element.
    #[must_use]
    pub fn text(&self, id: usize) -> Option<String> {
        let e = self.element(id)?;
        // ALLOC: one value, bounded by the input.
        let mut out = String::new();
        for c in &e.children {
            match &self.nodes[*c].kind {
                Kind::Text(t) => out.push_str(t),
                Kind::Element(_) => return None,
            }
        }
        Some(out)
    }

    /// The value of the unprefixed attribute `local` of element `id`.
    #[must_use]
    pub fn attr(&self, id: usize, local: &str) -> Option<&str> {
        self.element(id)?
            .attrs
            .iter()
            .find(|a| a.name.prefix.is_none() && a.name.local == local)
            .map(|a| a.value.as_str())
    }

    /// Every element in document order.
    pub fn elements(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.nodes.len()).filter(|i| self.element(*i).is_some())
    }

    /// Whether `id` is `ancestor` or below it.
    #[must_use]
    pub fn within(&self, id: usize, ancestor: usize) -> bool {
        let mut at = Some(id);
        while let Some(i) = at {
            if i == ancestor {
                return true;
            }
            at = self.nodes[i].parent;
        }
        false
    }

    fn check_prefixes(&self) -> Result<(), Error> {
        for id in self.elements() {
            let Some(e) = self.element(id) else { continue };
            if let Some(p) = &e.name.prefix
                && self.namespace_of(id, Some(p)).is_none()
            {
                return Err(Error::Syntax("an undeclared element prefix"));
            }
            // ALLOC: one entry an attribute, to find duplicates by expanded name.
            let mut seen: Vec<(Option<&str>, &str)> = Vec::new();
            for a in &e.attrs {
                let ns = match &a.name.prefix {
                    None => None,
                    Some(p) => Some(
                        self.namespace_of(id, Some(p))
                            .ok_or(Error::Syntax("an undeclared attribute prefix"))?,
                    ),
                };
                if seen.contains(&(ns, a.name.local.as_str())) {
                    return Err(Error::Syntax("a duplicate attribute"));
                }
                seen.push((ns, &a.name.local));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
