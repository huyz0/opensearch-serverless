//! A list of DNs as one setting value: items joined by commas, each item's commas and
//! backslashes written `\,` and `\\`, so the list comes back item by item. Only the keys in
//! [`ESCAPED`] are joined this way; every other list is joined as written, as before.

/// The list settings whose items are escaped when a file gives them as a list.
pub const ESCAPED: &[&str] = &["plugins.security.nodes_dn"];

/// `item` as it is joined into a list value.
#[must_use]
pub fn escaped(item: &str) -> String {
    // ALLOC: one list item, once at start.
    let mut out = String::with_capacity(item.len().saturating_add(4));
    for c in item.chars() {
        if c == ',' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The items of a list value, each trimmed; blank items dropped.
#[must_use]
pub fn items(value: &str) -> Vec<String> {
    // ALLOC: the list's items, once at start.
    let mut out = Vec::new();
    let mut item = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(next @ (',' | '\\')) => item.push(next),
                Some(next) => {
                    item.push('\\');
                    item.push(next);
                }
                None => item.push('\\'),
            },
            ',' => out.push(std::mem::take(&mut item)),
            c => item.push(c),
        }
    }
    out.push(item);
    out.into_iter()
        .map(|i| i.trim().to_owned())
        .filter(|i| !i.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_holding_a_comma_comes_back_whole() {
        let dns = ["CN=node-0,O=Acme\\, Inc.", "CN=a\\\\b", "/CN=x\\b/"];
        let joined: Vec<String> = dns.iter().map(|d| escaped(d)).collect();
        assert_eq!(items(&joined.join(",")), dns);
        assert_eq!(items("a, b,,c"), ["a", "b", "c"]);
    }
}
