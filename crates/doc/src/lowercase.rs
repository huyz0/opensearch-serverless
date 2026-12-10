//! The `lowercase` normalizer of a `wildcard` field: `LowerCaseFilter`, which lower-cases
//! each code point by `Character.toLowerCase` (the simple mapping, one code point to one).

/// `value` with each code point lower-cased by its simple mapping. The one code point
/// whose full mapping is longer than one, `İ` (U+0130), maps to `i` as Java maps it.
pub fn simple(value: &str) -> String {
    // ALLOC: one value a field, bounded by the document's bytes.
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c == '\u{130}' {
            out.push('i');
            continue;
        }
        let mut lower = c.to_lowercase();
        match (lower.next(), lower.next()) {
            (Some(one), None) => out.push(one),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::simple;

    #[test]
    fn code_points_are_lower_cased_one_for_one() {
        assert_eq!(simple("Hello WORLD 12"), "hello world 12");
        assert_eq!(simple("\u{130}stanbul"), "istanbul");
        assert_eq!(simple("ÀÉ Σ"), "àé σ");
        assert_eq!(simple(""), "");
        // already lower, caseless and astral code points are kept
        assert_eq!(simple("abc \u{1f600} 日本"), "abc \u{1f600} 日本");
    }
}
