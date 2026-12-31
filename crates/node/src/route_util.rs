//! Shared utilities for REST routes.

#[cfg(feature = "writer")]
pub(crate) mod catalog_page;
#[cfg(any(feature = "reader", feature = "writer"))]
pub(crate) mod continuation;
#[cfg(any(feature = "writer", all(feature = "reader", feature = "coordinator")))]
pub(crate) mod descriptor_reads;
#[cfg(all(feature = "writer", any(feature = "reader", feature = "coordinator")))]
pub(crate) mod served;

#[cfg(feature = "writer")]
mod writer;
#[cfg(feature = "writer")]
pub(crate) use writer::*;

/// `*` matches any run of characters, as the Java's `Regex.simpleMatch`.
#[cfg(any(feature = "reader", all(feature = "writer", feature = "coordinator")))]
pub(crate) fn simple_match(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == name,
        Some((head, rest)) => {
            let Some(mut tail) = name.strip_prefix(head) else {
                return false;
            };
            let mut parts = rest.split('*').peekable();
            while let Some(part) = parts.next() {
                if parts.peek().is_none() {
                    return tail.ends_with(part);
                }
                match tail.find(part) {
                    Some(at) => tail = tail.get(at.saturating_add(part.len())..).unwrap_or(""),
                    None => return false,
                }
            }
            true
        }
    }
}
