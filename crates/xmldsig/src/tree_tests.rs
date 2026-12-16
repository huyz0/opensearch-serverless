#![cfg(test)]
use super::*;

fn parse(s: &str) -> Result<Document, Error> {
    Document::parse(s.as_bytes(), Limits::default())
}

#[test]
fn elements_attributes_and_text_are_read_with_their_namespaces() {
    let d = parse(r#"<?xml version="1.0" encoding="UTF-8"?><a:r xmlns:a="urn:a" ID="x"><b>t&amp;<![CDATA[<c>]]>&#x41;</b></a:r>"#).unwrap();
    assert!(d.is(0, "urn:a", "r"));
    assert_eq!(d.attr(0, "ID"), Some("x"));
    let b = d.child_elements(0).next().unwrap();
    assert_eq!(d.text(b).as_deref(), Some("t&<c>A"));
    assert_eq!(d.namespace_of(b, None), None);
    assert_eq!(d.namespace_of(b, Some("xml")), Some(XML_NS));
    assert!(d.within(b, 0) && !d.within(0, b));
}

#[test]
fn line_ends_and_attribute_values_are_normalised_as_xml_does() {
    let d = parse("<r a=\"x\ty\r\nz&#xA;&#9;\">1\r\n2\r3</r>").unwrap();
    assert_eq!(d.attr(0, "a"), Some("x y z\n\t"));
    assert_eq!(d.text(0).as_deref(), Some("1\n2\n3"));
}

#[test]
fn refused_constructs_are_refused() {
    for (input, why) in [
        ("<!DOCTYPE r><r/>", "doctype"),
        ("<r><!DOCTYPE x></r>", "inner doctype"),
        ("<r><!-- c --></r>", "comment"),
        ("<r/><!-- c -->", "trailing comment"),
        ("<?pi x?><r/>", "processing instruction"),
        ("<r><?pi x?></r>", "inner processing instruction"),
        ("<r>&ent;</r>", "entity"),
        (
            "<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><r/>",
            "encoding",
        ),
        ("<p:r/>", "undeclared prefix"),
        ("<r p:a=\"1\"/>", "undeclared attribute prefix"),
        ("<r a=\"1\" a=\"2\"/>", "duplicate attribute"),
        (
            "<r xmlns:p=\"u\" xmlns:q=\"u\" p:a=\"1\" q:a=\"2\"/>",
            "duplicate expanded attribute",
        ),
        ("<r xmlns:p=\"\"/>", "empty prefixed namespace"),
        ("<r xmlns:xml=\"urn:x\"/>", "rebinding xml"),
        ("<r xmlns=\"u\" xmlns=\"v\"/>", "namespace declared twice"),
        ("<r>]]></r>", "cdata end in text"),
        ("<r>&#0;</r>", "bad character reference"),
        ("<r>\u{1}</r>", "control character"),
        ("<r></s>", "mismatched end"),
        ("<r/>x", "trailing text"),
        ("<r a='1'b='2'/>", "no space between attributes"),
        ("<r a=\"<\"/>", "lt in attribute"),
        ("<r", "open start tag"),
        ("<r>", "open element"),
    ] {
        assert!(parse(input).is_err(), "{why}: {input}");
    }
}

#[test]
fn limits_bound_bytes_depth_and_nodes() {
    let tight = |max_bytes, max_depth, max_nodes| Limits {
        max_bytes,
        max_depth,
        max_nodes,
        comments: false,
    };
    assert_eq!(
        Document::parse(b"<r/>", tight(3, 8, 8)).unwrap_err(),
        Error::Limit("input bytes")
    );
    assert!(Document::parse(b"<a><b/></a>", tight(64, 2, 8)).is_ok());
    assert_eq!(
        Document::parse(b"<a><b><c/></b></a>", tight(64, 2, 8)).unwrap_err(),
        Error::Limit("depth")
    );
    assert_eq!(
        Document::parse(b"<a x=\"1\"><b/></a>", tight(64, 8, 2)).unwrap_err(),
        Error::Limit("nodes")
    );
    assert!(Document::parse(b"\xff", Limits::default()).is_err());
}

#[test]
fn malformed_names_and_values_are_refused() {
    for input in [
        "<1r/>",
        "<a:b:c xmlns:a=\"u\"/>",
        "<r a=\"1/>",
        "<r>&#xD800;</r>",
        "<r><![CDATA[\u{1}]]></r>",
        "<r/ >",
        "<r a>",
    ] {
        assert!(parse(input).is_err(), "{input}");
    }
    assert!(parse("<r/><r/>").is_err(), "a second root");
}

#[test]
fn comments_are_dropped_only_when_the_limits_say_so() {
    let open = Limits {
        comments: true,
        ..Limits::default()
    };
    let input = b"<!-- head -->\n<a>x<!-- in -->y<b/><!--c--></a><!-- tail -->";
    assert_eq!(
        Document::parse(input, Limits::default()).unwrap_err(),
        Error::Refused("a comment")
    );
    let doc = Document::parse(input, open).unwrap();
    assert_eq!(doc.text(0), None, "the element child stays");
    let first = doc.element(0).unwrap().children[0];
    assert!(matches!(&doc.node(first).kind, Kind::Text(t) if t == "xy"));
    assert_eq!(
        Document::parse(b"<a><!-- open</a>", open).unwrap_err(),
        Error::Syntax("an open comment")
    );
    assert_eq!(
        Document::parse(b"<a/><!-- x --><?pi?>", open).unwrap_err(),
        Error::Refused("a processing instruction")
    );
    assert_eq!(
        Document::parse(b"<a/><!-- x -->text", open).unwrap_err(),
        Error::Syntax("text outside the root element")
    );
}

/// The fastest of three parses of `input`, in nanoseconds.
fn fastest(input: &[u8]) -> u128 {
    let limits = Limits {
        max_bytes: 1 << 20,
        ..Limits::default()
    };
    (0..3)
        .map(|_| {
            let start = std::time::Instant::now();
            assert!(Document::parse(input, limits).is_ok());
            start.elapsed().as_nanos()
        })
        .min()
        .unwrap_or(0)
}

#[test]
fn text_and_attribute_values_parse_in_time_linear_in_their_length() {
    // Eight times the text must cost well under the 64 times a quadratic parse would.
    for (open, close) in [("<r>", "</r>"), ("<r a=\"", "\"/>")] {
        let doc = |n: usize| format!("{open}{}é{close}", "x".repeat(n)).into_bytes();
        let small = fastest(&doc(64 * 1024)).max(1);
        let large = fastest(&doc(512 * 1024));
        assert!(large / small < 24, "{open}: {small} ns then {large} ns");
    }
}
