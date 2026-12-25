//! A list setting's one value: items joined by commas, an item that holds a comma written
//! with `\,` (and its backslashes as `\\`), so a list of DNs read from `opensearch.yml` comes
//! back item by item. An item with no comma is joined as written, as before.

/// `item` as it is joined into a list value.
#[must_use]
pub fn escaped(item: String) -> String {
    if !item.contains(',') {
        return item;
    }
    // ALLOC: one list item holding a comma, once at start.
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
        let dns = ["CN=node-0,O=Acme\\, Inc.", "CN=node-*"];
        let joined: Vec<String> = dns.iter().map(|d| escaped((*d).to_owned())).collect();
        assert_eq!(items(&joined.join(",")), dns);
        assert_eq!(items("a, b,,c"), ["a", "b", "c"]);
        assert_eq!(escaped("C:\\x".to_owned()), "C:\\x", "no comma, as written");
        assert_eq!(items("C:\\x"), ["C:\\x"]);
    }
}
