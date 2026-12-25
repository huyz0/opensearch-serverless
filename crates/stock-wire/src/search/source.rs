//! A search's `SearchSourceBuilder` and an alias's filter query, read with
//! `oss_transport`'s reader and kept as the bytes Java wrote.
//!
//! Stock writes no length around a source or a query, so each is read field
//! by field to find its end. `oss_transport::actions::search_shard` already
//! reads both at 3.10.0 for the part a Rust node runs; what it does not run
//! is refused by name, and nothing after it is read. The parts that shape
//! the hits (sort, highlight, stored and docvalue fields) are read with
//! `Source::read_with`. The bytes read are kept
//! beside the parsed view, so a message re-encodes byte for byte.
//!
//! Ported from 3.10.0's `server/src/main/java/org/opensearch/search/internal/AliasFilter.java`
//! (the stream constructor and `writeTo`); the source and query readers are
//! `oss_transport`'s.

use oss_transport::actions::search_shard::{self, Bounds, HitOptions, Node, Refusal, Source};
use oss_transport::stream::{Input, Output};

use super::context::write_strings;
use crate::Error;

/// A [`Refusal`] from `oss_transport`'s readers as this crate's error.
fn refused(refusal: Refusal) -> Error {
    match refusal {
        Refusal::Wire(error) => Error::Wire(error),
        Refusal::Unsupported(part) => Error::unsupported("a search source part", part),
        Refusal::UnsupportedQuery(name) => Error::unsupported("a query", name),
        // This node's bounds (a window of 10,000, nesting 16, 1,024
        // queries), not stock's: a request stock would serve can pass them.
        Refusal::TooLarge(what) => Error::unsupported("a search past this node's bound", what),
    }
}

/// The bytes `read` consumed from `input`.
fn consumed<'a>(before: &'a [u8], input: &Input<'a>) -> Vec<u8> {
    let used = before.len().saturating_sub(input.rest().len());
    // ALLOC: bytes already present in the input.
    before[..used].to_vec()
}

/// A `SearchSourceBuilder`: the part a Rust node runs, the parts that shape
/// its hits (sort, highlight, stored and docvalue fields), and its wire
/// bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchSource {
    source: Source,
    options: HitOptions,
    bytes: Vec<u8>,
}

impl SearchSource {
    /// A source built here, encoded as `SearchSourceBuilder.writeTo` writes
    /// it with every field a Rust node does not run at its default, then
    /// read back, so the view is what the bytes say and what a reader of
    /// them accepts.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for a query `oss_transport`'s writer does not
    /// encode (anything but match-all, as the query or a highlight query),
    /// or a source its reader refuses (a window past this node's bound).
    pub fn new(source: &Source, options: &HitOptions) -> Result<Self, Error> {
        let mut bytes = Vec::new();
        source
            .write_with(options, &mut Output::new(&mut bytes, Bounds::DEFAULT.bytes))
            .map_err(refused)?;
        let mut input = Input::new(&bytes);
        let read = Self::read(&mut input)?;
        input.finish("a search source")?;
        Ok(read)
    }

    /// `SearchSourceBuilder(StreamInput)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming the first field or query a Rust node
    /// does not run, or a bound passed (`from` plus `size` past 10,000).
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let before = input.rest();
        let (source, options) = Source::read_with(input, &Bounds::DEFAULT).map_err(refused)?;
        Ok(Self {
            source,
            options,
            bytes: consumed(before, input),
        })
    }

    /// `SearchSourceBuilder.writeTo`: the bytes read or encoded.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.bytes(&self.bytes)?;
        Ok(())
    }

    /// The part of the source a Rust node runs.
    pub const fn source(&self) -> &Source {
        &self.source
    }

    /// The sort, highlight, stored and docvalue fields.
    pub const fn options(&self) -> &HitOptions {
        &self.options
    }

    /// The wire bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// A query a Rust node runs, and its wire bytes.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterQuery {
    query: Node,
    bytes: Vec<u8>,
}

impl FilterQuery {
    /// `readNamedWriteable(QueryBuilder.class)`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming a query a Rust node does not run.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let before = input.rest();
        let query = search_shard::read_query(input, Bounds::DEFAULT.query).map_err(refused)?;
        Ok(Self {
            query,
            bytes: consumed(before, input),
        })
    }

    /// `writeNamedWriteable`: the bytes read.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.bytes(&self.bytes)?;
        Ok(())
    }

    /// The query.
    pub const fn query(&self) -> &Node {
        &self.query
    }

    /// The wire bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

/// `AliasFilter`: the aliases a search reached the index through, and the
/// filter they add.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AliasFilter {
    /// The aliases.
    pub aliases: Vec<String>,
    /// Their combined filter, if any.
    pub filter: Option<FilterQuery>,
}

impl AliasFilter {
    /// `AliasFilter(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As [`FilterQuery::read`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let aliases = input.string_array("alias names")?;
        let filter = if input.bool("an alias filter")? {
            Some(FilterQuery::read(input)?)
        } else {
            None
        };
        Ok(Self { aliases, filter })
    }

    /// `AliasFilter.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        write_strings(out, &self.aliases)?;
        match &self.filter {
            Some(filter) => {
                out.bool(true)?;
                filter.write(out)
            }
            None => {
                out.bool(false)?;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_transport::WireError;

    #[test]
    fn each_refusal_keeps_its_name() {
        assert_eq!(
            refused(Refusal::Unsupported("sort")),
            Error::unsupported("a search source part", "sort")
        );
        assert_eq!(
            refused(Refusal::UnsupportedQuery("match".into())),
            Error::unsupported("a query", "match")
        );
        assert_eq!(
            refused(Refusal::TooLarge("from plus size")),
            Error::unsupported("a search past this node's bound", "from plus size")
        );
        let wire = WireError::Truncated { what: "x" };
        assert_eq!(refused(Refusal::Wire(wire.clone())), Error::Wire(wire));
    }
}
