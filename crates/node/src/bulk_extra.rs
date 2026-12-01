//! Adds counts to the head of a `_bulk` answer the writer's serializer wrote.
//!
//! The answer starts `{"took":N,"errors":B,"items":[`; a node that has
//! something to say about the request (the addresses its lookups skipped)
//! puts it between `errors` and `items`. Only the first bytes are held, up to
//! the head's end; everything after streams straight through.

use std::io::{self, Write};

/// The text the head ends with, where the extra counts go before.
const ITEMS: &[u8] = b"\"items\":[";

/// The most bytes of head held while looking for [`ITEMS`].
const MAX_HEAD: usize = 128;

/// A writer that inserts `"name":count,` pairs before `"items":[`.
pub(crate) struct BeforeItems<'a, W: Write + ?Sized> {
    inner: &'a mut W,
    extra: Vec<u8>,
    head: Vec<u8>,
    done: bool,
}

impl<'a, W: Write + ?Sized> BeforeItems<'a, W> {
    /// Wraps `inner`, to insert `extra` counts.
    pub(crate) fn new(inner: &'a mut W, extra: &[(&str, u64)]) -> Self {
        let mut text = Vec::new();
        for (name, count) in extra {
            // ALLOC: one short pair a count the node adds, at most a few.
            text.extend_from_slice(format!("\"{name}\":{count},").as_bytes());
        }
        Self {
            inner,
            extra: text,
            // ALLOC: the head, at most MAX_HEAD bytes.
            head: Vec::new(),
            done: false,
        }
    }

    fn release(&mut self) -> io::Result<()> {
        if self.done {
            return Ok(());
        }
        self.done = true;
        let head = std::mem::take(&mut self.head);
        match head.windows(ITEMS.len()).position(|w| w == ITEMS) {
            Some(at) => {
                let (before, after) = head.split_at(at);
                self.inner.write_all(before)?;
                self.inner.write_all(&self.extra)?;
                self.inner.write_all(after)
            }
            None => self.inner.write_all(&head),
        }
    }
}

impl<W: Write + ?Sized> Write for BeforeItems<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.done {
            return self.inner.write(bytes);
        }
        self.head.extend_from_slice(bytes);
        if self.head.windows(ITEMS.len()).any(|w| w == ITEMS) || self.head.len() >= MAX_HEAD {
            self.release()?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.release()?;
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn through(chunks: &[&[u8]], extra: &[(&str, u64)]) -> String {
        let mut out = Vec::new();
        {
            let mut w = BeforeItems::new(&mut out, extra);
            for c in chunks {
                w.write_all(c).unwrap();
            }
            w.flush().unwrap();
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_counts_go_before_items_however_the_head_arrives() {
        let whole: &[&[u8]] = &[br#"{"took":1,"errors":false,"items":[{"a":1}]}"#];
        let split: &[&[u8]] = &[
            b"{\"took\":1,\"er",
            b"rors\":false,\"it",
            b"ems\":[{\"a\":1}]}",
        ];
        let want = r#"{"took":1,"errors":false,"x":2,"y":3,"items":[{"a":1}]}"#;
        for chunks in [whole, split] {
            assert_eq!(through(chunks, &[("x", 2), ("y", 3)]), want);
        }
    }

    #[test]
    fn what_follows_the_head_streams_through_and_a_headless_body_is_unchanged() {
        let mut out = Vec::new();
        {
            let mut w = BeforeItems::new(&mut out, &[("x", 1)]);
            w.write_all(br#"{"errors":false,"items":["#).unwrap();
            assert!(w.done, "the head is released at its end");
            w.write_all(b"{\"b\":2}]}").unwrap();
            w.flush().unwrap();
        }
        assert_eq!(
            String::from_utf8(out).unwrap(),
            r#"{"errors":false,"x":1,"items":[{"b":2}]}"#
        );
        assert_eq!(through(&[b"no head here"], &[("x", 1)]), "no head here");
        let long = "z".repeat(MAX_HEAD + 10);
        assert_eq!(through(&[long.as_bytes()], &[("x", 1)]), long);
    }
}
